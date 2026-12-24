//! #3003: durable retry store for orphaned status-panel-v2 message deletes.
//!
//! This store records `(channel_id, panel_msg_id)` durably, independent of the
//! inflight lifecycle, so [`drain`] can retry the delete across sweeps and
//! restarts until it commits or the message is permanently gone (404/403/410).
//!
//! Layout (atomic temp+rename writes, mirroring `queued_placeholders_store`):
//!
//! ```text
//! runtime/discord_status_panel_orphans/<provider>/<token_hash>/<channel_id>.json
//! ```
//!
//! Each file holds panel entries scoped to that channel; legacy raw id arrays
//! still load as stranded entries. `token_hash` scoping keeps one bot's sweeper
//! from trying to delete another bot's messages.
//!
//! Path resolution is split into `*_in_root` helpers so tests inject an explicit
//! temp root instead of mutating the global `AGENTDESK_ROOT_DIR` env var.

use adk_runtime::services::discord_http::admitted;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::services::discord::a2ui::DiscordMessage;
use crate::services::discord::runtime_store;
use crate::services::discord::runtime_store::channel_store_path::{
    channel_file_path_in_root, provider_dir_in_root,
};
use crate::services::provider::ProviderKind;

/// Serializes the read-modify-write of `enqueue`/`remove` across the watcher
/// tasks and the sweeper task that all touch this store concurrently (codex P2
/// r14). The critical section is purely synchronous file IO (no await), and
/// these operations only run on the rare delete-failure / drain paths, so a
/// single process-wide lock has negligible contention. Per-file `atomic_write`
/// keeps individual writes crash-safe; this lock keeps two concurrent
/// read-modify-write cycles from clobbering each other.
static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum StatusPanelOrphanKind {
    #[default]
    Stranded,
    PendingBind,
    NativePlaceholder,
    SubagentCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSource {
    pub parent: std::path::PathBuf,
    pub agent: String,
    pub tool: String,
    pub offset: u64,
    pub resumed: bool,
    pub launched: chrono::DateTime<chrono::Utc>,
}

impl SubagentSource {
    pub fn matches_end(&self, tool: Option<&str>, agent: Option<&str>, identified: bool) -> bool {
        agent.is_none_or(|id| id == self.agent)
            && match tool {
                Some(id) => id == self.tool,
                None => !self.resumed && identified && agent.is_some(),
            }
    }

    fn outcome(mut self, mut fallback: &'static str) -> Option<&'static str> {
        use super::subagent_events::{Event, read_events, terminal_status};
        let mut offset = self.offset;
        let mut pending = None;
        loop {
            let batch = match read_events(&self.parent, Some(offset), self.launched) {
                Ok(batch) => batch,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(fallback),
                Err(_) => return None,
            };
            for event in batch.events {
                if matches!(&event, Event::Start {agent, tool, resumed: true, ..}
                    if agent == &self.agent && tool != &self.tool)
                {
                    return Some(fallback);
                }
                if let Event::End {
                    tool,
                    agent,
                    notice_uuid,
                    success,
                    stopped,
                    waiting,
                    ..
                } = event
                    && self.matches_end(tool.as_deref(), agent.as_deref(), notice_uuid.is_some())
                {
                    if waiting {
                        self.resumed = false;
                        fallback = "알 수 없음";
                        pending = Some(SUBAGENT_WAITING);
                        continue;
                    }
                    return Some(terminal_status(success, stopped));
                }
            }
            if batch.modified.is_some() || batch.next == batch.start {
                return (chrono::Utc::now() - self.launched >= chrono::Duration::hours(24))
                    .then_some(fallback)
                    .or(pending);
            }
            offset = batch.next;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StatusPanelOrphanEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent: Option<SubagentSource>,
    id: u64,
    #[serde(default)]
    kind: StatusPanelOrphanKind,
}

impl StatusPanelOrphanEntry {
    fn stranded(id: u64) -> Self {
        Self {
            id,
            kind: StatusPanelOrphanKind::Stranded,
            subagent: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum StatusPanelOrphanChannelFile {
    Entries(Vec<StatusPanelOrphanEntry>),
    LegacyIds(Vec<u64>),
}

impl StatusPanelOrphanChannelFile {
    fn into_entries(self) -> Vec<StatusPanelOrphanEntry> {
        match self {
            Self::Entries(entries) => entries,
            Self::LegacyIds(ids) => ids
                .into_iter()
                .map(StatusPanelOrphanEntry::stranded)
                .collect(),
        }
    }
}

fn load_channel_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
) -> Vec<StatusPanelOrphanEntry> {
    load_channel_checked_in_root(root, provider, token_hash, channel_id).unwrap_or_default()
}

fn save_channel_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    entries: &[StatusPanelOrphanEntry],
) {
    let _ = save_channel_checked_in_root(root, provider, token_hash, channel_id, entries);
}

fn upsert_entry_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    entry: StatusPanelOrphanEntry,
) -> Result<(), OrphanStoreError> {
    if channel_id == 0 || entry.id == 0 {
        return Err(OrphanStoreError::Write);
    }
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_checked_in_root(root, provider, token_hash, channel_id)?;
    if let Some(existing) = entries.iter_mut().find(|existing| existing.id == entry.id) {
        match (existing.kind, entry.kind) {
            (StatusPanelOrphanKind::SubagentCard, StatusPanelOrphanKind::Stranded) => {
                return Err(OrphanStoreError::DeleteQueued);
            }
            (old, new) if old != new => *existing = entry,
            _ => {}
        }
    } else {
        entries.push(entry);
    }
    save_channel_checked_in_root(root, provider, token_hash, channel_id, &entries)
}

fn remove_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_in_root(root, provider, token_hash, channel_id);
    let before = entries.len();
    entries.retain(|entry| entry.id != panel_msg_id);
    if entries.len() != before {
        save_channel_in_root(root, provider, token_hash, channel_id, &entries);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum OrphanStoreError {
    Read,
    Parse,
    Write,
    DeleteQueued,
}

fn load_channel_checked_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
) -> Result<Vec<StatusPanelOrphanEntry>, OrphanStoreError> {
    let path = channel_file_path_in_root(root, provider, token_hash, channel_id);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(OrphanStoreError::Read),
    };
    serde_json::from_str::<StatusPanelOrphanChannelFile>(&raw)
        .map(StatusPanelOrphanChannelFile::into_entries)
        .map_err(|_| OrphanStoreError::Parse)
}

fn save_channel_checked_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    entries: &[StatusPanelOrphanEntry],
) -> Result<(), OrphanStoreError> {
    let path = channel_file_path_in_root(root, provider, token_hash, channel_id);
    let saved = if entries.is_empty() {
        fs::remove_file(&path).or_else(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(error.to_string()),
        })
    } else {
        serde_json::to_string_pretty(entries)
            .map_err(|error| error.to_string())
            .and_then(|json| runtime_store::atomic_write(&path, &json))
    };
    saved.map_err(|_| OrphanStoreError::Write)
}

fn is_queued_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) -> bool {
    load_channel_in_root(root, provider, token_hash, channel_id)
        .iter()
        .any(|entry| entry.id == panel_msg_id)
}

