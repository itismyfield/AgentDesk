//! Best-effort Discord status for native Claude background runs. The transcript
//! observer and the click handler share only process-local card bindings.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::SystemTime;

use adk_runtime::services::discord::tui_task_card;
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use poise::serenity_prelude as serenity;
use serde_json::Value;
use serenity::{ChannelId, ChannelType, MessageId};
use tokio::sync::Mutex;

use super::placeholder_live_events::{
    notification_is_error, notification_is_terminal, render_subagent_done_summary,
    status_events_from_json,
};
use super::task_notification_delivery::background_child_completion::read_complete_lines;
use crate::services::agent_protocol::{StatusEvent, SubagentSummary};
use crate::services::claude_tui::activity::{ChildCompletion, child_description};

pub(super) const CONNECT: &str = "adk:bg:connect";

type ThreadBinding = Arc<Mutex<Relay>>;

#[derive(Default)]
struct Relay {
    channel: Option<ChannelId>,
    parent: PathBuf,
    agent: String,
    native: Option<String>,
    relay_offset: u64,
    sent: u32,
    pending: VecDeque<String>,
    deferred: bool,
}

fn relay_output(content: &Value, pending: &mut VecDeque<String>) {
    use crate::domain::tool_summary::{class, safe_tool_summary};
    let mut push = |text: &str| {
        if !text.trim().is_empty() {
            pending.extend(super::formatting::split_message(
                &crate::utils::redact::redact_known_secrets(text),
            ));
        }
    };
    if let Some(text) = content.as_str() {
        push(text);
    }
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => push(block["text"].as_str().unwrap_or_default()),
            Some("tool_use") => {
                let name = block["name"].as_str().unwrap_or("Tool");
                let detail =
                    safe_tool_summary(name, &block["input"].to_string(), None).unwrap_or_default();
                push(format!("🔧 **{}** {detail}", class(name)).trim_end());
            }
            _ => {}
        }
    }
}

impl Relay {
    async fn relay(&mut self, http: &serenity::Http) {
        self.deferred = true;
        self.deferred = match self.flush(http).await {
            Ok(()) => false,
            Err(error) => {
                let terminal = matches!(&error,
                    serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
                    if matches!((response.status_code.as_u16(), response.error.code), (403 | 404, _) | (400, 50083))
                );
                tracing::warn!(%error, terminal, "background subagent relay failed");
                !terminal
            }
        };
    }

    async fn flush(&mut self, http: &serenity::Http) -> serenity::Result<()> {
        let Some(channel) = self.channel else {
            return Ok(());
        };
        let mut eof = false;
        loop {
            while let Some(chunk) = self.pending.front() {
                let nonce = format!("s{:016x}{:08x}", channel.get(), self.sent);
                let message = serenity::CreateMessage::new()
                    .content(chunk)
                    .nonce(serenity::Nonce::String(nonce))
                    .enforce_nonce(true);
                super::http::dispatch_channel_message(http, channel, message).await?;
                self.sent += 1;
                self.pending.pop_front();
            }
            if eof {
                return Ok(());
            }
            let (parent, agent, native, start) = (
                self.parent.clone(),
                self.agent.clone(),
                self.native.clone(),
                self.relay_offset,
            );
            let batch = tokio::task::spawn_blocking(move || {
                let mut pending = VecDeque::new();
                let (offset, eof) = ChildCompletion::read_output(
                    &parent,
                    native.as_deref(),
                    &agent,
                    start,
                    |content| relay_output(content, &mut pending),
                )?;
                Some((offset, pending, eof))
            })
            .await
            .map_err(std::io::Error::other)?;
            let Some(batch) = batch else { return Ok(()) };
            (self.relay_offset, self.pending, eof) = batch;
        }
    }
}

type SharedTail = Arc<Mutex<Tail>>;
static CARDS: LazyLock<DashMap<MessageId, (ChannelId, ThreadBinding)>> =
    LazyLock::new(DashMap::new);
static TAILS: LazyLock<DashMap<(ChannelId, PathBuf), SharedTail>> = LazyLock::new(DashMap::new);
static SINCE: OnceLock<DateTime<Utc>> = OnceLock::new();

