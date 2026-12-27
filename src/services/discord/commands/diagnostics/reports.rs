use std::fs;
use std::sync::Arc;
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use super::super::super::adk_session::build_namespaced_session_key;
use super::super::super::admin_host_guard::diagnostic_pane;
use super::super::super::formatting::truncate_str;
use super::super::super::runtime_store;
use super::super::super::session_locator::current_row;
use super::super::super::{
    Intervention, SharedData, mailbox_queue_snapshots, mailbox_snapshot, observed_channel_turn,
    settled_turn_channels,
};
use crate::db::dispatched_sessions::load_session_event_payload_pg;
use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::turn_orchestrator::queued_head::compat;
use crate::utils::format::safe_prefix;

fn shorten_session_identifier(value: &str) -> String {
    if value.len() > 24 {
        format!("{}...", safe_prefix(value, 24))
    } else {
        value.to_string()
    }
}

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

async fn diagnostic_keys(
    pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel_id: ChannelId,
    cached_name: Option<String>,
) -> (Option<String>, Option<String>, Option<String>, String) {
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
                if row["status"] != crate::db::session_status::DISCONNECTED {
                    node = row["instance_id"]
                        .as_str()
                        .unwrap_or("확인 불가")
                        .to_owned();
                }
            }
        }
    }
    let terminal = key.as_deref().filter(|_| provider.supports_tui_hosting());
    let name = terminal.and_then(tmux_name_from_session_key);
    (name, key, cwd, node)
}

fn pane_line(provider: &ProviderKind, pane: &str) -> String {
    if provider.supports_tui_hosting() {
        format!("\n- pane: `{pane}`")
    } else {
        String::new()
    }
}

pub(in crate::services::discord) async fn build_health_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> String {
    let mailbox_snapshots = shared.mailboxes.snapshot_all().await;
    let channel_snapshot = mailbox_snapshots
        .get(&channel_id)
        .cloned()
        .unwrap_or_default();
    let running = settled_turn_channels(shared)
        .await
        .with_mailboxes(&mailbox_snapshots);
    let active_request_count = match running.complete() {
        true => running.channels.len().to_string(),
        false => "unknown".to_string(),
    };
    let queued_channel_count = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.queue_depth() > 0)
        .count();
    let queued_total: usize = mailbox_snapshots
        .values()
        .map(|snapshot| snapshot.queue_depth())
        .sum();

    let (session_path, session_id, session_channel_name, pending_uploads, session_count) = {
        let data = shared.core.lock().await;
        let session = data.sessions.get(&channel_id);
        (
            session.and_then(|s| s.current_path.clone()),
            session.and_then(|s| s.session_id.clone()),
            session.and_then(|s| s.channel_name.clone()),
            session.map(|s| s.pending_uploads.len()).unwrap_or(0),
            data.sessions.len(),
        )
    };
    let (tmux_session_name, session_key, stored_cwd, _) = diagnostic_keys(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        provider,
        channel_id,
        session_channel_name,
    )
    .await;
    let active_request = running.holds(channel_id);
    let queued_count = channel_snapshot.queue_depth();

    let runtime_root = crate::config::runtime_root();
    let current_release = runtime_root
        .as_ref()
        .map(|r| r.join("releases").join("current"))
        .and_then(|p| fs::read_link(p).ok())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(unknown)".to_string());
    let previous_release = runtime_root
        .as_ref()
        .map(|r| r.join("releases").join("previous"))
        .and_then(|p| fs::read_link(p).ok())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(none)".to_string());
    let release_label = |value: &str| value.rsplit('/').next().unwrap_or(value).to_string();
    let home_prefix = dirs::home_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let compact_path = |value: String| {
        if value.starts_with(&home_prefix) {
            value.replacen(&home_prefix, "~", 1)
        } else {
            value
        }
    };
    let recovering_count = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.recovery_started_at.is_some())
        .count();
    let channel_recovering = channel_snapshot.recovery_started_at.is_some();
    let current_path_text = compact_path(
        session_path
            .or(stored_cwd)
            .unwrap_or_else(|| "(no session)".to_string()),
    );
    let session_id_text = session_id.unwrap_or_else(|| "(none)".to_string());
    let session_id_short = shorten_session_identifier(&session_id_text);
    let queue_namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let tmux_name = tmux_session_name.as_deref();
    let session_key_text = session_key.as_deref().unwrap_or("(none)");
    let raw_provider_session_id =
        fetch_raw_provider_session_id(session_key.as_deref(), provider).await;
    let raw_provider_session_id_text =
        raw_provider_session_id.unwrap_or_else(|| "(none)".to_string());
    let raw_provider_session_id_short = shorten_session_identifier(&raw_provider_session_id_text);
    let (tmux_alive, _) = diagnostic_pane(shared, provider, channel_id, tmux_name, false).await;
    let channel_state = channel_state(channel_recovering, active_request);
    format!(
        "\
**AgentDesk Health**
- provider: `{}`
- dcserver pid: `{}`
- release: current `{}`, previous `{}`
- runtime: sessions `{}`, active `{}`, queued `{}/{}`
- bridge: recovering `{}`

**This Channel**
- state: `{}`
- namespace: `{}`
- path: `{}`
- session_id: `{}`
- raw_provider_session_id: `{}`
- session_key: `{}`{}
- bridge: active `{}`
- queue: interventions `{}`, uploads `{}`
",
        provider.as_str(),
        std::process::id(),
        release_label(&current_release),
        release_label(&previous_release),
        session_count,
        active_request_count,
        queued_channel_count,
        queued_total,
        recovering_count,
        channel_state,
        queue_namespace,
        current_path_text,
        session_id_short,
        raw_provider_session_id_short,
        truncate_str(session_key_text, 96),
        pane_line(provider, tmux_alive),
        match active_request {
            Some(true) => "yes",
            Some(false) => "no",
            None => "unknown",
        },
        queued_count,
        pending_uploads
    )
}