#[cfg(any(test, feature = "test-support"))]
fn load_pending_in_root(root: &Path, provider: &ProviderKind, token_hash: &str) -> Vec<(u64, u64)> {
    load_pending_entries_in_root(root, provider, token_hash)
        .into_iter()
        .map(|(channel_id, entry)| (channel_id, entry.id))
        .collect()
}

fn load_pending_entries_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
) -> Vec<(u64, StatusPanelOrphanEntry)> {
    let dir = provider_dir_in_root(root, provider, token_hash);
    runtime_store::collect_pending_channels(&dir, |channel_id| {
        load_channel_in_root(root, provider, token_hash, channel_id)
    })
}

pub(in crate::services::discord) fn enqueue_retired_singleton(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) -> Result<(), OrphanStoreError> {
    let root = runtime_store::discord_status_panel_orphans_root().ok_or(OrphanStoreError::Write)?;
    upsert_entry_in_root(
        &root,
        provider,
        token_hash,
        channel_id,
        StatusPanelOrphanEntry::stranded(panel_msg_id),
    )?;
    runtime_store::fsync_parent_and_ancestors(&channel_file_path_in_root(
        &root, provider, token_hash, channel_id,
    ))
    .map_err(|_| OrphanStoreError::Write)
}

pub const SUBAGENT_WAITING: &str = "기다리는 중";

pub fn subagent_message(text: &str, status: &str, button: Option<Value>) -> DiscordMessage {
    let color = match status {
        "진행 중" => 0x3498DB,
        "완료" => 0x2ECC71,
        "실패" => 0xE74C3C,
        _ => 0x95A5A6,
    };
    let text = json!({"type": 10, "content": text});
    let parts = std::iter::once(text).chain(button).collect();
    DiscordMessage::container(parts, json!({"parse": []})).accent(color)
}