/// A Discord thread opened from a message has the starter message's ID.
pub(super) fn is_output_thread(channel: ChannelId) -> bool {
    CARDS.contains_key(&MessageId::new(channel.get()))
}

pub(super) fn start_observing() {
    SINCE.get_or_init(Utc::now);
}

pub(super) fn observe(shared: &Arc<super::SharedData>, channel: ChannelId, path: &Path) {
    let since = *SINCE.get_or_init(Utc::now);
    let tail = TAILS.entry((channel, path.to_owned())).or_default().clone();
    let shared = Arc::clone(shared);
    let route = async move {
        super::health::registry_for(&shared)?
            .shared_for_provider_on_channel(&super::ProviderKind::Claude, channel)
            .await
    };
    drop(observe_tail(tail, channel, path, since, route));
}

fn observe_tail(
    tail: SharedTail,
    channel: ChannelId,
    path: &Path,
    since: DateTime<Utc>,
    route: impl Future<Output = Option<Arc<super::SharedData>>> + Send + 'static,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut tail = tail.try_lock_owned().ok()?;
    let idle = tail.token_hash.is_some() && !tail.has_running();
    if idle
        && std::fs::metadata(path).is_ok_and(|meta| {
            (Some(meta.len()), meta.modified().ok()) == (tail.offset, tail.modified)
        })
    {
        return None;
    }
    let path = path.to_owned();
    Some(tokio::spawn(async move {
        let result: serenity::Result<()> = async {
            let batch = if idle {
                let batch = Tail::scan(&path, tail.offset, since).await?;
                if batch.events.is_empty() {
                    tail.offset = Some(batch.next);
                    tail.modified = batch.modified;
                    return Ok(());
                }
                Some(batch)
            } else {
                None
            };
            let Some(owner) = route.await else {
                return Ok(());
            };
            let Some(http) = owner.serenity_http_or_token_fallback() else {
                return Ok(());
            };
            tail.token_hash
                .get_or_insert_with(|| owner.token_hash.clone());
            match batch {
                Some(batch) => tail.apply_batch(&http, channel, &path, batch).await,
                None => tail.tick(&http, channel, &path, since).await,
            }
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%channel, %error, "background subagent card observation deferred");
        }
    }))
}

enum Event {
    Start {
        tool: String,
        agent: String,
        description: Option<String>,
        source: Option<(String, DateTime<Utc>)>,
        resumed: bool,
        at: DateTime<Utc>,
    },
    End {
        tool: Option<String>,
        agent: Option<String>,
        notice_uuid: Option<String>,
        at: DateTime<Utc>,
        success: bool,
        summary: Option<SubagentSummary>,
    },
}

struct Batch {
    events: Vec<Event>,
    start: u64,
    next: u64,
    modified: Option<SystemTime>,
}

fn read_events(path: &Path, offset: Option<u64>, since: DateTime<Utc>) -> std::io::Result<Batch> {
    let metadata = std::fs::metadata(path)?;
    let len = metadata.len();
    let start = offset.filter(|offset| *offset <= len).unwrap_or_default();
    let mut events = Vec::new();
    let next = read_complete_lines(path, start, start.saturating_add(262_144), |_, line| {
        if let Ok(row) = serde_json::from_str::<Value>(line)
            && row["isSidechain"] != true
            && let Some(at) = row["timestamp"]
                .as_str()
                .and_then(|t| t.parse::<DateTime<Utc>>().ok())
            && at >= since
        {
            record_events(&row, at, &mut events);
        }
    })?;
    Ok(Batch {
        events,
        start,
        next,
        modified: (next == len).then(|| metadata.modified().ok()).flatten(),
    })
}

