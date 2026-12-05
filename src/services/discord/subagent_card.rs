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

pub(super) const CONNECT: &str = "adk:bg:connect";

type ThreadBinding = Arc<Mutex<Option<ChannelId>>>;
static CARDS: LazyLock<DashMap<MessageId, (ChannelId, ThreadBinding)>> =
    LazyLock::new(DashMap::new);
static TAILS: LazyLock<DashMap<(ChannelId, PathBuf), Arc<Mutex<Tail>>>> =
    LazyLock::new(DashMap::new);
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
        let offset = tail.offset;
        let Ok(Ok((events, next))) =
            tokio::task::spawn_blocking(move || read_events(&path, offset, since)).await
        else {
            return;
        };
        if !events.is_empty() {
            let Ok(http) = super::session_notice::provider_http(
                &*registry,
                &super::ProviderKind::Claude,
                channel,
            )
            .await
            else {
                return;
            };
            for event in events {
                tail.apply(&http, channel, event).await;
            }
        }
        tail.offset = Some(next);
    });
}

pub(super) enum Event {
    Start {
        tool: String,
        agent: String,
        description: Option<String>,
    },
    End {
        tool: Option<String>,
        agent: Option<String>,
        notice: Option<String>,
        success: bool,
        summary: Option<SubagentSummary>,
    },
}

pub(super) fn read_events(
    path: &Path,
    offset: Option<u64>,
    since: DateTime<Utc>,
) -> std::io::Result<(Vec<Event>, u64)> {
    let len = std::fs::metadata(path)?.len();
    let start = offset
        .filter(|offset| *offset <= len)
        .unwrap_or(len.saturating_sub(65_536));
    let mut events = Vec::new();
    let next = read_complete_lines(path, start, start.saturating_add(262_144), |_, line| {
        if let Ok(row) = serde_json::from_str::<Value>(line)
            && row["isSidechain"] != true
            && row["timestamp"]
                .as_str()
                .and_then(|t| t.parse::<DateTime<Utc>>().ok())
                .is_some_and(|time| time >= since)
        {
            record_events(&row, &mut events);
        }
    })?;
    Ok((events, next))
}

fn record_events(row: &Value, events: &mut Vec<Event>) {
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
                    notice: None,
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
            });
        }
    }

    let text = match row["type"].as_str() {
        Some("user") if row["isMeta"] == true => {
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
    if note.kind() == "subagent"
        && let Some(status) = note.status.filter(|s| notification_is_terminal(s))
    {
        events.push(Event::End {
            tool: note.tool_use_id,
            agent: note.task_id,
            notice: row["uuid"].as_str().map(str::to_owned),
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
    invocations: HashMap<String, String>,
    agents: HashMap<String, Agent>,
    notices: HashSet<String>,
}

#[derive(Default)]
struct Agent {
    description: String,
    thread: ThreadBinding,
    running: Option<(String, ChannelId, MessageId)>,
}

impl Tail {
    pub(super) async fn apply(&mut self, http: &serenity::Http, channel: ChannelId, event: Event) {
        let result = match event {
            Event::Start {
                tool,
                agent,
                description,
            } => {
                if self.invocations.contains_key(&tool) {
                    return;
                }
                let child = self.agents.entry(agent.clone()).or_default();
                if child.running.is_some() {
                    return;
                }
                self.invocations.insert(tool.clone(), agent);
                if let Some(description) = description {
                    child.description = super::session_notice::preview(&description);
                }
                child.post(http, channel, tool).await
            }
            Event::End {
                tool,
                agent,
                notice,
                success,
                summary,
            } => {
                // Some Claude versions report the original Agent tool ID after
                // resume. Scope that ID to the same child and ignore replays.
                let child = match tool.as_ref() {
                    Some(tool) => self.invocations.get(tool),
                    None => agent.as_ref(),
                };
                let Some(child) = child
                    .filter(|child| agent.as_ref().is_none_or(|id| id == *child))
                    .and_then(|id| self.agents.get_mut(id))
                else {
                    return;
                };
                if let Some(id) = notice {
                    if !self.notices.insert(id) {
                        return;
                    }
                } else if tool.as_ref() != child.running.as_ref().map(|(id, _, _)| id) {
                    return;
                }
                let Some((_, channel, message)) = child.running.take() else {
                    return;
                };
                let status = if success { "완료" } else { "실패" };
                let done = summary.as_ref().and_then(render_subagent_done_summary);
                let content = child.content(status, done.as_deref());
                super::http::edit_channel_message(http, channel, message, &content)
                    .await
                    .map(|_| ())
            }
        };
        if let Err(error) = result {
            tracing::warn!(%channel, %error, "background subagent status card delivery failed");
        }
    }
}

impl Agent {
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
        &mut self,
        http: &serenity::Http,
        source: ChannelId,
        tool: String,
    ) -> serenity::Result<()> {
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
        self.running = Some((tool, channel, msg.id));
        Ok(())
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
