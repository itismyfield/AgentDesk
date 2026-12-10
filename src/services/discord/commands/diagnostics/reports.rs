//! Diagnostic report builders extracted from `diagnostics.rs` (#3479).
//!
//! Verbatim move of the runtime/channel/inflight/queue report string builders
//! plus the snapshot-normalization and runtime-labeling helpers they consume.
//! Behavior-preserving: bodies are byte-identical to the originals; only the
//! module path depth (`super::super::` -> `super::super::super::`) and the
//! re-export visibility were adjusted for the new child-module location.

use std::fs;
use std::sync::Arc;
use std::time::Instant;

use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use super::super::super::formatting::truncate_str;
use super::super::super::inflight::{InflightTurnState, load_inflight_states};
use super::super::super::runtime_store;
use super::super::super::{Intervention, SharedData, mailbox_queue_snapshots, mailbox_snapshot};
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::tmux_diagnostics::{tmux_session_exists, tmux_session_has_live_pane};
use crate::services::turn_orchestrator::queued_head::compat::{self, SnapshotRead};
use crate::utils::format::safe_prefix;

#[cfg(not(unix))]
fn tmux_session_has_live_pane(_name: &str) -> bool {
    false
}
#[cfg(not(unix))]
fn tmux_session_exists(_name: &str) -> bool {
    false
}

/// The channel session's pane state. A session the host check keeps off a by-name tmux probe
/// reads its stored execution's presence instead; an unanswered read is never `missing`. The
/// flag says the by-name tmux probe found a live pane, so its cwd may be read by that name.
async fn tmux_state_label(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: Option<&str>,
) -> (&'static str, bool) {
    let Some(session_name) = tmux_session_name else {
        return ("unknown", false);
    };
    use super::super::super::admin_host_guard::{channel_refusal, stored_presence};
    use crate::services::session_host::model::HostPresence;
    let channel_id = channel_id.get();
    if channel_refusal(shared, provider, channel_id, session_name)
        .await
        .is_some()
    {
        let label = match stored_presence(shared, provider, channel_id, session_name).await {
            Some(HostPresence::Present) => "alive",
            Some(HostPresence::Missing) => "missing",
            Some(HostPresence::ProbeFailed) => "probe-failed",
            None => "unsupported-host",
        };
        (label, false)
    } else if tmux_session_has_live_pane(session_name) {
        ("alive", true)
    } else if tmux_session_exists(session_name) {
        ("dead-pane", false)
    } else {
        ("missing", false)
    }
}

fn shorten_session_identifier(value: &str) -> String {
    if value.len() > 24 {
        format!("{}...", safe_prefix(value, 24))
    } else {
        value.to_string()
    }
}

fn inflight_runtime_label(state: &InflightTurnState) -> &'static str {
    state.runtime_kind_for_recovery().label()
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

fn normalized_pending_queue(queue: Vec<Intervention>) -> Vec<Intervention> {
    normalized_pending_queue_at(queue, Instant::now())
}

fn normalized_pending_queue_at(mut queue: Vec<Intervention>, now: Instant) -> Vec<Intervention> {
    // #4260: this diagnostics path operates on a throwaway CLONE of the live
    // queue, so any overflow `queue_exit_events` the probe surfaces here are
    // NOT real losses — the live evict paths already dead-letter + notify their
    // own drops. Discard them (recording again would double-count).
    if crate::services::discord::has_soft_intervention_at(&mut queue, now).has_pending {
        queue
    } else {
        Vec::new()
    }
}

fn pending_queue_len(queue: &[Intervention]) -> usize {
    normalized_pending_queue(queue.to_vec()).len()
}

fn normalize_pending_queues(
    queues: std::collections::HashMap<ChannelId, Vec<Intervention>>,
) -> std::collections::HashMap<ChannelId, Vec<Intervention>> {
    normalize_pending_queues_at(queues, Instant::now())
}

