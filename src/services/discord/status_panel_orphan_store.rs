//! ```text
//! runtime/discord_status_panel_orphans/<provider>/<token_hash>/<channel_id>.json
//! ```
//!
//! Path resolution is split into `*_in_root` helpers so tests inject an explicit
//! temp root instead of mutating the global `AGENTDESK_ROOT_DIR` env var.

use super::subagent_events::{Event, read_events, terminal_status};
use crate::services::agent_protocol::SubagentSummary;
use crate::services::claude_tui::activity::ChildCompletion;
use adk_runtime::services::discord_http::admitted;
use std::fs;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
#[path = "subagent_card/usage_summary.rs"]
mod usage_summary;
pub use usage_summary::render_subagent_usage;

use poise::serenity_prelude as serenity;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::services::discord::a2ui::DiscordMessage;
use crate::services::discord::runtime_store;
use crate::services::discord::runtime_store::channel_store_path::{
    channel_file_path_in_root, provider_dir_in_root,
};
use crate::services::provider::ProviderKind;

static STORE_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StatusPanelOrphanKind {
    SubagentCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSource {
    pub parent: std::path::PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<u64>,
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

    pub fn closing_summary(
        &self,
        summary: Option<SubagentSummary>,
        ended: chrono::DateTime<chrono::Utc>,
    ) -> SubagentSummary {
        let elapsed = (ended - self.launched).to_std().ok();
        let mut summary = summary.unwrap_or_default();
        summary.duration_secs = summary.duration_secs.or(elapsed.map(|time| time.as_secs()));
        summary
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Projection {
    status: Option<&'static str>,
    summary: Option<SubagentSummary>,
    closed: bool,
}

impl Projection {
    fn end(status: Option<&'static str>, summary: Option<SubagentSummary>) -> Self {
        Self {
            status,
            summary,
            closed: true,
        }
    }
}

#[derive(Default)]
struct Cursor {
    offset: Option<u64>,
    file: Option<(u64, u64)>,
    native: Option<String>,
    waiting: bool,
    child: ChildCompletion,
}

impl Cursor {
    fn advance(&mut self, source: &SubagentSource) -> Option<Projection> {
        use crate::services::tui_o::shadow::capture::{file_identity, stat};
        let fallback = |waiting: bool| Some(Projection::end(waiting.then_some("알 수 없음"), None));
        let meta = match stat::path(&source.parent) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return fallback(self.waiting),
            Err(_) => return None,
        };
        let file = file_identity(&meta);
        if self.file.replace(file).is_some_and(|prior| prior != file) {
            self.offset = None;
        }
        if self.offset.unwrap_or(source.offset) > meta.len() {
            return fallback(self.waiting);
        }
        if self.offset.is_none() {
            self.native = match super::subagent_events::recorded_launch(
                &source.parent,
                source.offset,
                source.launched,
                &source.agent,
                &source.tool,
            ) {
                Ok(Some(Event::Start { native, .. })) => native,
                Ok(_) => return fallback(self.waiting),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return fallback(self.waiting);
                }
                Err(_) => return None,
            };
            self.offset = Some(source.offset);
            self.waiting = false;
        }
        while let Some(start) = self.offset.filter(|offset| *offset < meta.len()) {
            let batch = match read_events(&source.parent, Some(start), source.launched) {
                Ok(batch) if batch.start == start => batch,
                Ok(_) => return fallback(self.waiting),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return fallback(self.waiting);
                }
                Err(_) => return None,
            };
            for event in batch.events {
                match event {
                    Event::Start {
                        agent,
                        tool,
                        resumed: true,
                        ..
                    } if agent == source.agent && tool != source.tool => {
                        return fallback(self.waiting);
                    }
                    Event::End {
                        tool,
                        agent,
                        notice_uuid,
                        success,
                        stopped,
                        waiting,
                        summary,
                        at,
                    } if source.matches_end(
                        tool.as_deref(),
                        agent.as_deref(),
                        notice_uuid.is_some(),
                    ) || (self.waiting
                        && tool.is_none()
                        && notice_uuid.is_some()
                        && agent.as_deref() == Some(source.agent.as_str())) =>
                    {
                        if !waiting {
                            return Some(Projection::end(
                                Some(terminal_status(success, stopped)),
                                Some(source.closing_summary(summary, at)),
                            ));
                        }
                        self.waiting = true;
                    }
                    _ => {}
                }
            }
            self.offset = Some(batch.next);
            if batch.modified.is_some() || batch.next == batch.start {
                break;
            }
        }
        if chrono::Utc::now() - source.launched >= chrono::Duration::hours(24) {
            return fallback(self.waiting);
        }
        let status = if self.waiting {
            SUBAGENT_WAITING
        } else {
            terminal_status(
                self.child.refresh(
                    &source.parent,
                    self.native.as_deref()?,
                    &source.agent,
                    source.launched,
                )?,
                false,
            )
        };
        Some(Projection {
            status: Some(status),
            summary: None,
            closed: false,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StatusPanelOrphanEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent: Option<SubagentSource>,
    id: u64,
    kind: StatusPanelOrphanKind,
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
    if !entries.iter().any(|existing| existing.id == entry.id) {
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
    serde_json::from_str(&raw).map_err(|_| OrphanStoreError::Parse)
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

#[derive(Default)]
struct Recovery {
    cursor: Cursor,
    last: Option<Projection>,
    cleared: bool,
    origin: Option<serenity::ChannelId>,
}

enum LookupFailure {
    Missing,
    Detached,
    Retry,
}

type RecoveryKey = (String, u64, u64);
type SharedRecovery = Arc<tokio::sync::Mutex<Recovery>>;
static RECOVERING: LazyLock<dashmap::DashMap<RecoveryKey, SharedRecovery>> =
    LazyLock::new(dashmap::DashMap::new);

pub struct RecordedCard {
    key: RecoveryKey,
    source: Option<SubagentSource>,
    recovery: SharedRecovery,
    observed: Option<serenity::ChannelId>,
}

impl RecordedCard {
    fn open(
        token: &str,
        channel: u64,
        entry: StatusPanelOrphanEntry,
        observed: Option<serenity::ChannelId>,
    ) -> Self {
        let key = (token.to_owned(), channel, entry.id);
        let recovery = RECOVERING.entry(key.clone()).or_default().clone();
        Self {
            key,
            source: entry.subagent,
            recovery,
            observed,
        }
    }

    async fn load(
        &self,
        http: &serenity::Http,
        bot: Option<serenity::UserId>,
    ) -> Result<(Value, serenity::ChannelId), LookupFailure> {
        let channel = serenity::ChannelId::new(self.key.1);
        let id = serenity::MessageId::new(self.key.2);
        let raw = super::http::channel_message_value(http, channel, id)
            .await
            .map_err(|e| {
                if super::http::is_unknown_message(&e) {
                    LookupFailure::Missing
                } else {
                    LookupFailure::Retry
                }
            })?;
        let bot = match bot {
            Some(bot) => bot,
            None => {
                admitted(http.get_current_user())
                    .await
                    .map_err(|_| LookupFailure::Retry)?
                    .id
            }
        };
        let origin = super::thread_api::connect_button(&raw["components"], channel)
            .map_or(channel, |(_, source)| source);
        if raw["id"] != id.to_string()
            || raw["channel_id"] != channel.to_string()
            || raw["author"]["id"] != bot.to_string()
            || self
                .source
                .as_ref()
                .and_then(|s| s.origin)
                .is_some_and(|expected| expected != origin.get())
        {
            return Err(LookupFailure::Retry);
        }
        Ok((raw, origin))
    }

    pub async fn update(&self, http: &Arc<serenity::Http>, bot: Option<serenity::UserId>) -> bool {
        let mut state = self.recovery.lock().await;
        if state.cleared {
            return true;
        }
        match self.project(http, bot, &mut state).await {
            Ok(true) | Err(LookupFailure::Missing) => self.clear(&mut state),
            Err(LookupFailure::Detached) => {
                RECOVERING.remove_if(&self.key, |_, current| Arc::ptr_eq(current, &self.recovery));
                return true;
            }
            _ => {}
        }
        state.cleared
            || self.observed.is_some() && state.origin.is_some() && self.observed != state.origin
    }

    async fn project(
        &self,
        http: &Arc<serenity::Http>,
        bot: Option<serenity::UserId>,
        state: &mut Recovery,
    ) -> Result<bool, LookupFailure> {
        let first = if state.origin.is_none() {
            let root =
                runtime_store::discord_status_panel_orphans_root().ok_or(LookupFailure::Retry)?;
            let entries =
                load_channel_checked_in_root(&root, &ProviderKind::Claude, &self.key.0, self.key.1)
                    .map_err(|_| LookupFailure::Retry)?;
            if !entries
                .iter()
                .any(|e| e.id == self.key.2 && e.subagent == self.source)
            {
                return Err(LookupFailure::Detached);
            }
            let (raw, origin) = self.load(http, bot).await?;
            state.origin = Some(origin);
            Some(raw)
        } else {
            None
        };
        if self.observed.is_some() && self.observed != state.origin {
            return Ok(false);
        }
        let target = match (&self.source, state.last.filter(|p| p.closed)) {
            (_, Some(target)) => target,
            (None, _) => Projection::end(None, None),
            (Some(source), _) => {
                let source = source.clone();
                let mut cursor = std::mem::take(&mut state.cursor);
                let (cursor, target) = tokio::task::spawn_blocking(move || {
                    let target = cursor.advance(&source);
                    (cursor, target)
                })
                .await
                .map_err(|_| LookupFailure::Retry)?;
                state.cursor = cursor;
                target.ok_or(LookupFailure::Retry)?
            }
        };
        if !target.closed && state.last == Some(target) {
            return Ok(false);
        }
        if target.closed {
            state.last = Some(target);
        }
        let raw = match first {
            Some(raw) => raw,
            None => {
                let (raw, origin) = self.load(http, bot).await?;
                if Some(origin) != state.origin {
                    return Err(LookupFailure::Retry);
                }
                raw
            }
        };
        let closed = edit_projection(http, self.key.1.into(), self.key.2.into(), &raw, target)
            .await
            .ok_or(LookupFailure::Retry)?;
        state.last = Some(target);
        Ok(closed)
    }

    fn clear(&self, state: &mut Recovery) {
        state.cleared = true;
        forget_subagent_card(&self.key.0, self.key.1, self.key.2);
    }
}

pub fn for_observation(
    token: &str,
    channel: u64,
    parent: &Path,
    since: chrono::DateTime<chrono::Utc>,
) -> Vec<RecordedCard> {
    let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
        return Vec::new();
    };
    load_pending_entries_in_root(&root, &ProviderKind::Claude, token)
        .into_iter()
        .filter(|(dst, entry)| {
            *dst != 0
                && entry.id != 0
                && entry.subagent.as_ref().is_some_and(|s| {
                    s.parent == parent
                        && s.origin.is_none_or(|origin| origin == channel)
                        && s.launched < since
                })
        })
        .map(|(dst, entry)| RecordedCard::open(token, dst, entry, Some(channel.into())))
        .collect()
}

async fn edit_projection(
    http: &Arc<serenity::Http>,
    channel: serenity::ChannelId,
    id: serenity::MessageId,
    raw: &Value,
    projection: Projection,
) -> Option<bool> {
    let parts = &raw["components"][0]["components"];
    let boxed = parts[0]["content"].as_str();
    let start = if boxed.is_some() { "\n-# " } else { "**" };
    let text = boxed.or(raw["content"].as_str()).unwrap_or_default();
    let label = |status| format!("{start}백그라운드 서브에이전트 · {status}");
    let mut states = ["진행 중", SUBAGENT_WAITING, "완료", "실패", "멈춤"].into_iter();
    let Some((status, (header, detail))) =
        states.find_map(|s| Some((s, text.split_once(&label(s))?)))
    else {
        return Some(true);
    };
    let terminal = matches!(status, "완료" | "실패" | "멈춤");
    let target = projection
        .status
        .unwrap_or(if terminal { status } else { "알 수 없음" });
    let usage = projection.summary.as_ref().and_then(render_subagent_usage);
    let next = match (target, usage) {
        (_, Some(usage)) if boxed.is_some() => format!(" · {usage}"),
        (_, Some(usage)) => format!("** · {usage}"),
        (SUBAGENT_WAITING | "알 수 없음", _) if terminal && boxed.is_some() => String::new(),
        ("실패" | "멈춤", _) => detail.replacen(" · Done ", " · ", 1),
        _ => detail.to_owned(),
    };
    if status == target && detail == next {
        return Some(projection.closed);
    }
    let detail = next;
    let text = format!("{header}{}{detail}", label(target));
    let edit = if boxed.is_some() {
        let body = subagent_message(&text, target, parts.get(1).cloned());
        super::http::dispatch_channel_edit(http, channel, id, body).await
    } else {
        super::http::edit_channel_message(http, channel, id, &text).await
    };
    match edit {
        Ok(_) => Some(projection.closed),
        Err(e) => super::http::is_unknown_message(&e).then_some(true),
    }
}

/// Track a live status card for restart finalization through the orphan store.
pub fn record_subagent_card(
    token_hash: &str,
    channel: u64,
    message: u64,
    source: Option<SubagentSource>,
) {
    if let Some(root) = runtime_store::discord_status_panel_orphans_root() {
        let entry = StatusPanelOrphanEntry {
            subagent: source,
            id: message,
            kind: StatusPanelOrphanKind::SubagentCard,
        };
        let _ = upsert_entry_in_root(&root, &ProviderKind::Claude, token_hash, channel, entry);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn subagent_cards(token_hash: &str) -> Vec<(u64, u64)> {
    runtime_store::discord_status_panel_orphans_root().map_or_else(Vec::new, |root| {
        load_pending_entries_in_root(&root, &ProviderKind::Claude, token_hash)
            .into_iter()
            .map(|(channel, entry)| (channel, entry.id))
            .collect()
    })
}

pub fn forget_subagent_card(token_hash: &str, channel: u64, message: u64) {
    if let Some(root) = runtime_store::discord_status_panel_orphans_root() {
        remove_in_root(&root, &ProviderKind::Claude, token_hash, channel, message);
    }
    RECOVERING.remove(&(token_hash.to_owned(), channel, message));
}

pub async fn drain(
    http: &Arc<serenity::Http>,
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    token_hash: &str,
) -> usize {
    if provider != &ProviderKind::Claude || shared.token_hash != token_hash {
        return 0;
    }
    let pending = {
        let Some(root) = runtime_store::discord_status_panel_orphans_root() else {
            return 0;
        };
        load_pending_entries_in_root(&root, provider, token_hash)
    };
    let bot = shared
        .http
        .cached_serenity_ctx
        .get()
        .map(|ctx| ctx.cache.current_user().id);
    let boot = adk_runtime::services::process_boot::initialize().started_at_ms;
    let mut cleared = 0usize;
    for (channel_id, entry) in pending {
        if channel_id == 0 || entry.id == 0 {
            continue;
        }
        if serenity::MessageId::new(entry.id)
            .created_at()
            .timestamp_millis()
            < boot
            && RecordedCard::open(token_hash, channel_id, entry, None)
                .update(http, bot)
                .await
        {
            cleared += 1;
        }
    }
    cleared
}

#[cfg(test)]
#[path = "status_panel_orphan_store_tests.rs"]
pub(in crate::services::discord) mod tests;