fn record_events(row: &Value, at: DateTime<Utc>, events: &mut Vec<Event>) {
    let source = || row["sessionId"].as_str().map(|id| (id.to_owned(), at));
    if row["type"] == "user" && row["message"]["content"].is_array() {
        for status in status_events_from_json(row) {
            match status {
                StatusEvent::SubagentStart {
                    tool_use_id: Some(tool),
                    agent_id: Some(agent),
                    background: true,
                    desc,
                    ..
                } => events.push(Event::Start {
                    tool,
                    agent,
                    source: source(),
                    resumed: false,
                    at,
                    description: desc.or_else(|| {
                        row["toolUseResult"]["description"]
                            .as_str()
                            .map(str::to_owned)
                    }),
                }),
                StatusEvent::SubagentEnd {
                    tool_use_id: Some(tool),
                    agent_id: agent,
                    success,
                    summary,
                    ack_only: false,
                    ..
                } => events.push(Event::End {
                    tool: Some(tool),
                    agent,
                    notice_uuid: None,
                    at,
                    success,
                    summary,
                }),
                _ => {}
            }
        }
        // Claude's successful SendMessage resume result differs from a message
        // queued for a running child. It carries the resumed agent's ID.
        if row["toolUseResult"]["success"] == true
            && let Some(agent) = row["toolUseResult"]["resumedAgentId"].as_str()
            && let Some(tool) = row["message"]["content"].as_array().and_then(|blocks| {
                blocks
                    .iter()
                    .find_map(|block| block["tool_use_id"].as_str())
            })
        {
            events.push(Event::Start {
                tool: tool.into(),
                agent: agent.into(),
                description: None,
                source: source(),
                resumed: true,
                at,
            });
        }
    }

    let origin = &row["origin"]["kind"];
    let native_notice = row["type"] == "user" && origin == "task-notification";
    let text = match row["type"].as_str() {
        Some("user") if native_notice || (row["isMeta"] == true && origin != "human") => {
            let content = &row["message"]["content"];
            content
                .as_str()
                .or_else(|| content.as_array()?.first()?["text"].as_str())
        }
        Some("attachment")
            if row["attachment"]["type"] == "queued_command"
                && row["attachment"]["commandMode"] == "task-notification" =>
        {
            row["attachment"]["prompt"].as_str()
        }
        _ => None,
    };
    let Some(text) = text.filter(|text| {
        super::session_notice::injected_prompt_policy::is_start_anchored_task_notification(text)
    }) else {
        return;
    };
    let note = tui_task_card::parse_task_notification(text);
    // Claude reports this intermediate state as completed while the agent waits.
    let waiting = note.summary.as_deref().is_some_and(|summary| {
        summary
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase()
            .ends_with(" is waiting on its own background work")
    });
    if note.kind() == "subagent"
        && !waiting
        && let Some(status) = note.status.filter(|s| notification_is_terminal(s))
    {
        events.push(Event::End {
            tool: note.tool_use_id,
            agent: note.task_id,
            notice_uuid: row["uuid"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            at,
            success: !notification_is_error(&status),
            summary: Some(SubagentSummary {
                tool_count: note.tool_uses.and_then(|n| n.parse().ok()),
                tokens: note.subagent_tokens.and_then(|n| n.parse().ok()),
                duration_secs: note
                    .duration_ms
                    .and_then(|n| n.parse::<u64>().ok())
                    .map(|ms| ms.div_ceil(1000)),
            }),
        });
    }
}

#[derive(Default)]
pub(super) struct Tail {
    offset: Option<u64>,
    modified: Option<SystemTime>,
    token_hash: Option<String>,
    invocations: HashMap<String, String>,
    agents: HashMap<String, Agent>,
    completed_notice_ids: HashSet<String>,
}

#[derive(Default)]
struct Agent {
    description: String,
    thread: ThreadBinding,
    running: Option<Running>,
}

struct Running {
    tool: String,
    channel: ChannelId,
    message: MessageId,
    source: Option<(String, DateTime<Utc>)>,
    started: DateTime<Utc>,
    resumed: bool,
    child: ChildCompletion,
    token_hash: Option<String>,
}

impl Tail {
    #[cfg(test)]
    pub(super) fn for_bot(token_hash: String) -> Self {
        Self {
            token_hash: Some(token_hash),
            ..Self::default()
        }
    }

    pub(super) async fn tick(
        &mut self,
        http: &serenity::Http,
        channel: ChannelId,
        path: &Path,
        since: DateTime<Utc>,
    ) -> serenity::Result<()> {
        let batch = Self::scan(path, self.offset, since).await?;
        self.apply_batch(http, channel, path, batch).await
    }

    fn has_running(&self) -> bool {
        self.agents.values().any(|agent| {
            agent.running.is_some() || agent.thread.try_lock().is_ok_and(|relay| relay.deferred)
        })
    }

    async fn scan(
        path: &Path,
        offset: Option<u64>,
        since: DateTime<Utc>,
    ) -> std::io::Result<Batch> {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || read_events(&path, offset, since))
            .await
            .map_err(std::io::Error::other)?
    }

    async fn apply_batch(
        &mut self,
        http: &serenity::Http,
        channel: ChannelId,
        path: &Path,
        batch: Batch,
    ) -> serenity::Result<()> {
        self.offset = Some(batch.start);
        for event in batch.events {
            self.apply_event(http, channel, path, event).await?;
        }
        for (id, agent) in &mut self.agents {
            agent.refresh(http, path, id).await?;
        }
        self.offset = Some(batch.next);
        self.modified = batch.modified;
        Ok(())
    }

    async fn apply_event(
        &mut self,
        http: &serenity::Http,
        channel: ChannelId,
        path: &Path,
        event: Event,
    ) -> serenity::Result<()> {
        match event {
            Event::Start {
                tool,
                agent,
                description,
                source,
                resumed,
                at,
            } => {
                if self.invocations.contains_key(&tool) {
                    return Ok(());
                }
                let child = self.agents.entry(agent.clone()).or_insert_with(|| Agent {
                    thread: Arc::new(Mutex::new(Relay {
                        parent: path.to_owned(),
                        agent: agent.clone(),
                        native: source.as_ref().map(|(native, _)| native.clone()),
                        ..Relay::default()
                    })),
                    ..Agent::default()
                });
                child.refresh(http, path, &agent).await?;
                if resumed {
                    child.finish(http, "알 수 없음", None).await?;
                }
                if child.running.is_none() {
                    let description = if description.is_none() && child.description.is_empty() {
                        let (path, agent) = (path.to_owned(), agent.clone());
                        tokio::task::spawn_blocking(move || child_description(&path, &agent))
                            .await
                            .ok()
                            .flatten()
                    } else {
                        description
                    };
                    if let Some(description) = description {
                        child.description = super::session_notice::preview(&description);
                    }
                    let (channel, message) = child.post(http, channel).await?;
                    if let Some(hash) = &self.token_hash {
                        super::status_panel_orphan_store::record_subagent_card(
                            hash,
                            channel.get(),
                            message.get(),
                            source.as_ref().map(|(native, launched)| {
                                super::status_panel_orphan_store::SubagentSource {
                                    parent: path.to_owned(),
                                    native: native.clone(),
                                    agent: agent.clone(),
                                    launched: *launched,
                                }
                            }),
                        );
                    }
                    child.running = Some(Running {
                        tool: tool.clone(),
                        channel,
                        message,
                        source,
                        started: at,
                        resumed,
                        child: ChildCompletion::default(),
                        token_hash: self.token_hash.clone(),
                    });
                    self.invocations.insert(tool, agent);
                }
            }
            Event::End {
                tool,
                agent,
                notice_uuid,
                at,
                success,
                summary,
            } => {
                let id = tool
                    .as_ref()
                    .map_or(agent.as_ref(), |tool| self.invocations.get(tool));
                let Some(child) = id
                    .filter(|child| agent.as_ref().is_none_or(|id| id == *child))
                    .and_then(|id| self.agents.get_mut(id))
                else {
                    return Ok(());
                };
                let Some(run) = &child.running else {
                    return Ok(());
                };
                // An agent-only notice can arrive late from a previous run.
                // A resumed run needs its own tool ID or child rollout evidence.
                let exact = tool.as_ref() == Some(&run.tool);
                let by_agent = !run.resumed && tool.is_none() && notice_uuid.is_some();
                if at < run.started
                    || !(exact || by_agent)
                    || notice_uuid
                        .as_ref()
                        .is_some_and(|id| self.completed_notice_ids.contains(id))
                {
                    return Ok(());
                }
                child
                    .finish(http, terminal_status(success), summary)
                    .await?;
                self.completed_notice_ids.extend(notice_uuid);
            }
        }
        Ok(())
    }
}