fn normalize_pending_queues_at(
    queues: std::collections::HashMap<ChannelId, Vec<Intervention>>,
    now: Instant,
) -> std::collections::HashMap<ChannelId, Vec<Intervention>> {
    queues
        .into_iter()
        .filter_map(|(channel_id, queue)| {
            let queue = normalized_pending_queue_at(queue, now);
            if queue.is_empty() {
                None
            } else {
                Some((channel_id, queue))
            }
        })
        .collect()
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
    let active_request_count = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.cancel_token.is_some())
        .count();
    let queued_channel_count = mailbox_snapshots
        .values()
        .filter(|snapshot| pending_queue_len(&snapshot.intervention_queue) > 0)
        .count();
    let queued_total: usize = mailbox_snapshots
        .values()
        .map(|snapshot| pending_queue_len(&snapshot.intervention_queue))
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
    let active_request = channel_snapshot.cancel_token.is_some();
    let queued_count = pending_queue_len(&channel_snapshot.intervention_queue);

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
    let inflight_states = load_inflight_states(&provider);
    let inflight_count = inflight_states.len();
    let channel_inflight = inflight_states
        .iter()
        .find(|s| s.channel_id == channel_id.get());
    let recovering_count = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.recovery_started_at.is_some())
        .count();
    let watchers = shared.tmux_watchers.len();
    let channel_watcher = shared.tmux_watchers.contains_key(&channel_id);
    let channel_recovering = channel_snapshot.recovery_started_at.is_some();
    let current_path_text =
        compact_path(session_path.unwrap_or_else(|| "(no session)".to_string()));
    let session_id_text = session_id.unwrap_or_else(|| "(none)".to_string());
    let session_id_short = shorten_session_identifier(&session_id_text);
    let tmux_session_name =
        session_channel_name.map(|name| provider.build_tmux_session_name(&name));
    let queue_namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let session_key = tmux_session_name.as_ref().map(|session_name| {
        super::super::super::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            provider,
            session_name,
        )
    });
    let session_key_text = session_key.clone().unwrap_or_else(|| "(none)".to_string());
    let raw_provider_session_id =
        fetch_raw_provider_session_id(session_key.as_deref(), provider).await;
    let raw_provider_session_id_text =
        raw_provider_session_id.unwrap_or_else(|| "(none)".to_string());
    let raw_provider_session_id_short = shorten_session_identifier(&raw_provider_session_id_text);
    let (tmux_alive, _) =
        tmux_state_label(shared, provider, channel_id, tmux_session_name.as_deref()).await;
    let channel_state = if channel_recovering {
        "recovering"
    } else if active_request {
        "working"
    } else if channel_watcher {
        "watching"
    } else {
        "idle"
    };
    let inflight_text = channel_inflight
        .map(|state| {
            format!(
                "yes (offset {}, runtime {})",
                state.last_offset,
                inflight_runtime_label(state)
            )
        })
        .unwrap_or_else(|| "no".to_string());

    format!(
        "\
**AgentDesk Health**
- provider: `{}`
- dcserver pid: `{}`
- release: current `{}`, previous `{}`
- runtime: sessions `{}`, active `{}`, queued `{}/{}`
- bridge: watchers `{}`, recovering `{}`, inflight saved `{}`

**This Channel**
- state: `{}`
- namespace: `{}`
- path: `{}`
- session_id: `{}`
- raw_provider_session_id: `{}`
- session_key: `{}`
- tmux: `{}`
- bridge: active `{}`, watcher `{}`, inflight `{}`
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
        watchers,
        recovering_count,
        inflight_count,
        channel_state,
        queue_namespace,
        current_path_text,
        session_id_short,
        raw_provider_session_id_short,
        truncate_str(&session_key_text, 96),
        tmux_alive,
        if active_request { "yes" } else { "no" },
        if channel_watcher { "yes" } else { "no" },
        inflight_text,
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
    let active_request = channel_snapshot.cancel_token.is_some();
    let active_owner = channel_snapshot.active_request_owner;
    let queued_count = pending_queue_len(&channel_snapshot.intervention_queue);

    let tmux_session_name =
        session_channel_name.map(|name| provider.build_tmux_session_name(&name));
    let queue_namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let session_key = tmux_session_name.as_ref().map(|session_name| {
        super::super::super::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            provider,
            session_name,
        )
    });
    let session_key_text = session_key.clone().unwrap_or_else(|| "(none)".to_string());
    let raw_provider_session_id =
        fetch_raw_provider_session_id(session_key.as_deref(), provider).await;
    let raw_provider_session_id_text = raw_provider_session_id.as_deref().unwrap_or("없음");
    let (tmux_alive, tmux_pane_live) =
        tmux_state_label(shared, provider, channel_id, tmux_session_name.as_deref()).await;
    let channel_watcher = shared.tmux_watchers.contains_key(&channel_id);
    let channel_recovering = channel_snapshot.recovery_started_at.is_some();
    let channel_state = if channel_recovering {
        "recovering"
    } else if active_request {
        "working"
    } else if channel_watcher {
        "watching"
    } else {
        "idle"
    };
    let owner_text = active_owner
        .map(|id| format!("<@{}>", id.get()))
        .unwrap_or_else(|| "(none)".to_string());
    let inflight_states = load_inflight_states(provider);
    let channel_inflight = inflight_states
        .iter()
        .find(|state| state.channel_id == channel_id.get());
    let inflight_runtime_text = channel_inflight
        .map(inflight_runtime_label)
        .unwrap_or("none");
    let details = super::session_details::build_session_details(
        tmux_session_name.as_deref(),
        tmux_pane_live,
        session_path.as_deref(),
        session_id.as_deref(),
        raw_provider_session_id.as_deref(),
        channel_inflight,
    )
    .await;

    format!(
        "\
**Channel Status**
- provider: `{}`
- namespace: `{}`
- state: `{}`
{}
- raw_provider_session_id: `{}`
- session_key: `{}`
- tmux: `{}`
- runtime: `{}`
- owner: {}
- queue: interventions `{}`, uploads `{}`
- history: items `{}`, cleared `{}`
",
        provider.as_str(),
        queue_namespace,
        channel_state,
        details,
        raw_provider_session_id_text,
        truncate_str(&session_key_text, 96),
        tmux_alive,
        inflight_runtime_text,
        owner_text,
        queued_count,
        pending_uploads,
        history_len,
        if cleared { "yes" } else { "no" }
    )
}

