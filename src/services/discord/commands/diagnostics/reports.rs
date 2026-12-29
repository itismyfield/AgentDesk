use super::super::node::choice::{computer_name, registry_nodes};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use crate::domain::ids::ChannelId;

use super::super::super::adk_session::build_namespaced_session_key;
use super::super::super::admin_host_guard::diagnostic_pane;
use super::super::super::formatting::tool_markdown::truncate_chars;
use super::super::super::session_locator::current_row;
use super::super::super::{
    Intervention, SharedData,
    mailbox_ops::{mailbox_queue_snapshots, mailbox_snapshot},
    mailbox_probe::{observed_channel_turn, settled_turn_channels},
};
use crate::db::dispatched_sessions::load_session_event_payload_pg;
use crate::db::session_status::{AWAITING_BG, DISCONNECTED, is_active_status};
use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
use crate::services::turn_orchestrator::{
    pending_queue_item_to_intervention, read_catalog, read_channel_queue,
};

async fn fetch_raw_provider_session_id(
    session_key: Option<&str>,
    provider: &ProviderKind,
) -> Option<String> {
    let session_key = session_key?;
    super::super::super::internal_api::get_provider_session_id(session_key, Some(provider.as_str()))
        .await
        .ok()
        .and_then(|json| {
            json.get("raw_provider_session_id")
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
}

fn channel_state(recovering: bool, active: Option<bool>) -> &'static str {
    match (recovering, active) {
        (true, _) => "recovering",
        (false, Some(true)) => "working",
        (false, Some(false)) => "idle",
        (false, None) => "unknown",
    }
}

pub(in crate::services::discord::commands) struct Diagnostics {
    name: Option<String>,
    key: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    stored_active: Option<bool>,
    pub node: String,
}

pub(in crate::services::discord::commands) async fn diagnostic_keys(
    pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    active: Option<bool>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    cached_name: Option<String>,
) -> Diagnostics {
    let mut model = None;
    let mut stored_active = None;
    let mut key = cached_name.map(|name| {
        let name = provider.build_tmux_session_name(&name);
        build_namespaced_session_key(token_hash, provider, &name)
    });
    let mut cwd = None;
    let mut node = "확인 불가".to_owned();
    if let Some(pool) = pool
        && let Ok(stored) = current_row(pool, token_hash, provider, channel_id.get())
            .await
            .inspect_err(|error| tracing::warn!(%channel_id, %error, "stored session unreadable"))
    {
        let payload = match stored {
            Some((_, stored)) => {
                let result = load_session_event_payload_pg(pool, &stored).await;
                key = Some(stored);
                result
            }
            None => Ok(None),
        };
        if let Ok(row) = payload {
            node = "실행 중인 세션 없음".to_owned();
            if let Some(row) = row {
                cwd = row["cwd"].as_str().map(str::to_owned);
                if row["status"] != DISCONNECTED {
                    stored_active = row["status"]
                        .as_str()
                        .map(|s| is_active_status(s) || s == AWAITING_BG);
                    model = row["model"].as_str().map(str::to_owned);
                    node = row["instance_id"]
                        .as_str()
                        .unwrap_or("확인 불가")
                        .to_owned();
                }
            }
        }
    }
    if node == "실행 중인 세션 없음" && active == Some(true) {
        node = "확인 불가".to_owned();
    }
    let terminal = key.as_deref().filter(|_| provider.supports_tui_hosting());
    let name = terminal.and_then(tmux_name_from_session_key);
    Diagnostics {
        name,
        key,
        cwd,
        model,
        stored_active,
        node,
    }
}

fn pane_line(provider: &ProviderKind, pane: &str) -> String {
    if provider.supports_tui_hosting() {
        format!("\n- pane: `{pane}`")
    } else {
        String::new()
    }
}

pub async fn build_health_report(shared: &Arc<SharedData>, provider: &ProviderKind) -> String {
    let mailbox_snapshots = shared.mailboxes.snapshot_all().await;
    let running = settled_turn_channels(shared)
        .await
        .with_mailboxes(&mailbox_snapshots);
    let active_request_count = match running.complete() {
        true => running.channels.len().to_string(),
        false => "확인 불가".to_string(),
    };
    let queued_channel_count = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.queue_depth() > 0)
        .count();
    let queued_total: usize = mailbox_snapshots
        .values()
        .map(|snapshot| snapshot.queue_depth())
        .sum();

    let session_count = shared.core.lock().await.sessions.len();
    let recovering_count = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.recovery_started_at.is_some())
        .count();
    format!(
        "## 서버 상태\n**{}** · 세션 {session_count}개\n작업 중인 채널 {active_request_count}\n대기 중인 글 {queued_total}개 · 채널 {queued_channel_count}개\n복구 중인 채널 {recovering_count}개",
        provider.display_name()
    )
}