fn terminal_status(success: bool) -> &'static str {
    if success { "완료" } else { "실패" }
}

impl Agent {
    async fn refresh(
        &mut self,
        http: &serenity::Http,
        path: &Path,
        id: &str,
    ) -> serenity::Result<()> {
        let Some(run) = &mut self.running else {
            if let Ok(mut relay) = self.thread.try_lock()
                && relay.deferred
            {
                relay.relay(http).await;
            }
            return Ok(());
        };
        if let Some((native, at)) = run.source.clone() {
            let (path, id) = (path.to_owned(), id.to_owned());
            let mut child = std::mem::take(&mut run.child);
            let (child, status) = tokio::task::spawn_blocking(move || {
                let status = child.refresh(&path, &native, &id, at);
                (child, status)
            })
            .await
            .map_err(std::io::Error::other)?;
            run.child = child;
            if let Some(success) = status {
                return self.finish(http, terminal_status(success), None).await;
            }
        }
        if let Ok(mut relay) = self.thread.try_lock() {
            relay.relay(http).await;
        }
        Ok(())
    }

    async fn finish(
        &mut self,
        http: &serenity::Http,
        status: &str,
        summary: Option<SubagentSummary>,
    ) -> serenity::Result<()> {
        if let Some(run) = &self.running {
            self.thread.lock().await.relay(http).await;
            let done = summary.as_ref().and_then(render_subagent_done_summary);
            let edit = super::http::edit_channel_message(
                http,
                run.channel,
                run.message,
                &self.content(status, done.as_deref()),
            )
            .await;
            if let Err(error) = edit {
                if !super::http::is_unknown_message(&error) {
                    return Err(error);
                }
                CARDS.remove(&run.message);
            }
            if let Some(hash) = &run.token_hash {
                super::status_panel_orphan_store::forget_subagent_card(
                    hash,
                    run.channel.get(),
                    run.message.get(),
                );
            }
            self.running = None;
        }
        Ok(())
    }