pub(in crate::services::discord) async fn build_status_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> String {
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
    let (tmux_session_name, session_key, stored_cwd, node) = diagnostic_keys(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        provider,
        channel_id,
        session_channel_name,
    )
    .await;
    let active_request = observed_channel_turn(shared, channel_id).await;
    let active_owner = channel_snapshot.active_request_owner;
    let queued_count = channel_snapshot.queue_depth();

    let queue_namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let tmux_name = tmux_session_name.as_deref();
    let session_key_text = session_key.as_deref().unwrap_or("(none)");
    let raw_provider_session_id =
        fetch_raw_provider_session_id(session_key.as_deref(), provider).await;
    let raw_provider_session_id_text = raw_provider_session_id.as_deref().unwrap_or("없음");
    let (tmux_alive, live_cwd) =
        diagnostic_pane(shared, provider, channel_id, tmux_name, true).await;
    let tmux_alive = match tmux_alive {
        "unsupported-host" | "probe-failed" => "확인 불가",
        other => other,
    };
    let channel_recovering = channel_snapshot.recovery_started_at.is_some();
    let channel_state = channel_state(channel_recovering, active_request);
    let owner_text = active_owner
        .map(|id| format!("<@{}>", id.get()))
        .unwrap_or_else(|| "(none)".to_string());
    let details = super::session_details::build_session_details(
        tmux_name,
        live_cwd.or(session_path).or(stored_cwd).as_deref(),
        session_id.as_deref(),
        raw_provider_session_id.as_deref(),
    )
    .await;

    format!(
        "\
**Channel Status**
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
        truncate_str(session_key_text, 96),
        pane_line(provider, tmux_alive),
        owner_text,
        queued_count,
        pending_uploads,
        history_len,
        if cleared { "yes" } else { "no" }
    )
}