pub struct StatusSummary {
    pub state: String,
    pub environment: String,
}

pub async fn build_status_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> (StatusSummary, String) {
    let channel_snapshot = mailbox_snapshot(shared, channel_id).await;
    let (session_path, session_id, pending_uploads, history_len, cleared, session_channel_name) = {
        let data = shared.core.lock().await;
        let session = data.sessions.get(&channel_id);
        (
            session.and_then(|s| s.current_path.clone()),
            session.and_then(|s| s.session_id.clone()),
            session.map(|s| s.pending_uploads.len()).unwrap_or(0),
            session.map(|s| s.history.len()).unwrap_or(0),
            session.map(|s| s.cleared).unwrap_or(false),
            session.and_then(|s| s.channel_name.clone()),
        )
    };
    let active_request = observed_channel_turn(shared, channel_id).await;
    let Diagnostics {
        name: tmux_session_name,
        key: session_key,
        cwd: stored_cwd,
        node,
        model,
        stored_active,
    } = diagnostic_keys(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        active_request,
        provider,
        channel_id,
        session_channel_name,
    )
    .await;
    let nodes = registry_nodes(shared.pg_pool.as_ref()).await;
    let computer = computer_name(&node, nodes.as_deref().ok());
    let peer = nodes.as_deref().ok().and_then(|nodes| {
        nodes
            .iter()
            .find(|n| n["instance_id"] == node && node != resolve_self_instance_id_without_config())
    });
    let active_request = match peer {
        None => active_request,
        Some(n) if n["status"] != "online" => None,
        Some(n) => {
            match n["capabilities"]["channel_presence"][channel_id.to_string()][0].as_str() {
                Some("working") => Some(true),
                Some("idle" | "done") => Some(false),
                _ => stored_active,
            }
        }
    };
    let active_owner = channel_snapshot.active_request_owner;
    let queued_count = channel_snapshot.queue_depth();

    let queue_namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let tmux_name = tmux_session_name.as_deref().filter(|_| peer.is_none());
    let session_key_text = session_key.as_deref().unwrap_or("없음");
    let raw_provider_session_id =
        fetch_raw_provider_session_id(session_key.as_deref(), provider).await;
    let raw_provider_session_id_text = raw_provider_session_id.as_deref().unwrap_or("없음");
    let (tmux_alive, live_cwd) =
        diagnostic_pane(shared, provider, channel_id, tmux_name, true).await;
    let tmux_alive = match tmux_alive {
        "unsupported-host" | "probe-failed" => "확인 불가",
        other => other,
    };
    let recovery = channel_snapshot
        .recovery_started_at
        .filter(|_| peer.is_none());
    let channel_recovering = recovery.is_some();
    let channel_state = channel_state(channel_recovering, active_request);
    let owner_text = active_owner
        .map(|id| format!("<@{}>", id.get()))
        .unwrap_or_else(|| "없음".to_string());
    let cwd = live_cwd
        .or(session_path.filter(|_| peer.is_none()))
        .or(stored_cwd);
    let folder = cwd
        .as_deref()
        .and_then(|s| s.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
        .filter(|s| !s.is_empty())
        .unwrap_or("없음");
    let (configured, effort) =
        crate::services::discord::model_catalog::launch::channel_launch_settings(
            shared, channel_id,
        )
        .await
        .model_and_effort(provider)
        .await;
    let model = model.or(configured).unwrap_or_else(|| "기본 모델".into());
    let label = crate::services::discord::model_catalog::known_models(provider)
        .into_iter()
        .find(|m| m.value.as_ref() == model.as_str())
        .map(|m| m.label.into_owned());
    let display = label.as_deref().unwrap_or(&model);
    let display = display
        .strip_prefix(provider.display_name())
        .and_then(|s| s.strip_prefix(' '))
        .unwrap_or(display);
    let effort = effort.map_or_else(String::new, |v| format!(" · {v}"));
    let state = match channel_state {
        "working" => "작업 중",
        "recovering" => "복구 중",
        "idle" => "쉬는 중",
        _ => "상태 확인 불가",
    };
    let elapsed = match (recovery, active_request) {
        (Some(start), _) => Some(start.elapsed().as_secs()),
        (_, Some(true)) if peer.is_none() => channel_snapshot
            .turn_started_at
            .map(|t| (chrono::Utc::now() - t).num_seconds().max(0) as u64),
        _ => None,
    };
    let duration = match elapsed {
        Some(t) if t >= 60 => format!(" · {}분 {}초", t / 60, t % 60),
        Some(t) => format!(" · {t}초"),
        None if active_request == Some(true) => " · 시간 확인 불가".into(),
        None => String::new(),
    };
    let waiting = if peer.is_some() {
        "확인 불가".into()
    } else if queued_count == 0 {
        "없음".into()
    } else {
        format!("{queued_count}개")
    };
    let environment = format!(
        "AI {} {}\n작업 폴더 {}",
        provider.display_name(),
        truncate_chars(&format!("{display}{effort}"), 50),
        truncate_chars(folder, 36)
    );
    let details = super::session_details::build_session_details(
        tmux_name,
        cwd.as_deref(),
        session_id.as_deref(),
        raw_provider_session_id.as_deref(),
    )
    .await;

    let full = format!(
        "\
**채널 상태 상세**\n- AI: {model}{effort}\n- 실행 컴퓨터: {computer}{duration}
- provider: `{}`
- 실행 노드: `{node}`
- namespace: `{}`
- state: `{}`
{}
- raw_provider_session_id: `{}`
- session_key: `{}`{}
- owner: {}
- queue: interventions `{}`, uploads `{}`
- history: items `{}`, cleared `{}`
",
        provider.as_str(),
        queue_namespace,
        channel_state,
        details,
        raw_provider_session_id_text,
        session_key_text,
        pane_line(provider, tmux_alive),
        owner_text,
        queued_count,
        pending_uploads,
        history_len,
        if cleared { "yes" } else { "no" }
    );
    let state = format!(
        "## 채널 상태\n**{state}{duration}**\n실행 컴퓨터 {}\n대기 중인 글 {waiting}",
        truncate_chars(&computer, 36)
    );
    (StatusSummary { state, environment }, full)
}

pub async fn build_queue_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    current: ChannelId,
    visible: Option<&std::collections::HashSet<String>>,
    guild: &str,
) -> (String, Option<String>) {
    let mut queues = mailbox_queue_snapshots(shared).await;
    let mut incomplete = false;
    if let Some(channels) = visible {
        for (id, snapshot) in read_catalog(provider, &shared.token_hash).snapshots {
            queues
                .entry(id)
                .or_insert_with(|| restored(snapshot.into_items()));
        }
        queues.retain(|id, _| channels.contains(&id.to_string()));
    } else {
        queues.retain(|id, _| *id == current);
        if queues.is_empty() {
            match read_channel_queue(provider, &shared.token_hash, current) {
                Ok(Some(snapshot)) => {
                    queues.insert(current, restored(snapshot.into_items()));
                }
                Err(_) => incomplete = true,
                _ => {}
            }
        }
    }
    queue_report(&queues, visible.is_some(), guild, incomplete)
}