    fn content(&self, status: &str, done: Option<&str>) -> String {
        format!(
            "**백그라운드 서브에이전트 · {status}**\n{}\n{}",
            self.description,
            done.unwrap_or_default()
        )
        .trim_end()
        .to_owned()
    }

    async fn post(
        &self,
        http: &serenity::Http,
        source: ChannelId,
    ) -> serenity::Result<(ChannelId, MessageId)> {
        let mut target = http.get_channel(source).await?;
        if let serenity::Channel::Guild(channel) = &target
            && matches!(
                channel.kind,
                ChannelType::PublicThread | ChannelType::NewsThread
            )
            && let Some(parent) = channel.parent_id
        {
            let candidate = http.get_channel(parent).await?;
            if matches!(&candidate, serenity::Channel::Guild(c) if matches!(c.kind, ChannelType::Text | ChannelType::News))
            {
                target = candidate;
            }
        }
        let channel = target.id();
        let can_connect = matches!(target, serenity::Channel::Guild(c) if matches!(c.kind, ChannelType::Text | ChannelType::News));
        let components = if can_connect {
            vec![serenity::CreateActionRow::Buttons(vec![
                serenity::CreateButton::new(CONNECT).label("스레드 연결"),
            ])]
        } else {
            Vec::new()
        };
        let msg = super::http::send_channel_message_with_components(
            http,
            channel,
            &self.content("진행 중", None),
            components,
        )
        .await?;
        if can_connect {
            CARDS.insert(msg.id, (channel, self.thread.clone()));
        }
        Ok((channel, msg.id))
    }
}

pub(super) async fn connect(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
) -> String {
    let message = &component.message;
    let channel = component.channel_id;
    let allowed = component
        .member
        .as_ref()
        .and_then(|m| m.permissions)
        .is_some_and(|p| {
            p.contains(
                serenity::Permissions::VIEW_CHANNEL | serenity::Permissions::CREATE_PUBLIC_THREADS,
            )
        });
    if component.guild_id.is_none()
        || message.channel_id != channel
        || message.author.id != ctx.cache.current_user().id
        || !allowed
    {
        return "스레드를 연결할 권한이 없습니다.".into();
    }
    match connect_card(&ctx.http, channel, message.id).await {
        Ok(thread) => format!("<#{thread}>"),
        Err(error) => {
            tracing::warn!(%channel, %error, "background subagent thread creation failed");
            "스레드 연결에 실패했습니다.".into()
        }
    }
}