fn build_queue_report_sync(
    queues: &std::collections::HashMap<ChannelId, Vec<Intervention>>,
    provider: &ProviderKind,
    token_hash: &str,
    current_channel: ChannelId,
    show_all: bool,
) -> String {
    let now = Instant::now();
    let mut lines = Vec::new();

    let channels: Vec<(ChannelId, &Vec<Intervention>)> = if show_all {
        queues
            .iter()
            .map(|(channel_id, queue)| (*channel_id, queue))
            .collect()
    } else {
        queues
            .get(&current_channel)
            .map(|queue| vec![(current_channel, queue)])
            .unwrap_or_default()
    };

    let total_in_memory: usize = channels.iter().map(|(_, queue)| queue.len()).sum();

    lines.push(format!(
        "**📋 Pending Queue{}**",
        if show_all { " (all channels)" } else { "" }
    ));

    if channels.is_empty() || total_in_memory == 0 {
        lines.push("  In-memory: (empty)".to_string());
    } else {
        lines.push(format!("  In-memory: {} item(s)", total_in_memory));
        for (ch_id, queue) in &channels {
            if queue.is_empty() {
                continue;
            }
            lines.push(format!("  **#{}** — {} queued", ch_id, queue.len()));
            for (i, item) in queue.iter().enumerate().take(5) {
                let age = now.duration_since(item.created_at).as_secs();
                let preview = truncate_str(&item.text, 60);
                lines.push(format!(
                    "    {}. message_id `{}` — `<@{}>` {}s ago: {}",
                    i + 1,
                    item.message_id,
                    item.author_id,
                    age,
                    preview
                ));
            }
            if queue.len() > 5 {
                let hidden_ids = queue
                    .iter()
                    .skip(5)
                    .map(|item| format!("`{}`", item.message_id))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "    ... +{} more; message_ids: {}",
                    queue.len() - 5,
                    hidden_ids
                ));
            }
        }
    }

    if let Some(root) = runtime_store::discord_pending_queue_root() {
        let ns_dir = root.join(provider.as_str()).join(token_hash);
        lines.push(format!(
            "  Disk namespace: `{provider}/{token_hash}`",
            provider = provider.as_str()
        ));
        if ns_dir.is_dir() {
            let mut disk_count = 0usize;
            let target_file = if show_all {
                None
            } else {
                Some(ns_dir.join(format!("{}.json", current_channel)))
            };
            let paths: Vec<std::path::PathBuf> = if let Some(ref tf) = target_file {
                if tf.is_file() {
                    vec![tf.clone()]
                } else {
                    vec![]
                }
            } else if let Ok(entries) = std::fs::read_dir(&ns_dir) {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().map(|e| e == "json").unwrap_or(false))
                    .collect()
            } else {
                vec![]
            };
            for path in &paths {
                if let Ok(contents) = std::fs::read_to_string(path) {
                    if let Ok(snapshot) = compat::inspect(&contents) {
                        let items = snapshot.items;
                        if !items.is_empty() {
                            let ch_name = path
                                .file_stem()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default();
                            let age_str = std::fs::metadata(path)
                                .and_then(|m| m.modified())
                                .ok()
                                .and_then(|mt| std::time::SystemTime::now().duration_since(mt).ok())
                                .map(|d| format!(" (saved ~{}s ago)", d.as_secs()))
                                .unwrap_or_default();
                            let has_routing = items.iter().any(|i| i.channel_id.is_some());
                            let has_override =
                                items.iter().any(|i| i.override_channel_id.is_some());
                            let routing_tag = match (has_routing, has_override) {
                                (true, true) => " [routing+override]",
                                (true, false) => " [routing]",
                                _ => " [no routing snapshot]",
                            };
                            lines.push(format!(
                                "  **Disk** #{} — {} item(s){}{}",
                                ch_name,
                                items.len(),
                                age_str,
                                routing_tag
                            ));
                            for (i, item) in items.iter().enumerate().take(3) {
                                let preview = truncate_str(&item.text, 60);
                                lines.push(format!(
                                    "    {}. `<@{}>`: {}",
                                    i + 1,
                                    item.author_id,
                                    preview
                                ));
                            }
                            disk_count += items.len();
                        }
                    }
                }
            }
            if disk_count > 0 {
                lines.push(format!("  Disk total: {} item(s)", disk_count));
            } else {
                lines.push("  Disk: (empty)".to_string());
            }
        } else {
            lines.push("  Disk: (no directory)".to_string());
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod queue_report_tests {
    use super::*;
    use crate::services::discord::commands::control::parse_queued_message_id;
    use crate::services::discord::health::test_support::queued_at_generation;
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;
    use poise::serenity_prelude::{MessageId, UserId};

    fn queued_intervention(message_id: u64) -> Intervention {
        Intervention {
            author_id: UserId::new(2),
            source_message_queued_generations: vec![SourceMessageQueuedGeneration::new(
                MessageId::new(message_id),
                1,
            )],
            text: "queued prompt".to_string(),
            ..queued_at_generation(message_id, 1)
        }
    }

    #[test]
    fn queue_report_exposes_all_primary_ids_as_cancel_queued_inputs() {
        let channel_id = ChannelId::new(7);
        let expected_ids = (1_000..1_030).collect::<Vec<_>>();
        let mut queues = std::collections::HashMap::new();
        queues.insert(
            channel_id,
            expected_ids
                .iter()
                .copied()
                .map(queued_intervention)
                .collect::<Vec<_>>(),
        );

        let report = build_queue_report_sync(
            &queues,
            &ProviderKind::Claude,
            "queue-report-test-token",
            channel_id,
            false,
        );
        let rendered_ids = report
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
            .map(str::to_owned)
            .collect::<Vec<_>>();

        assert_eq!(rendered_ids.len(), expected_ids.len());
        assert_eq!(rendered_ids.last().map(String::as_str), Some("1029"));
        assert!(
            rendered_ids.iter().all(|id| parse_queued_message_id(id)
                .is_some_and(|parsed| parsed.get().to_string() == *id)),
            "every rendered primary ID must be accepted by /cancel-queued"
        );
        assert!(
            report.len() <= 2_000,
            "a maximum-size queue report must fit Discord's message limit"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn queue_report_shows_waiting_v2_items_in_memory_and_on_disk() {
        use crate::services::turn_orchestrator::QueuePersistenceContext;
        use serde_json::json;

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(7_273_091);
        let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
        let handle = shared.mailbox(channel);
        handle
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        fs::create_dir_all(
            runtime_store::discord_pending_queue_root()
                .unwrap()
                .join(provider.as_str())
                .join(&shared.token_hash),
        )
        .unwrap();

        let empty = build_queue_report(&shared, &provider, channel, false).await;
        assert!(empty.contains("In-memory: (empty)"), "{empty}");
        assert!(empty.contains("Disk: (empty)"), "{empty}");

        let item: crate::services::turn_orchestrator::PendingQueueItem =
            serde_json::from_value(json!({
                "author_id": 2, "message_id": 1234, "channel_id": channel.get(),
                "queued_generation": 1, "text": "waiting V2 prompt"
            }))
            .unwrap();
        assert!(
            handle
                .v2_request(move |owner| {
                    Ok(owner.as_mut().unwrap().enqueue_fixture(&item).unwrap())
                })
                .await
                .unwrap()
        );
        let snapshot = handle.snapshot().await;
        assert_eq!(snapshot.queue_depth(), 1);

        let health = build_health_report(&shared, &provider, channel).await;
        let status = build_status_report(&shared, &provider, channel).await;
        assert!(health.contains("queued `1/1`"), "{health}");
        assert!(health.contains("interventions `1`"), "{health}");
        assert!(status.contains("interventions `1`"), "{status}");
        let report = build_queue_report(&shared, &provider, channel, false).await;
        assert_eq!(
            (
                report.contains("In-memory: 1 item(s)") && report.contains("message_id `1234`"),
                report.contains("Disk total: 1 item(s)")
                    && report.contains("`<@2>`: waiting V2 prompt"),
            ),
            (true, true),
            "{report}"
        );
        handle
            .v2_request(|slot| {
                let snapshot = &mut slot.as_mut().unwrap().snapshot;
                for id in 1235..=1264 {
                    let mut item = snapshot.items[0].clone();
                    item.message_id = id;
                    snapshot.items.push(item);
                }
                Ok(())
            })
            .await
            .unwrap();
        let full = build_queue_report(&shared, &provider, channel, false).await;
        assert!(full.contains("In-memory: 31 item(s)"), "{full}");
        assert!(
            full.contains("message_id `1234`") && full.contains("`1264`"),
            "{full}"
        );
    }
}

pub(in crate::services::discord) async fn build_queue_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    current_channel: ChannelId,
    show_all: bool,
) -> String {
    let queues = mailbox_queue_snapshots(shared).await;
    build_queue_report_sync(
        &queues,
        provider,
        &shared.token_hash,
        current_channel,
        show_all,
    )
}
