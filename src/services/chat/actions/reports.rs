use super::node_choice::{computer_name, registry_nodes};
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use crate::domain::ids::ChannelId;
use crate::services::chat::shared_state::PostUrl;

use crate::db::dispatched_sessions::load_session_event_payload_pg;
use crate::db::session_status::{AWAITING_BG, DISCONNECTED, is_active_status};
use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::chat::adk_session::build_namespaced_session_key;
use crate::services::chat::admin_host_guard::diagnostic_pane;
use crate::services::chat::mailbox_ops::{mailbox_queue_snapshots, mailbox_snapshot};
use crate::services::chat::mailbox_probe::{observed_channel_turn, settled_turn_channels};
use crate::services::chat::prompt::text_trim::truncate_chars;
use crate::services::chat::session_locator::current_row;
use crate::services::chat::{Intervention, SharedData};
use crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
use crate::services::turn_orchestrator::{
    pending_queue_item_to_intervention, read_catalog, read_channel_queue,
};

async fn fetch_raw_provider_session_id(
    session_key: Option<&str>,
    provider: &ProviderKind,
) -> Option<String> {
    let session_key = session_key?;
    crate::services::chat::local_api::get_provider_session_id(session_key, Some(provider.as_str()))
        .await
        .ok()
        .and_then(|json| {
            json.get("raw_provider_session_id")
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
}

#[derive(Default)]
pub struct Diagnostics {
    key: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    remote: bool,
    stored_active: Option<bool>,
    pub node: String,
}

pub async fn diagnostic_keys(
    pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    active: Option<bool>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    cached_name: Option<String>,
) -> Diagnostics {
    let mut result = Diagnostics {
        node: "확인 불가".into(),
        key: cached_name.map(|name| {
            let name = provider.build_tmux_session_name(&name);
            build_namespaced_session_key(token_hash, provider, &name)
        }),
        ..Diagnostics::default()
    };
    let Some(pool) = pool else { return result };
    let stored = current_row(pool, token_hash, provider, channel_id.get())
        .await
        .inspect_err(|error| tracing::warn!(%channel_id, %error, "stored session unreadable"));
    let payload = match stored {
        Ok(Some((_, key))) => {
            let payload = load_session_event_payload_pg(pool, &key).await;
            result.key = Some(key);
            payload
        }
        Ok(None) => Ok(None),
        Err(_) => return result,
    };
    let Ok(row) = payload else { return result };
    result.cwd = row
        .as_ref()
        .and_then(|r| r["cwd"].as_str())
        .map(str::to_owned);
    if let Some(row) = row.filter(|r| r["status"] != DISCONNECTED) {
        result.model = row["model"].as_str().map(str::to_owned);
        result.stored_active = row["status"]
            .as_str()
            .map(|s| is_active_status(s) || s == AWAITING_BG);
        if let Some(id) = row["instance_id"].as_str() {
            result.remote = id != resolve_self_instance_id_without_config();
            result.node = id.to_owned();
        }
    } else if active != Some(true) {
        result.node = super::channel_settings::notices::NO_SESSION.into();
    }
    result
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
    let snapshots = mailbox_snapshots.values();
    let depths = snapshots.clone().map(|s| s.queue_depth());
    let queued_channel_count = depths.clone().filter(|n| *n > 0).count();
    let queued_total: usize = depths.sum();
    let session_count = shared.core.lock().await.sessions.len();
    let recovering_count = snapshots
        .filter(|s| s.recovery_started_at.is_some())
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

fn status_ai_lines(
    (enabled, choice): (bool, Option<crate::db::agents::ChannelAssignment>),
    provider: &ProviderKind,
    display: &str,
    model: &str,
    effort: &str,
) -> (String, String) {
    let Some(choice) = choice else {
        let pending = if enabled {
            " · 다음 새 대화부터 오토"
        } else {
            ""
        };
        let display = truncate_chars(display, 50);
        return (
            format!("AI {} {display}{effort}{pending}", provider.display_name()),
            format!("AI: {model}{effort}{pending}"),
        );
    };
    let selected = choice.reason.strip_prefix("selected:").map(|selected| {
        let (level, basis) = selected.split_once(':').unwrap_or((selected, ""));
        let basis = match basis {
            "most" => " · 남은 사용량이 가장 많음",
            "usual" => " · 남은 사용량이 비슷해 평소 AI",
            "only" => " · 지금 쓸 수 있는 AI가 하나",
            "hardest" => " · 가장 어려운 일에 먼저 쓰는 AI",
            "unknown" => " · 남은 사용량을 확인하지 못함",
            _ => "",
        };
        format!("난이도 {level}{basis}")
    });
    let reason = selected.as_deref().unwrap_or(match choice.reason.as_str() {
        "selected" => "난이도와 가용 모델 기준",
        "unavailable" => "판정 불가로 평소 모델 사용",
        "deadline" | "expired" => "시간 초과로 평소 모델 사용",
        "no_candidates" => "사용 가능한 후보가 없어 평소 모델 사용",
        "no_decision" => "판정 응답이 없어 평소 모델 사용",
        "no_assignment" => "배정 응답이 없어 평소 모델 사용",
        _ => "선택 이유 확인 불가",
    });
    let display = |value: &str| {
        if value.trim().is_empty() || value.eq_ignore_ascii_case("default") {
            "기본값".to_owned()
        } else {
            truncate_chars(&value.replace(['\n', '\r'], " "), 50)
        }
    };
    let line = format!(
        "오토 · {} · {} · 추론 강도 {} · {reason}",
        choice.provider.display_name(),
        display(&choice.model),
        display(&choice.effort)
    );
    (line.clone(), line)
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
        key: session_key,
        cwd: stored_cwd,
        node,
        model,
        remote,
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
    let nodes = registry_nodes(shared.pg_pool.as_ref()).await.ok();
    let computer = computer_name(&node, nodes.as_deref());
    let local = !remote;
    let missing = if local { "없음" } else { "확인 불가" };
    let peer = nodes.iter().flatten().find(|n| n["instance_id"] == node);
    let (active_request, started) = match peer {
        _ if local => (active_request, channel_snapshot.turn_started_at),
        None => (stored_active, None),
        Some(n) if n["status"] != "online" => (None, None),
        Some(n) => {
            let signal = &n["capabilities"]["channel_presence"][channel_id.to_string()];
            let at = signal[1]
                .as_i64()
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0));
            match signal[0].as_str() {
                Some("working") => (Some(true), at),
                Some("idle" | "done") => (Some(false), None),
                _ => (stored_active, None),
            }
        }
    };
    let queued_count = channel_snapshot.queue_depth();
    let terminal = provider.supports_tui_hosting();
    let tmux = session_key
        .as_deref()
        .filter(|_| local && terminal)
        .and_then(tmux_name_from_session_key);
    let tmux_name = tmux.as_deref();
    let session_key_text = session_key.as_deref().unwrap_or(missing);
    let raw = fetch_raw_provider_session_id(session_key.as_deref(), provider).await;
    let raw_id = raw.as_deref().unwrap_or(missing);
    let (pane, live_cwd) = diagnostic_pane(shared, provider, channel_id, tmux_name, true).await;
    let pane = match pane {
        "unsupported-host" | "probe-failed" => "확인 불가",
        _ if remote => missing,
        _ => pane,
    };
    let recovery = channel_snapshot.recovery_started_at.filter(|_| local);
    let (channel_state, state) = match (recovery, active_request) {
        (Some(_), _) => ("recovering", "복구 중"),
        (_, Some(true)) => ("working", "작업 진행 중"),
        (_, Some(false)) => ("idle", "쉬는 중"),
        _ => ("unknown", "확인 불가"),
    };
    let cwd = live_cwd.or(session_path.filter(|_| local)).or(stored_cwd);
    let folder = cwd
        .as_deref()
        .and_then(|s| s.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
        .filter(|s| !s.is_empty())
        .unwrap_or(missing);
    let (configured, effort) = if local {
        crate::services::chat::models::launch::channel_launch_settings(shared, channel_id)
            .await
            .model_and_effort(provider)
            .await
    } else {
        (None, None)
    };
    let model = model
        .or(configured)
        .unwrap_or_else(|| if local { "기본 모델" } else { missing }.into());
    let label = crate::services::chat::models::known_models(provider)
        .into_iter()
        .find(|m| m.value.as_ref() == model.as_str())
        .map(|m| m.label.into_owned());
    let display = label.as_deref().unwrap_or(&model);
    let prefix = format!("{} ", provider.display_name());
    let display = display.strip_prefix(&prefix).unwrap_or(display);
    let effort = effort.map_or_else(String::new, |v| format!(" · {v}"));
    let elapsed = match (recovery, active_request) {
        (Some(start), _) => Some(start.elapsed().as_secs()),
        (_, Some(true)) => started.map(|t| (chrono::Utc::now() - t).num_seconds().max(0) as u64),
        _ => None,
    };
    let duration = match elapsed {
        Some(t) if t >= 60 => format!(" · {}분 {}초", t / 60, t % 60),
        Some(t) => format!(" · {t}초"),
        None if active_request == Some(true) => " · 시간 확인 불가".into(),
        None => String::new(),
    };
    let waiting = if local && queued_count > 0 {
        format!("{queued_count}개")
    } else {
        missing.into()
    };
    let selection = match shared.pg_pool.as_ref() {
        Some(pool) => {
            let parent = crate::services::chat::session_runtime::known_thread_parent(channel_id)
                .unwrap_or(channel_id.get());
            crate::db::agents::auto_channel_status(pool, channel_id.get(), parent)
                .await
                .unwrap_or_default()
        }
        None => (false, None),
    };
    let (summary_ai, detail_ai) = status_ai_lines(selection, provider, display, &model, &effort);
    let environment = format!("{summary_ai}\n작업 폴더 {}", truncate_chars(folder, 36));
    let details = super::session_details::build_session_details(
        tmux_name,
        cwd.as_deref(),
        session_id.as_deref().filter(|_| local),
        raw.as_deref(),
        missing,
    )
    .await;
    let owner = channel_snapshot
        .active_request_owner
        .filter(|_| local)
        .map_or_else(|| missing.to_owned(), |id| format!("<@{}>", id.get()));
    let count = |n: usize| {
        if local {
            n.to_string()
        } else {
            missing.to_owned()
        }
    };
    let cleared = match (local, cleared) {
        (false, _) => missing,
        (_, true) => "yes",
        _ => "no",
    };
    let provider_id = provider.as_str();
    let pane = terminal
        .then(|| format!("\n- pane: `{pane}`"))
        .unwrap_or_default();
    let full = format!(
        "**채널 상태 상세**\n- {detail_ai}\n- 실행 컴퓨터: {computer}{duration}
- provider: `{provider_id}`
- 실행 노드: `{node}`
- namespace: `{provider_id}/{}`
- state: `{channel_state}`
{details}
- raw_provider_session_id: `{raw_id}`
- session_key: `{session_key_text}`{pane}
- owner: {owner}
- queue: interventions `{}`, uploads `{}`
- history: items `{}`, cleared `{cleared}`
",
        shared.token_hash,
        count(queued_count),
        count(pending_uploads),
        count(history_len)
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
    guild: Option<u64>,
    post_url: PostUrl,
) -> (String, Option<String>) {
    let mut queues = mailbox_queue_snapshots(shared).await;
    let mut incomplete = false;
    if let Some(channels) = visible {
        let catalog = read_catalog(provider, &shared.token_hash);
        incomplete = catalog.has_read_error(|id| channels.contains(&id.to_string()));
        for (id, snapshot) in catalog.snapshots {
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
    queue_report(&queues, visible.is_some(), guild, post_url, incomplete)
}

pub fn queue_report(
    queues: &std::collections::HashMap<ChannelId, Vec<Intervention>>,
    show_all: bool,
    guild: Option<u64>,
    post_url: PostUrl,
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
    if incomplete {
        front.push_str("\n일부 채널의 대기열을 읽지 못했어요.");
    }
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
        let link = if crate::services::chat::is_synthetic_headless_message_id_raw(message.get()) {
            let minutes = item.created_at.elapsed().as_secs() / 60;
            format!("\n{author} · {minutes}분 전\n")
        } else {
            let time = message.created_at().timestamp();
            let url = post_url(guild, *id, Some(message));
            format!("\n{author} · <t:{time}:R> · [원문]({url})\n")
        };
        let text = crate::services::chat::session_notice::public_input(&item.text);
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

#[cfg(test)]
mod auto_status_tests {
    use super::*;

    fn lines(
        enabled: bool,
        choice: Option<crate::db::agents::ChannelAssignment>,
    ) -> (String, String) {
        status_ai_lines(
            (enabled, choice),
            &ProviderKind::Claude,
            "Opus",
            "opus",
            " · high",
        )
    }

    #[test]
    fn pending_auto_keeps_current_model_and_effort_in_both_status_views() {
        let (summary, detail) = lines(false, None);
        assert_eq!(
            summary,
            format!("AI {} Opus · high", ProviderKind::Claude.display_name())
        );
        assert_eq!(detail, "AI: opus · high");
        assert_eq!(
            lines(true, None),
            (
                format!("{summary} · 다음 새 대화부터 오토"),
                format!("{detail} · 다음 새 대화부터 오토"),
            )
        );
    }

    #[test]
    fn selection_and_reason_share_one_line() {
        let mut choice = crate::db::agents::ChannelAssignment {
            provider: ProviderKind::Claude,
            model: "sonnet".into(),
            effort: "low".into(),
            reason: "selected:중:most".into(),
        };
        let (summary, detail) = lines(true, Some(choice.clone()));
        assert_eq!(summary, detail);
        assert_eq!(
            summary,
            format!(
                "오토 · {} · sonnet · 추론 강도 low · 난이도 중 · 남은 사용량이 가장 많음",
                choice.provider.display_name()
            )
        );
        choice.reason = "deadline".into();
        choice.effort = "default".into();
        let (fallback, _) = lines(true, Some(choice));
        assert_eq!(fallback.lines().count(), 1);
        assert!(fallback.contains("추론 강도 기본값 · 시간 초과로 평소 모델 사용"));
    }
}