pub(super) async fn connect_card(
    http: &Arc<serenity::Http>,
    channel: ChannelId,
    message: MessageId,
) -> serenity::Result<ChannelId> {
    let binding = CARDS
        .get(&message)
        .filter(|card| card.0 == channel)
        .map(|card| card.1.clone())
        .ok_or(serenity::Error::Other("subagent card unavailable"))?;
    let mut bound = binding.lock_owned().await;
    if let Some(thread) = bound.channel {
        return Ok(thread);
    }
    let builder = serenity::CreateThread::new("백그라운드 서브에이전트");
    let thread = match channel
        .create_thread_from_message(http, message, builder)
        .await
    {
        Ok(thread) => thread,
        Err(error) => http
            .get_channel(ChannelId::new(message.get()))
            .await
            .ok()
            .and_then(serenity::Channel::guild)
            .filter(|thread| thread.parent_id == Some(channel))
            .ok_or(error)?,
    };
    bound.channel = Some(thread.id);
    let http = http.clone();
    tokio::spawn(async move { bound.relay(&http).await });
    Ok(thread.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::json;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn quiet_tail_skips_unchanged_and_needs_no_route_for_unrelated_lines() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_owned();
        let since = Utc::now();
        let tail = Arc::new(Mutex::new(Tail::for_bot("quiet-tail".into())));
        let observe = || {
            observe_tail(tail.clone(), ChannelId::new(828_803), &path, since, async {
                panic!("ordinary transcript lines must not look up a bot")
            })
        };
        let unrelated = json!({"type":"assistant","timestamp":since});
        for _ in 0..2 {
            writeln!(file, "{unrelated}").unwrap();
            await_within(observe().unwrap(), WAIT_CAP).await.unwrap();
            assert_eq!(
                tail.lock().await.offset,
                Some(file.as_file().metadata().unwrap().len())
            );
            for _ in 0..5 {
                assert!(observe().is_none(), "unchanged polls need no read task");
            }
        }
        write!(file, "{{").unwrap();
        await_within(observe().unwrap(), WAIT_CAP).await.unwrap();
        let tail = tail.lock().await;
        assert_eq!(
            tail.offset,
            Some(file.as_file().metadata().unwrap().len() - 1)
        );
        assert!(tail.modified.is_none());
    }

    #[tokio::test]
    async fn subagent_card_from_a_thread_posts_in_its_parent_channel() {
        const PARENT: u64 = 828_801;
        const THREAD: u64 = 828_802;
        let failed_edit = AtomicBool::new(false);
        let mock = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                let channel = |id, kind, parent: Option<u64>| {
                    (200, json!({"id":id, "type":kind, "parent_id":parent, "guild_id":"42", "name":"test"}))
                };
                match (method.as_str(), path) {
                    ("GET", "/api/v10/channels/828801") => Some(channel(PARENT, 0, None)),
                    ("GET", "/api/v10/channels/828802") => Some(channel(THREAD, 11, Some(PARENT))),
                    ("POST", "/api/v10/channels/828801/messages") =>
                        Some((200, message_json(828_811, PARENT, 44, "", "2026-12-05T14:00:00Z"))),
                    ("PATCH", "/api/v10/channels/828801/messages/828811")
                        if !failed_edit.swap(true, Ordering::Relaxed) =>
                        Some((403, json!({"code":50013,"message":"Missing Permissions"}))),
                    ("PATCH", "/api/v10/channels/828801/messages/828811") =>
                        Some((200, message_json(828_811, PARENT, 44, "", "2026-12-05T14:00:00Z"))),
                    _ => None,
                }
            })),
            WAIT_CAP,
        ).await;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let at = Utc::now();
        writeln!(
            file,
            "{}",
            json!({"timestamp":at,"type":"user",
            "message":{"content":[{"type":"tool_result","tool_use_id":"tool"}]},
            "toolUseResult":{"status":"async_launched","agentId":"child"}})
        )
        .unwrap();
        writeln!(file, "{}", json!({"timestamp":at,"type":"user","uuid":"notice",
            "origin":{"kind":"task-notification"},
            "message":{"content":"<task-notification><task-id>child</task-id><tool-use-id>tool</tool-use-id><status>completed</status><summary>Agent finished</summary></task-notification>"}})).unwrap();
        let mut tail = Tail::default();
        let channel = ChannelId::new(THREAD);
        let first = await_within(tail.tick(&mock.http, channel, file.path(), at), WAIT_CAP).await;
        assert!(first.is_err());
        assert_eq!((tail.offset, tail.modified), (Some(0), None));
        assert!(tail.has_running());

        await_within(tail.tick(&mock.http, channel, file.path(), at), WAIT_CAP)
            .await
            .unwrap();
        assert!(!tail.has_running());
        let mut writes = mock.successful_requests_for(PARENT);
        writes.retain(|call| !call.starts_with("GET "));
        let [post, edit] = writes.as_slice() else {
            panic!("expected one parent card and one completion: {writes:?}");
        };
        assert!(
            post.starts_with("POST /api/v10/channels/828801/messages ") && post.contains("진행 중")
        );
        assert!(
            edit.starts_with("PATCH /api/v10/channels/828801/messages/828811 ")
                && edit.contains("완료")
        );
        assert!(
            mock.requests_for(THREAD)
                .iter()
                .all(|call| call.starts_with("GET "))
        );
        CARDS.remove(&MessageId::new(828_811));
    }

    #[tokio::test]
    async fn resumed_card_recovers_description_when_the_first_start_was_missed() {
        let start = MockDiscord::start_with(Arc::new(|method, _| {
            let body = if method.as_str() == "GET" {
                json!({"id":828_804, "type":0, "guild_id":"42", "name":"test"})
            } else {
                message_json(828_821, 828_804, 44, "", "2026-12-05T14:00:00Z")
            };
            Some((200, body))
        }));
        let mock = await_within(start, WAIT_CAP).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("parent.jsonl");
        let children = dir.path().join("parent/subagents");
        std::fs::create_dir_all(children.join("agent-..")).unwrap();
        for (agent, meta) in [
            ("child", r#"{"description":"Skill audit"}"#),
            ("../escape", r#"{"description":"escaped"}"#),
            ("broken", "{"),
        ] {
            std::fs::write(children.join(format!("agent-{agent}.meta.json")), meta).unwrap();
        }
        let at = Utc::now();
        let mut rows = String::new();
        for agent in ["child", "../escape", "broken", "missing"] {
            let resume = json!({"timestamp":at,"type":"user",
                "message":{"content":[{"type":"tool_result","tool_use_id":agent}]},
                "toolUseResult":{"success":true,"resumedAgentId":agent}});
            let done = json!({"timestamp":at,"type":"user","uuid":agent,"origin":{"kind":"task-notification"},
                "message":{"content":format!("<task-notification><task-id>{agent}</task-id><tool-use-id>{agent}</tool-use-id><status>completed</status><summary>Agent finished</summary></task-notification>")}});
            rows.push_str(&format!("{resume}\n{done}\n"));
        }
        std::fs::write(&path, rows).unwrap();
        let mut tail = Tail::default();
        let tick = tail.tick(&mock.http, ChannelId::new(828_804), &path, at);
        await_within(tick, WAIT_CAP).await.unwrap();
        CARDS.remove(&MessageId::new(828_821));

        let mut writes = mock.successful_requests_for(828_804);
        writes.retain(|call| !call.starts_with("GET "));
        assert_eq!(writes.len(), 8, "{writes:?}");
        for (index, call) in writes.iter().enumerate() {
            let body: Value = serde_json::from_str(&call[call.find('{').unwrap()..]).unwrap();
            let status = ["진행 중", "완료"][index % 2];
            let description = if index < 2 { "\nSkill audit" } else { "" };
            let card = format!("**백그라운드 서브에이전트 · {status}**{description}");
            assert_eq!(body["content"], card);
        }
    }
}