pub(super) fn queue_report(
    queues: &std::collections::HashMap<ChannelId, Vec<Intervention>>,
    show_all: bool,
    guild: &str,
    incomplete: bool,
) -> (String, Option<String>) {
    let mut items: Vec<_> = queues
        .iter()
        .flat_map(|(id, q)| q.iter().map(move |item| (*id, item)))
        .collect();
    items.sort_by_key(|(_, item)| item.created_at);
    let title = if show_all {
        "모든 채널의 대기열"
    } else {
        "대기열"
    };
    if items.is_empty() {
        let note = if incomplete {
            "대기열을 읽지 못했어요."
        } else {
            "대기 중인 글 없음"
        };
        return (format!("## {title}\n{note}"), None);
    }
    let mut front = format!("## {title} · {}개", items.len());
    let mut full = front.clone();
    let mut more = false;
    for (i, (id, item)) in items.iter().enumerate() {
        let mut author = if item.author_id.get() <= 1 {
            "자동 요청".into()
        } else {
            format!("<@{}>", item.author_id)
        };
        if show_all {
            author = format!("<#{id}> · {author}");
        }
        let message = item.message_id;
        let link = if super::super::super::is_synthetic_headless_message_id_raw(message.get()) {
            format!(
                "\n{author} · {}분 전\n",
                item.created_at.elapsed().as_secs() / 60
            )
        } else {
            let time = message.created_at().timestamp();
            format!(
                "\n{author} · <t:{time}:R> · [원문](https://discord.com/channels/{guild}/{id}/{message})\n"
            )
        };
        let text = crate::services::discord::session_notice::public_input(&item.text);
        let preview = truncate_chars(&text.replace(['\n', '\r'], " "), 80);
        full.push_str(&link);
        full.push_str(text);
        more |= preview != text;
        if i < 5 {
            front.push_str(&link);
            front.push_str(&preview);
        }
    }
    if items.len() > 5 {
        front.push_str(&format!("\n외 {}개", items.len() - 5));
        more = true;
    }
    (front, more.then_some(full))
}

fn restored(items: Vec<crate::services::turn_orchestrator::PendingQueueItem>) -> Vec<Intervention> {
    let (wall, now) = (SystemTime::now(), Instant::now());
    items
        .into_iter()
        .map(|item| pending_queue_item_to_intervention(item, wall, now))
        .collect()
}
