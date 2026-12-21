use super::pending_queue_persistence::PendingQueueItem;
use super::queued_head::{
    QueueIdentity, SnapshotMeta, SourceIdentity, compat::SnapshotRead, is_head,
};
use super::{ChannelId, Instant};
use std::path::Path;

#[derive(serde::Serialize, serde::Deserialize)]
struct ChannelQueueSnapshotV1 {
    version: u32,
    items: Vec<PendingQueueItem>,
    #[serde(flatten)]
    meta: SnapshotMeta,
}

pub fn snapshot_json(
    items: Vec<PendingQueueItem>,
    meta: Option<&SnapshotMeta>,
) -> serde_json::Result<String> {
    let Some(meta) = meta.cloned() else {
        return serde_json::to_string_pretty(&items);
    };
    serde_json::to_string_pretty(&ChannelQueueSnapshotV1 {
        version: 1,
        items,
        meta,
    })
}

pub(super) fn read(path: &Path) -> Result<Option<SnapshotRead>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => inspect(&raw)
            .map(Some)
            .map_err(|error| format!("parse {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

pub(super) fn legacy(path: &Path) -> Result<(Vec<PendingQueueItem>, Option<SnapshotMeta>), String> {
    match read(path)? {
        None => Ok((Vec::new(), None)),
        Some(SnapshotRead::Legacy(items, meta)) => Ok((items, meta.map(|m| *m))),
        Some(_) => Err(format!("{} is a read-only V2 queue", path.display())),
    }
}

#[cfg(all(test, unix))]
pub(crate) fn parse_snapshot(
    content: &str,
) -> Result<(Vec<PendingQueueItem>, Option<SnapshotMeta>), String> {
    match inspect(content)? {
        SnapshotRead::Legacy(items, meta) => Ok((items, meta.map(|m| *m))),
        SnapshotRead::ReadOnlyV2(_) => Err("read-only V2 queue".into()),
    }
}

pub fn inspect(content: &str) -> Result<SnapshotRead, String> {
    let value: serde_json::Value = serde_json::from_str(content).map_err(|e| e.to_string())?;
    if value.is_array() {
        return serde_json::from_value(value)
            .map(|items| SnapshotRead::Legacy(items, None))
            .map_err(|e| e.to_string());
    }
    if value.get("version").and_then(serde_json::Value::as_u64) == Some(2) {
        return serde_json::from_value(value)
            .map(SnapshotRead::ReadOnlyV2)
            .map_err(|e| e.to_string());
    }
    let snapshot: ChannelQueueSnapshotV1 =
        serde_json::from_str(content).map_err(|e| e.to_string())?;
    if snapshot.version != 1 {
        return Err(format!(
            "unsupported queue snapshot version {}",
            snapshot.version
        ));
    }
    if let Some(head) = &snapshot.meta.head_injection {
        let first = snapshot
            .items
            .first()
            .ok_or("reserved snapshot has no head")?;
        for item in [first, &head.original] {
            if item.message_id == 0
                || item.author_id == 0
                || item.channel_id.is_none_or(|channel| channel == 0)
                || item.source_message_ids.contains(&0)
                || item
                    .source_text_segments
                    .iter()
                    .any(|segment| segment.message_id == 0)
            {
                return Err("reserved snapshot has an invalid zero identity".into());
            }
        }
        let identity = |item: &PendingQueueItem| QueueIdentity {
            primary: item.message_id,
            queued_generation: item.queued_generation,
            sources: (if item.source_message_ids.is_empty() {
                vec![item.message_id]
            } else {
                item.source_message_ids.clone()
            })
            .into_iter()
            .map(|message_id| SourceIdentity {
                message_id,
                queued_generation: item
                    .source_message_queued_generations
                    .iter()
                    .find(|owner| owner.message_id == message_id)
                    .map_or(item.queued_generation, |owner| owner.queued_generation),
            })
            .collect(),
        };
        if identity(first) != head.identity || identity(&head.original) != head.identity {
            return Err("reserved snapshot source identity differs from its original".into());
        }
        let channel = first.channel_id.ok_or("reserved snapshot has no channel")?;
        let item = super::pending_queue_persistence::pending_queue_item_to_intervention(
            first.clone(),
            std::time::SystemTime::now(),
            Instant::now(),
        );
        if !is_head(head, &item, ChannelId::new(channel)) {
            return Err("reserved snapshot payload differs from its original".into());
        }
    }
    Ok(SnapshotRead::Legacy(
        snapshot.items,
        Some(Box::new(snapshot.meta)),
    ))
}
