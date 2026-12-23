//! #3003: durable retry store for orphaned status-panel-v2 message deletes.
//!
//! The watcher reclaims a TUI-direct status panel inline when its turn ends, and
//! the placeholder sweeper reclaims panels left on lingering inflight rows. Both
//! fast paths can fail transiently (Discord 5xx / rate-limit / transport), and
//! when the owning inflight row has *already been cleared* — e.g. a
//! stopped/cancelled turn — there is no per-turn handle left to retry from, so
//! the panel would stay stuck at "계속 처리 중".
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

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::services::discord::a2ui::DiscordMessage;
use crate::services::discord::inflight::{InflightTurnIdentity, InflightTurnState};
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

const PENDING_BIND_GRACE_DRAIN_CYCLES: u8 = 2;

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
        use super::subagent_events::{Event, read_events};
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
                    return Some(if success { "완료" } else { "실패" });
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
    #[serde(default)]
    turn_identity: Option<InflightTurnIdentity>,
    #[serde(default)]
    pending_bind_drain_cycles: u8,
}

impl StatusPanelOrphanEntry {
    fn stranded(id: u64) -> Self {
        Self {
            id,
            kind: StatusPanelOrphanKind::Stranded,
            turn_identity: None,
            pending_bind_drain_cycles: 0,
            subagent: None,
        }
    }

    fn is_pending_bind(&self) -> bool {
        self.kind == StatusPanelOrphanKind::PendingBind
    }

    fn reclassify_to_stranded(&mut self) {
        self.kind = StatusPanelOrphanKind::Stranded;
        self.turn_identity = None;
        self.pending_bind_drain_cycles = 0;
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

fn identity_matches_state(identity: &InflightTurnIdentity, state: &InflightTurnState) -> bool {
    identity.user_msg_id == state.user_msg_id
        && identity.started_at == state.started_at
        && identity.tmux_session_name == state.tmux_session_name
        && identity.turn_start_offset == state.turn_start_offset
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
) -> Result<(), PendingBindCheckError> {
    if channel_id == 0 || entry.id == 0 {
        return Err(PendingBindCheckError::Write);
    }
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_checked_in_root(root, provider, token_hash, channel_id)?;
    if let Some(existing) = entries.iter_mut().find(|existing| existing.id == entry.id) {
        match (existing.kind, entry.kind) {
            (StatusPanelOrphanKind::SubagentCard, StatusPanelOrphanKind::Stranded) => {
                return Err(PendingBindCheckError::DeleteQueued);
            }
            (StatusPanelOrphanKind::SubagentCard, _) => {}
            (_, StatusPanelOrphanKind::SubagentCard) => *existing = entry,
            (
                StatusPanelOrphanKind::NativePlaceholder,
                StatusPanelOrphanKind::NativePlaceholder,
            ) => return Ok(()),
            (StatusPanelOrphanKind::NativePlaceholder, _) => {
                return Err(PendingBindCheckError::DeleteQueued);
            }
            (_, StatusPanelOrphanKind::NativePlaceholder) => *existing = entry,
            // A duplicate panel that failed to bind/delete must become an ordinary
            // stranded orphan immediately; otherwise the pending-bind live-panel
            // protection would delay self-heal for a panel no inflight row owns.
            (_, StatusPanelOrphanKind::Stranded) => {
                *existing = StatusPanelOrphanEntry::stranded(entry.id);
            }
            // Never downgrade an already-stranded delete retry back into a
            // pending bind. A stranded entry is an explicit delete intent.
            (StatusPanelOrphanKind::Stranded, StatusPanelOrphanKind::PendingBind) => {}
            (StatusPanelOrphanKind::PendingBind, StatusPanelOrphanKind::PendingBind) => {
                if existing.turn_identity.is_none() {
                    existing.turn_identity = entry.turn_identity;
                }
            }
        }
    } else {
        entries.push(entry);
    }
    save_channel_checked_in_root(root, provider, token_hash, channel_id, &entries)
}

fn enqueue_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let _ = upsert_entry_in_root(
        root,
        provider,
        token_hash,
        channel_id,
        StatusPanelOrphanEntry::stranded(panel_msg_id),
    );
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

fn remove_pending_bind_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_in_root(root, provider, token_hash, channel_id);
    let before = entries.len();
    entries.retain(|entry| !(entry.id == panel_msg_id && entry.is_pending_bind()));
    if entries.len() != before {
        save_channel_in_root(root, provider, token_hash, channel_id, &entries);
    }
}

/// Why the store cannot prove a panel free of pending-bind and delete records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum PendingBindCheckError {
    Read,
    Parse,
    Write,
    /// A stranded delete for the panel is queued; unbinding would let drain delete it.
    DeleteQueued,
}

