//! Best-effort Discord status for native Claude background runs. The transcript
//! observer and the click handler share only process-local card bindings.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};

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
use crate::services::claude_tui::activity::ChildCompletion;

pub(super) const CONNECT: &str = "adk:bg:connect";

type ThreadBinding = Arc<Mutex<Option<ChannelId>>>;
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
    let Ok(mut tail) = tail.try_lock_owned() else {
        return;
    };
    let Some(registry) = super::health::registry_for(shared) else {
        return;
    };
    let path = path.to_owned();
    tokio::spawn(async move {
        let Some(owner) = registry
            .shared_for_provider_on_channel(&super::ProviderKind::Claude, channel)
            .await
        else {
            return;
        };
        let Some(http) = owner.serenity_http_or_token_fallback() else {
            return;
        };
        tail.token_hash
            .get_or_insert_with(|| owner.token_hash.clone());
        if let Err(error) = tail.tick(&http, channel, &path, since).await {
            tracing::warn!(%channel, %error, "background subagent card observation deferred");
        }
    });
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

fn read_events(
    path: &Path,
    offset: Option<u64>,
    since: DateTime<Utc>,
) -> std::io::Result<(Vec<Event>, u64, u64)> {
    let len = std::fs::metadata(path)?.len();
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
    Ok((events, start, next))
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
        let offset = self.offset;
        let parent = path.to_owned();
        let (events, start, next) =
            tokio::task::spawn_blocking(move || read_events(&parent, offset, since))
                .await
                .map_err(std::io::Error::other)??;
        self.offset = Some(start);
        for event in events {
            self.apply_event(http, channel, path, event).await?;
        }
        self.offset = Some(next);
        for (id, agent) in &mut self.agents {
            agent.refresh(http, path, id).await?;
        }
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
                let child = self.agents.entry(agent.clone()).or_default();
                child.refresh(http, path, &agent).await?;
                if resumed {
                    child.finish(http, "알 수 없음", None).await?;
                }
                if child.running.is_none() {
                    if let Some(description) = description {
                        child.description = super::session_notice::preview(&description);
                    }
                    let (channel, message) = child.post(http, channel).await?;
                    if let Some(hash) = &self.token_hash {
                        super::status_panel_orphan_store::record_subagent_card(
                            hash,
                            channel.get(),
                            message.get(),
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
            return Ok(());
        };
        let Some((native, at)) = run.source.clone() else {
            return Ok(());
        };
        let (path, id) = (path.to_owned(), id.to_owned());
        let mut child = std::mem::take(&mut run.child);
        let (child, status) = tokio::task::spawn_blocking(move || {
            let status = child.refresh(&path, &native, &id, at);
            (child, status)
        })
        .await
        .map_err(std::io::Error::other)?;
        run.child = child;
        let Some(success) = status else {
            return Ok(());
        };
        self.finish(http, terminal_status(success), None).await
    }

    async fn finish(
        &mut self,
        http: &serenity::Http,
        status: &str,
        summary: Option<SubagentSummary>,
    ) -> serenity::Result<()> {
        if let Some(run) = &self.running {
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
        // Keep the button hidden until the child transcript can relay to its thread.
        let msg = super::outbound::notification_policy::progress(
            super::http::send_channel_message_with_components(
                http,
                channel,
                &self.content("진행 중", None),
                Vec::new(),
            ),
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
    http: &serenity::Http,
    channel: ChannelId,
    message: MessageId,
) -> serenity::Result<ChannelId> {
    let binding = CARDS
        .get(&message)
        .filter(|card| card.0 == channel)
        .map(|card| card.1.clone())
        .ok_or(serenity::Error::Other("subagent card unavailable"))?;
    connect_thread(http, channel, message, &binding).await
}

async fn connect_thread(
    http: &serenity::Http,
    channel: ChannelId,
    starter: MessageId,
    binding: &ThreadBinding,
) -> serenity::Result<ChannelId> {
    let mut bound = binding.lock().await;
    if let Some(thread) = *bound {
        return Ok(thread);
    }
    let builder = serenity::CreateThread::new("백그라운드 서브에이전트");
    let thread = match channel
        .create_thread_from_message(http, starter, builder)
        .await
    {
        Ok(thread) => thread,
        // Discord accepts only one thread per starter, including when the
        // create succeeded but its response was lost.
        Err(error) => http
            .get_channel(ChannelId::new(starter.get()))
            .await
            .ok()
            .and_then(serenity::Channel::guild)
            .filter(|thread| thread.parent_id == Some(channel))
            .ok_or(error)?,
    };
    *bound = Some(thread.id);
    Ok(thread.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::outbound::notification_policy::pinned;
    use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::json;

    #[tokio::test]
    async fn subagent_card_posts_silently_in_secretary_channels() {
        const SECRETARY: u64 = 828_801;
        const THREAD: u64 = 828_802;
        const GENERAL: u64 = 828_803;
        const QUIET_START: &str = "2026-12-05T14:00:00Z";
        let mut config = crate::config::Config::default();
        config.discord.secretary_channels = vec![SECRETARY.to_string()];
        let mock = await_within(
            MockDiscord::start_with(Arc::new(|method, path| {
                let channel = |id, kind, parent: Option<u64>| {
                    (200, json!({"id":id, "type":kind, "parent_id":parent, "guild_id":"42", "name":"test"}))
                };
                match (method.as_str(), path) {
                    ("GET", "/api/v10/channels/828801") => Some(channel(SECRETARY, 0, None)),
                    ("GET", "/api/v10/channels/828802") => Some(channel(THREAD, 11, Some(SECRETARY))),
                    ("GET", "/api/v10/channels/828803") => Some(channel(GENERAL, 0, None)),
                    ("POST", "/api/v10/channels/828801/messages") =>
                        Some((200, message_json(828_811, SECRETARY, 44, "", QUIET_START))),
                    ("POST", "/api/v10/channels/828803/messages") =>
                        Some((200, message_json(828_813, GENERAL, 44, "", QUIET_START))),
                    _ => None,
                }
            })),
            WAIT_CAP,
        ).await;
        let agent = Agent::default();
        for (source, target, at) in [
            (THREAD, SECRETARY, "2026-12-05T13:59:00Z"),
            (THREAD, SECRETARY, QUIET_START),
            (GENERAL, GENERAL, QUIET_START),
        ] {
            let post = agent.post(&mock.http, ChannelId::new(source));
            let (resolved, _) = await_within(pinned(&config, at.parse().unwrap(), post), WAIT_CAP)
                .await
                .unwrap();
            assert_eq!(resolved.get(), target);
        }
        let flags = |channel| {
            mock.successful_requests_for(channel)
                .iter()
                .map(|request| {
                    let (_, body) = request.split_once("/messages ").unwrap();
                    serde_json::from_str::<Value>(body).unwrap()["flags"].as_u64()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(flags(GENERAL), [None]);
        assert_eq!(flags(SECRETARY), [Some(4096), Some(4096)]);
    }
}