pub(in crate::services::discord) async fn build_inflight_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> String {
    let mut inflight_states = load_inflight_states(provider);
    inflight_states.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));

    let recovering_count = shared
        .mailboxes
        .snapshot_all()
        .await
        .values()
        .filter(|snapshot| snapshot.recovery_started_at.is_some())
        .count();
    let channel_inflight = inflight_states
        .iter()
        .find(|state| state.channel_id == channel_id.get());

    let channel_status = channel_inflight.map(|_| "saved").unwrap_or("none");

    let current_section = if let Some(state) = channel_inflight {
        let session_id = state.session_id.as_deref().unwrap_or("(none)");
        let session_id_short = shorten_session_identifier(session_id);
        let tmux_name = state
            .tmux_session_name
            .clone()
            .unwrap_or_else(|| "(none)".to_string());
        format!(
            "\
**This Channel**
- started: `{}`
- updated: `{}`
- offset: `{}`
- runtime: `{}`
- session_id: `{}`
- tmux: `{}`
- placeholder_msg: `{}`
- user_text: `{}`
",
            state.started_at,
            state.updated_at,
            state.last_offset,
            inflight_runtime_label(state),
            session_id_short,
            tmux_name,
            state.current_msg_id,
            truncate_str(&state.user_text, 80)
        )
    } else {
        "\
**This Channel**
- status: `none`
"
        .to_string()
    };

    let saved_channels = if inflight_states.is_empty() {
        "- (none)".to_string()
    } else {
        inflight_states
            .iter()
            .take(6)
            .map(|state| {
                format!(
                    "- `{}` (`{}`) runtime `{}` offset `{}` updated `{}`",
                    state.channel_name.as_deref().unwrap_or("unknown"),
                    state.channel_id,
                    inflight_runtime_label(state),
                    state.last_offset,
                    state.updated_at
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    format!(
        "\
**Inflight**
- provider: `{}`
- saved turns: `{}`
- recovering channels: `{}`
- this channel: `{}`

{}
**Saved Channels**
{}
",
        provider.as_str(),
        inflight_states.len(),
        recovering_count,
        channel_status,
        current_section,
        saved_channels
    )
}

#[cfg(test)]
mod runtime_label_tests {
    use super::*;
    use crate::services::agent_protocol::RuntimeHandoffKind;

    #[test]
    fn inflight_runtime_label_reports_direct_tui_kind() {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            42,
            Some("adk-claude".to_string()),
            1,
            2,
            3,
            "prompt".to_string(),
            Some("session-1".to_string()),
            Some("AgentDesk-claude-adk-claude".to_string()),
            Some("/tmp/claude-transcript.jsonl".to_string()),
            None,
            0,
        );
        state.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);

        assert_eq!(inflight_runtime_label(&state), "Claude TUI");
    }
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

    // In-memory queues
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

    let total_in_memory: usize = if show_all {
        queues.values().map(|queue| queue.len()).sum()
    } else {
        channels.iter().map(|(_, queue)| queue.len()).sum()
    };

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

    // Disk-persisted queues — read from token_hash namespace (P1-3)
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
                        let items = match snapshot {
                            SnapshotRead::Legacy(items, _) => items,
                            SnapshotRead::ReadOnlyV2(snapshot) => snapshot.items,
                        };
                        if !items.is_empty() {
                            let ch_name = path
                                .file_stem()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default();
                            // Use file mtime as approximate queue age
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
    use crate::services::turn_orchestrator::{InterventionMode, SourceMessageQueuedGeneration};
    use poise::serenity_prelude::{MessageId, UserId};

    fn queued_intervention(message_id: u64) -> Intervention {
        Intervention {
            author_id: UserId::new(2),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: 1,
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: vec![SourceMessageQueuedGeneration::new(
                MessageId::new(message_id),
                1,
            )],
            source_text_segments: Vec::new(),
            text: "queued prompt".to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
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
        assert!(snapshot.intervention_queue.is_empty());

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
    }
}

pub(in crate::services::discord) async fn build_queue_report(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    current_channel: ChannelId,
    show_all: bool,
) -> String {
    let queues = normalize_pending_queues(mailbox_queue_snapshots(shared).await);
    build_queue_report_sync(
        &queues,
        provider,
        &shared.token_hash,
        current_channel,
        show_all,
    )
}