fn load_channel_checked_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
) -> Result<Vec<StatusPanelOrphanEntry>, PendingBindCheckError> {
    let path = channel_file_path_in_root(root, provider, token_hash, channel_id);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(PendingBindCheckError::Read),
    };
    serde_json::from_str::<StatusPanelOrphanChannelFile>(&raw)
        .map(StatusPanelOrphanChannelFile::into_entries)
        .map_err(|_| PendingBindCheckError::Parse)
}

fn save_channel_checked_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    entries: &[StatusPanelOrphanEntry],
) -> Result<(), PendingBindCheckError> {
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
    saved.map_err(|_| PendingBindCheckError::Write)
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

/// Record a panel id for durable delete-retry. Idempotent (set semantics) so a
/// sweeper that re-observes the same orphan every pass does not grow the file.
/// #3351: also accepts watcher relay-placeholder ids (not only v2 panel ids) —
/// the drain semantics (delete or forget) are identical for both.
pub fn enqueue(provider: &ProviderKind, token_hash: &str, channel_id: u64, panel_msg_id: u64) {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return;
    };
    enqueue_in_root(&root, provider, token_hash, channel_id, panel_msg_id);
}

pub(in crate::services::discord) fn enqueue_retired_singleton(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) -> Result<(), PendingBindCheckError> {
    let root =
        runtime_store::discord_status_panel_orphans_root().ok_or(PendingBindCheckError::Write)?;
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
    .map_err(|_| PendingBindCheckError::Write)
}

pub(in crate::services::discord) const INTAKE_ANCHOR: &str = "⠋ 계속 처리 중";

#[cfg(unix)]
impl super::SharedData {
    pub(in crate::services::discord) fn enqueue_native_placeholder(
        &self,
        channel: u64,
        id: u64,
    ) -> bool {
        let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
            return false;
        };
        let mut entry = StatusPanelOrphanEntry::stranded(id);
        entry.kind = StatusPanelOrphanKind::NativePlaceholder;
        upsert_entry_in_root(
            &root,
            &ProviderKind::Claude,
            &self.token_hash,
            channel,
            entry,
        )
        .is_ok()
    }

    pub(in crate::services::discord) fn retry_native_placeholder(
        self: &Arc<Self>,
        channel: u64,
        id: u64,
    ) {
        let Some(http) = self.serenity_http_or_token_fallback() else {
            return;
        };
        let shared = self.clone();
        tokio::spawn(async move {
            drain_one(
                &http,
                &shared,
                &ProviderKind::Claude,
                &shared.token_hash,
                channel,
                id,
            )
            .await;
        });
    }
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
        None => http.get_current_user().await.ok().map(|bot| bot.id),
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
    let mut states = ["진행 중", SUBAGENT_WAITING, "완료", "실패"].into_iter();
    let Some((status, (header, detail))) =
        states.find_map(|s| Some((s, text.split_once(&label(s))?)))
    else {
        return true;
    };
    let terminal = matches!(status, "완료" | "실패");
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
        "실패" => detail.replacen(" · Done ", " · ", 1),
        _ => detail.to_owned(),
    };
    let text = format!("{header}{}{detail}", label(target));
    let edit = if boxed.is_some() {
        let body = subagent_message(&text, target, parts.get(1).cloned());
        super::http::dispatch_channel_edit(http, channel, id, body).await
    } else {
        super::http::edit_channel_message(http, channel, id, &text, false).await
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

fn should_record_separate_status_panel_orphan_for_flags(
    single_message_panel_enabled: bool,
) -> bool {
    super::single_message_panel::separate_status_panel_enabled_for_flags(
        single_message_panel_enabled,
    )
}

fn enqueue_separate_status_panel_orphan_in_root_for_flags(
    root: &Path,
    single_message_panel_enabled: bool,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    if !should_record_separate_status_panel_orphan_for_flags(single_message_panel_enabled) {
        return;
    }
    enqueue_in_root(root, provider, token_hash, channel_id, panel_msg_id);
}

/// Record a same-run separate status-panel orphan. Footer-mode turns never own a
/// separate status panel, so they must not grow this store. Transition cleanup
/// for stale flag-off panels uses the raw [`enqueue`] after an attempted sweeper
/// delete, because those are real legacy panel messages that still need retry.
pub(in crate::services::discord) fn enqueue_separate_status_panel_orphan(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return;
    };
    enqueue_separate_status_panel_orphan_in_root_for_flags(
        &root,
        super::single_message_panel_enabled(),
        provider,
        token_hash,
        channel_id,
        panel_msg_id,
    );
}