async fn bot_id(http: &serenity::Http, shared: &super::SharedData) -> Option<serenity::UserId> {
    match shared.http.cached_serenity_ctx.get() {
        Some(ctx) => Some(ctx.cache.current_user().id),
        None => admitted(http.get_current_user())
            .await
            .ok()
            .map(|bot| bot.id),
    }
}

async fn reclaim_subagent_card(
    http: &Arc<serenity::Http>,
    shared: &Arc<crate::services::discord::SharedData>,
    channel: serenity::ChannelId,
    id: serenity::MessageId,
    source: Option<SubagentSource>,
) -> bool {
    let boot = adk_runtime::services::process_boot::initialize()
        .started_at_ms
        .div_euclid(1000);
    if id.created_at().unix_timestamp() >= boot {
        return false;
    }
    let raw = match super::http::channel_message_value(http, channel, id).await {
        Ok(raw) => raw,
        Err(error) => return super::http::is_unknown_message(&error),
    };
    let bot = bot_id(http, shared).await.map(|id| id.to_string());
    if bot.as_deref() != raw["author"]["id"].as_str() {
        return false;
    }
    let parts = &raw["components"][0]["components"];
    let boxed = parts[0]["content"].as_str();
    let start = if boxed.is_some() { "\n-# " } else { "**" };
    let text = boxed.or(raw["content"].as_str()).unwrap_or_default();
    let label = |status| format!("{start}백그라운드 서브에이전트 · {status}");
    let mut states = ["진행 중", SUBAGENT_WAITING, "완료", "실패", "멈춤"].into_iter();
    let Some((status, (header, detail))) =
        states.find_map(|s| Some((s, text.split_once(&label(s))?)))
    else {
        return true;
    };
    let terminal = matches!(status, "완료" | "실패" | "멈춤");
    let fallback = if terminal { status } else { "알 수 없음" };
    let target = match source {
        Some(source) => match tokio::task::spawn_blocking(move || source.outcome(fallback)).await {
            Ok(Some(status)) => status,
            _ => return false,
        },
        None => fallback,
    };
    let closed = target != SUBAGENT_WAITING;
    if status == target {
        return closed;
    }
    let detail = match target {
        SUBAGENT_WAITING | "알 수 없음" if terminal && boxed.is_some() => String::new(),
        "실패" | "멈춤" => detail.replacen(" · Done ", " · ", 1),
        _ => detail.to_owned(),
    };
    let text = format!("{header}{}{detail}", label(target));
    let edit = if boxed.is_some() {
        let body = subagent_message(&text, target, parts.get(1).cloned());
        super::http::dispatch_channel_edit(http, channel, id, body).await
    } else {
        super::http::edit_channel_message(http, channel, id, &text).await
    };
    edit.map_or_else(|error| super::http::is_unknown_message(&error), |_| closed)
}

/// Track a live status card for restart finalization through the orphan store.
pub fn record_subagent_card(
    token_hash: &str,
    channel: u64,
    message: u64,
    source: Option<SubagentSource>,
) {
    if let Some(root) = runtime_store::discord_status_panel_orphans_root() {
        let mut entry = StatusPanelOrphanEntry::stranded(message);
        entry.kind = StatusPanelOrphanKind::SubagentCard;
        entry.subagent = source;
        let _ = upsert_entry_in_root(&root, &ProviderKind::Claude, token_hash, channel, entry);
    }
}

pub fn subagent_cards(token_hash: &str) -> Vec<(u64, u64)> {
    runtime_store::discord_status_panel_orphans_root().map_or_else(Vec::new, |root| {
        load_pending_entries_in_root(&root, &ProviderKind::Claude, token_hash)
            .into_iter()
            .filter_map(|(channel, entry)| {
                (entry.kind == StatusPanelOrphanKind::SubagentCard).then_some((channel, entry.id))
            })
            .collect()
    })
}

pub fn forget_subagent_card(token_hash: &str, channel: u64, message: u64) {
    remove(&ProviderKind::Claude, token_hash, channel, message);
}

/// All pending `(channel_id, panel_msg_id)` records for this bot.
#[cfg(any(test, feature = "test-support"))]
pub fn load_pending(provider: &ProviderKind, token_hash: &str) -> Vec<(u64, u64)> {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return Vec::new();
    };
    load_pending_in_root(&root, provider, token_hash)
}

