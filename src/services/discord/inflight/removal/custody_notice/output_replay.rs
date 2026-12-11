//! Read the TUI O delivery ledger for the transcript slice custody retained at boot.

use super::{Notice, ProviderKind, Value};
use std::path::PathBuf;
use std::time::Duration;

pub(super) const RECHECK: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub(super) struct Slice {
    provider: ProviderKind,
    channel: u64,
    path: PathBuf,
    file: (u64, u64),
    start: u64,
    end: Option<u64>,
}

fn herdr_start(row: &Value) -> Option<(PathBuf, (u64, u64), u64)> {
    let start = row.get("herdr_turn_start")?;
    let nonce = row["turn_nonce"]
        .as_str()
        .filter(|nonce| !nonce.is_empty())?;
    if start["turn_nonce"].as_str() != Some(nonce) {
        return None;
    }
    if let Some(exec) = row["hosted_execution_nonce"].as_str()
        && start["execution_nonce"].as_str() != Some(exec)
    {
        return None;
    }
    let path = PathBuf::from(start["source"].as_str()?);
    let file = start["file"].as_array().filter(|pair| pair.len() == 2)?;
    let file = (file[0].as_u64()?, file[1].as_u64()?);
    let offset = start["offset"].as_u64()?;
    path.is_absolute().then_some((path, file, offset))
}

impl Slice {
    pub(super) fn from_entry(
        entry: &Value,
        episode: &Value,
        provider: &ProviderKind,
    ) -> Option<Self> {
        if entry["source_changed"] == true {
            return None;
        }
        let start = entry["offset"].as_u64()?;
        let end = entry["to"].as_u64()?;
        let path = PathBuf::from(entry["source"].as_str()?);
        (path.is_absolute() && entry["start"].as_u64()? <= start && start < end).then_some(Self {
            provider: provider.clone(),
            channel: episode["channel_id"].as_u64()?,
            path,
            file: (entry["dev"].as_u64()?, entry["ino"].as_u64()?),
            start,
            end: Some(end),
        })
    }

    pub(super) fn from_row(row: &Value, episode: &Value, provider: &ProviderKind) -> Option<Self> {
        let (path, file, start) = herdr_start(row)?;
        Some(Self {
            provider: provider.clone(),
            channel: episode["channel_id"].as_u64()?,
            path,
            file,
            start,
            end: None,
        })
    }