/// All pending `(channel_id, panel_msg_id)` records for this bot.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn load_pending(
    provider: &ProviderKind,
    token_hash: &str,
) -> Vec<(u64, u64)> {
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

/// Drop only pending-bind records for a completed live panel. Stranded delete
/// retries keep their original semantics.
pub(in crate::services::discord) fn remove_pending_bind(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
) {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return;
    };
    remove_pending_bind_in_root(&root, provider, token_hash, channel_id, panel_msg_id);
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

fn terminal_delete_outcome(
    result: &Result<(), serenity::Error>,
    native: bool,
) -> Option<&'static str> {
    let Err(error) = result else {
        return Some("committed");
    };
    let serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) = error
    else {
        return None;
    };
    match (response.status_code.as_u16(), response.error.code) {
        (400, 50083) => Some("thread_archived"),
        _ if native => super::http::is_unknown_message(error).then_some("already_gone"),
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
        super::placeholder_cleanup::PlaceholderCleanupOperation::DeleteNonterminal.as_str(),
        outcome,
        detail.as_deref(),
    );
}

/// #3351: pure drain-defer decision for relay-placeholder records — `true` when
/// the live inflight row still anchors `candidate` as its `current_msg_id`.
fn orphan_drain_placeholder_is_live(current_msg_id: Option<u64>, candidate: u64) -> bool {
    candidate != 0 && current_msg_id == Some(candidate)
}

fn stranded_orphan_drain_should_delete(
    inflight_state: Option<&InflightTurnState>,
    candidate: u64,
) -> bool {
    if candidate == 0 {
        return false;
    }
    let legacy_owns = inflight_state.and_then(|state| state.status_message_id) == Some(candidate);
    let live_placeholder_owns = orphan_drain_placeholder_is_live(
        inflight_state.map(|state| state.current_msg_id),
        candidate,
    );
    !legacy_owns && !live_placeholder_owns
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingBindDrainOutcome {
    Missing,
    RemovedBoundPanel,
    Deferred,
    ReclassifiedToStranded,
    AlreadyStranded,
}

fn pending_bind_same_turn_window(
    entry: &StatusPanelOrphanEntry,
    inflight: Option<&InflightTurnState>,
) -> bool {
    let (Some(identity), Some(inflight)) = (entry.turn_identity.as_ref(), inflight) else {
        return false;
    };
    identity_matches_state(identity, inflight)
}

fn prepare_pending_bind_for_drain_in_root(
    root: &Path,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    inflight: Option<&InflightTurnState>,
) -> PendingBindDrainOutcome {
    let _guard = STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = load_channel_in_root(root, provider, token_hash, channel_id);
    let Some(index) = entries.iter().position(|entry| entry.id == panel_msg_id) else {
        return PendingBindDrainOutcome::Missing;
    };
    if !entries[index].is_pending_bind() {
        return PendingBindDrainOutcome::AlreadyStranded;
    }

    if inflight.and_then(|state| state.status_message_id) == Some(panel_msg_id) {
        entries.remove(index);
        save_channel_in_root(root, provider, token_hash, channel_id, &entries);
        return PendingBindDrainOutcome::RemovedBoundPanel;
    }

    if pending_bind_same_turn_window(&entries[index], inflight) {
        return PendingBindDrainOutcome::Deferred;
    }

    if entries[index].pending_bind_drain_cycles >= PENDING_BIND_GRACE_DRAIN_CYCLES {
        entries[index].reclassify_to_stranded();
        save_channel_in_root(root, provider, token_hash, channel_id, &entries);
        return PendingBindDrainOutcome::ReclassifiedToStranded;
    }

    entries[index].pending_bind_drain_cycles =
        entries[index].pending_bind_drain_cycles.saturating_add(1);
    save_channel_in_root(root, provider, token_hash, channel_id, &entries);
    PendingBindDrainOutcome::Deferred
}

fn prepare_pending_bind_for_drain(
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: u64,
    panel_msg_id: u64,
    inflight: Option<&InflightTurnState>,
) -> PendingBindDrainOutcome {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return PendingBindDrainOutcome::Missing;
    };
    prepare_pending_bind_for_drain_in_root(
        &root,
        provider,
        token_hash,
        channel_id,
        panel_msg_id,
        inflight,
    )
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
    drain_with(http, shared, provider, token_hash, |_| {}).await
}