/// Drop a record once its delete has committed (or the message is permanently
/// gone). No-op when the id is not present.
pub(in crate::services::discord) fn remove(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return;
    };
    remove_in_root(&root, provider, token_hash, channel_id, panel_msg_id);
}

/// Is this panel still queued for deletion? Used by [`drain`] to re-validate a
/// record immediately before deleting it, so a record the completion path
/// removed (the panel became valid) after the drain's snapshot is not deleted.
pub fn is_queued(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) -> bool {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return false;
    };
    is_queued_in_root(&root, provider, token_hash, channel_id, panel_msg_id)
}

fn terminal_delete_outcome(result: &Result<(), serenity::Error>) -> Option<&'static str> {
    let Err(error) = result else {
        return Some("committed");
    };
    let serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) = error
    else {
        return None;
    };
    match (response.status_code.as_u16(), response.error.code) {
        (400, 50083) => Some("thread_archived"),
        (403 | 404 | 410, _) => Some("already_gone"),
        _ => None,
    }
}

fn emit_orphan_drain_delete(
    provider: &ProviderKind,
    channel_id: u64,
    panel_msg_id: u64,
    result: &Result<(), serenity::Error>,
    outcome: &str,
) {
    let detail = result.as_ref().err().map(|err| err.to_string());
    crate::services::observability::emit_relay_delete(
        provider.as_str(),
        channel_id,
        panel_msg_id,
        None,
        None,
        "status_panel_orphan_store_drain",
        "delete_nonterminal",
        outcome,
        detail.as_deref(),
    );
}

/// Retry every pending panel delete once. A committed delete, or a permanent
/// "message gone" (404/403/410), drops the record; a transient failure keeps it
/// for the next pass. Returns the number of records cleared this pass.
pub async fn drain(
    http: &Arc<serenity::Http>,
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    token_hash: &str,
) -> usize {
    let pending = {
        let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
            return 0;
        };
        load_pending_entries_in_root(&root, provider, token_hash)
    };
    let mut cleared = 0usize;
    for (channel_id, entry) in pending {
        let panel_msg_id = entry.id;
        if entry.kind == StatusPanelOrphanKind::SubagentCard {
            if reclaim_subagent_card(
                http,
                shared,
                channel_id.into(),
                panel_msg_id.into(),
                entry.subagent,
            )
            .await
            {
                forget_subagent_card(token_hash, channel_id, panel_msg_id);
                cleared += 1;
            }
            continue;
        }
        // #3003 (codex P2 r26): re-validate against the live store immediately
        // before deleting. Between `load_pending` and here, the completion path may
        // have removed this record (the panel was completed and is now valid);
        // deleting from a stale snapshot would skip a record already cleaned up.
        if panel_msg_id == 0 || !is_queued(provider, token_hash, channel_id, panel_msg_id) {
            continue;
        }
        if drain_one(http, shared, provider, token_hash, channel_id, panel_msg_id).await {
            cleared += 1;
        }
    }
    cleared
}

async fn drain_one(
    http: &Arc<serenity::Http>,
    shared: &Arc<super::SharedData>,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) -> bool {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return false;
    };
    let kind = load_channel_in_root(&root, provider, token_hash, channel_id)
        .into_iter()
        .find(|entry| entry.id == panel_msg_id)
        .map(|entry| entry.kind);
    let channel = serenity::ChannelId::new(channel_id);
    let message = serenity::MessageId::new(panel_msg_id);
    if kind != Some(StatusPanelOrphanKind::Stranded) {
        return false;
    }
    let target = super::delete_ownership::DeleteTarget {
        provider,
        token_hash,
        channel_id,
        message_id: panel_msg_id,
    };
    if !super::delete_ownership::delete_permitted(shared, target, "status_panel_orphan_store_drain")
    {
        return false;
    }
    let delete_result = admitted(channel.delete_message(http, message)).await;
    let terminal = terminal_delete_outcome(&delete_result);
    emit_orphan_drain_delete(
        provider,
        channel_id,
        panel_msg_id,
        &delete_result,
        terminal.unwrap_or("failed"),
    );
    if let Err(err) = delete_result
        && terminal.is_none()
    {
        tracing::debug!(
            "[status_panel_orphan_store] retry delete for {channel_id}/{panel_msg_id} \
             failed transiently — keeping for next drain: {err}"
        );
        return false;
    }
    remove(provider, token_hash, channel_id, panel_msg_id);
    true
}

#[cfg(test)]
#[path = "status_panel_orphan_store_tests.rs"]
pub(in crate::services::discord) mod tests;