    pub(super) fn matches_row(&self, row: &Value) -> bool {
        if row
            .get("herdr_turn_start")
            .is_some_and(|start| !start.is_null())
        {
            return herdr_start(row).is_some_and(|(path, file, offset)| {
                self.path == path && self.file == file && self.start == offset
            });
        }
        row["output_path"]
            .as_str()
            .is_some_and(|path| self.path == std::path::Path::new(path))
            && row["turn_start_offset"].as_u64().unwrap_or(0) == self.start
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum Verdict {
    Pending,
    Posted,
    Unsettled,
}

pub(super) async fn observe(notice: &Notice) -> Verdict {
    #[cfg(unix)]
    {
        use crate::services::tui_o::writer::{host, progress};
        let readiness = host::process_readiness();
        let channel = notice.channel;
        let position = progress::read(channel);
        let publishing = readiness
            .undelivered(channel)
            .map(|view| view.published.has_changed().is_ok());
        // A quiet poll can report zero debt before this turn's next output arrives. The live
        // episode must finish before missing layout or a rejected piece can trigger a notice.
        if (position.is_some() || publishing == Some(true)) && turn_is_live(notice).await {
            return Verdict::Pending;
        }
        let (Some(slice), Some(root)) = (&notice.replay, notice.dir.ancestors().nth(3)) else {
            return Verdict::Unsettled;
        };
        let starting = match position {
            Some(position) => position.debt != 0 || position.unsealed,
            // Before tracking and after an actor abort can both leave a claim without a
            // publication. Give that state only the existing startup window.
            None => publishing.unwrap_or_else(|| recently_preserved(notice)),
        };
        let (root, slice) = (root.to_path_buf(), slice.clone());
        tokio::task::spawn_blocking(move || read(&root, &slice, starting))
            .await
            .unwrap_or(Verdict::Unsettled)
    }
    #[cfg(not(unix))]
    {
        let _ = notice;
        Verdict::Unsettled
    }
}

#[cfg(unix)]
async fn turn_is_live(notice: &Notice) -> bool {
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use poise::serenity_prelude::ChannelId;

    let Some(nonce) = notice
        .delivery
        .as_ref()
        .and_then(|turn| turn.nonce.as_deref())
    else {
        return false;
    };
    let Some(mailbox) = ChannelMailboxRegistry::global_handle(ChannelId::new(notice.channel))
    else {
        return false;
    };
    mailbox.try_snapshot().await.is_ok_and(|snapshot| {
        snapshot.cancel_token.is_some() && snapshot.active_turn_nonce.as_deref() == Some(nonce)
    })
}

#[cfg(unix)]
fn recently_preserved(notice: &Notice) -> bool {
    // The custody pass starts before writer startup. An unclaimed source gets the startup
    // window, while a running writer's debt controls the wait after that.
    const STARTUP_WINDOW: Duration = Duration::from_secs(60);
    std::fs::metadata(&notice.dir)
        .and_then(|meta| meta.modified())
        .is_ok_and(|modified| modified.elapsed().is_ok_and(|age| age < STARTUP_WINDOW))
}

#[cfg(unix)]
fn read(root: &std::path::Path, slice: &Slice, replaying: bool) -> Verdict {
    use crate::services::discord::outbound::o_delivery_manifest::{self, Query};
    use crate::services::tui_o::store::{delivery_evidence, ledger::PieceOutcome};
    use tokio::time::Instant;

    let (channel, path, file) = (slice.channel, slice.path.as_path(), slice.file);
    let end = slice.end.unwrap_or_else(|| {
        std::fs::metadata(path)
            .ok()
            .map_or(slice.start, |meta| meta.len())
    });
    let range = (slice.start, end);
    let deadline = Instant::now() + Duration::from_millis(500);
    let Some((cursor, version)) =
        delivery_evidence::source_for_turn(root, channel, path, file, range, None, deadline)
    else {
        // A bound source may still be waiting for capture. Its cursor can justify waiting
        // but cannot supply a layout for interpreting already-posted pieces.
        return if replaying
            && delivery_evidence::source_cursor(root, channel, path, file)
                .is_some_and(|cursor| !cursor.retired)
        {
            Verdict::Pending
        } else {
            Verdict::Unsettled
        };
    };
    let pending = if replaying && !cursor.retired {
        Verdict::Pending
    } else {
        Verdict::Unsettled
    };
    let captured_through = cursor.captured_through;
    let query = Query {
        provider: &slice.provider,
        channel,
        path,
        file,
        range,
    };
    let Some(plan) = o_delivery_manifest::build_replay(query, cursor, version, deadline) else {
        return pending;
    };
    let requested: Vec<_> = plan
        .pieces
        .iter()
        .map(|p| (p.key.clone(), p.index))
        .collect();
    let Some(ledger) = delivery_evidence::local(root, channel, &requested, deadline) else {
        return pending;
    };

    let mut remaining = false;
    for piece in &plan.pieces {
        match ledger
            .latest_piece(&piece.key, piece.index)
            .map(|(_, record)| record)
        {
            Some(record)
                if matches!(record.outcome, Some(PieceOutcome::Posted(id)) if id != 0)
                    && (record.payload == piece.payload
                        || (piece.thinking_label
                            && piece.payload.strip_prefix(
                                crate::services::tui_o::shadow::identity::THINKING_LABEL,
                            ) == Some(record.payload.as_str()))) => {}
            Some(record)
                if matches!(record.outcome, Some(PieceOutcome::Rejected(_)))
                    && record.local_retry.is_none() =>
            {
                return Verdict::Unsettled;
            }
            _ => remaining = true,
        }
    }
    if !remaining && captured_through >= plan.range.1 {
        Verdict::Posted
    } else {
        pending
    }
}