/// `drain` with `before_last_check` run for each candidate between its first inflight read and
/// the last ownership check, where a late owner can appear.
async fn drain_with(
    http: &Arc<serenity::Http>,
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    token_hash: &str,
    mut before_last_check: impl FnMut(u64),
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
        // NOTE: this narrows but does not by itself close the check→delete gap — the
        // inflight gate below is what closes the TOCTOU against an in-flight
        // completion (see #3003 workflow r27).
        if !is_queued(provider, token_hash, channel_id, panel_msg_id) {
            continue;
        }
        // Pending-bind entries are crash-window protection for a just-sent live
        // panel. They are not delete intents until the bind window is conclusively
        // gone for at least two drain passes.
        let mut inflight_state =
            crate::services::discord::inflight::load_inflight_state(provider, channel_id);
        if entry.is_pending_bind() {
            match prepare_pending_bind_for_drain(
                provider,
                token_hash,
                channel_id,
                panel_msg_id,
                inflight_state.as_ref(),
            ) {
                PendingBindDrainOutcome::Missing => continue,
                PendingBindDrainOutcome::RemovedBoundPanel => {
                    cleared += 1;
                    continue;
                }
                PendingBindDrainOutcome::Deferred => continue,
                PendingBindDrainOutcome::ReclassifiedToStranded
                | PendingBindDrainOutcome::AlreadyStranded => {
                    inflight_state = crate::services::discord::inflight::load_inflight_state(
                        provider, channel_id,
                    );
                }
            }
        }
        if !is_queued(provider, token_hash, channel_id, panel_msg_id) {
            continue;
        }
        // #3003 (workflow r28): defer the delete only while the live inflight row
        // still owns THIS EXACT panel (`status_message_id == panel_msg_id`). In that
        // window the turn's completion/reclaim path may be editing the panel into its
        // final state, and the unlocked `delete_message` round-trip below would race
        // that completion and erase a freshly-finalized valid panel — the residual
        // TOCTOU the r26 `is_queued` recheck only narrows.
        //
        // Keying on turn identity (not bare channel presence, as r27 did) is required:
        // a channel-coarse gate deferred whenever ANY inflight existed, so a newer
        // turn re-occupying the channel — or a stale row pinned alive by a long-lived
        // tmux pane — would defer an OLD turn's orphan forever (the store is its only
        // reclaim path). A different/absent `status_message_id` means the live turn
        // does not own this orphan, so it is safe to delete now.
        if !stranded_orphan_drain_should_delete(inflight_state.as_ref(), panel_msg_id) {
            continue;
        }
        before_last_check(panel_msg_id);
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
    let native = kind == Some(StatusPanelOrphanKind::NativePlaceholder);
    if native {
        if provider != &ProviderKind::Claude || token_hash != shared.token_hash {
            return false;
        }
        let Some(bot) = bot_id(http, shared).await else {
            return false;
        };
        let msg = match channel.message(http, message).await {
            Ok(msg) if msg.channel_id == channel && msg.id == message => msg,
            Err(err) if super::http::is_unknown_message(&err) => {
                remove(provider, token_hash, channel_id, panel_msg_id);
                return true;
            }
            _ => return false,
        };
        if msg.author.id != bot
            || msg.content != INTAKE_ANCHOR
            || !msg.attachments.is_empty()
            || !msg.embeds.is_empty()
            || !msg.components.is_empty()
        {
            remove(provider, token_hash, channel_id, panel_msg_id);
            return true;
        }
        if !is_queued(provider, token_hash, channel_id, panel_msg_id) {
            return false;
        }
    } else if kind != Some(StatusPanelOrphanKind::Stranded) {
        return false;
    }
    let target = super::delete_ownership::DeleteTarget {
        provider,
        token_hash,
        channel_id,
        message_id: panel_msg_id,
    };
    let extent = native.then_some(super::delete_ownership::Extent::OReach);
    if !super::delete_ownership::delete_permitted(
        shared,
        target,
        extent,
        "status_panel_orphan_store_drain",
    ) {
        return false;
    }
    let delete_result = channel.delete_message(http, message).await;
    let terminal = terminal_delete_outcome(&delete_result, native);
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
