use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use crate::domain::ids::ChannelId;
use serde::Serialize;

use super::e2e_cells::E2eCells;
use super::provider_reasons::{
    PROVIDER_DEFERRED_HOOKS_BACKLOG, PROVIDER_DISCONNECTED, PROVIDER_GATEWAY_STANDBY,
    PROVIDER_RECONCILE_IN_PROGRESS, PROVIDER_RECONCILE_STALLED, PROVIDER_RECOVERING_CHANNELS,
    PROVIDER_RESTART_PENDING,
};
use super::{HealthStatus, ProviderEntry, ProviderRuntimeRole};
use crate::services::chat::mailbox_probe::RunningTurns;
use crate::services::tui_o::{channel_policy::BootChannels, cutover};
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, MailboxObservationFailure};

#[cfg_attr(any(test, feature = "dashboard-ts"), derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub(super) struct ProviderHealthSnapshot {
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(skip))]
    gateway_lease: crate::services::chat::shared_state::gateway_lease_diagnostics::Projection,
    name: String,
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(skip))]
    runtime_role: ProviderRuntimeRole,
    connected: bool,
    pub(super) active_turns: usize,
    runtime_state_complete: bool,
    queue_depth: usize,
    sessions: usize,
    restart_pending: bool,
    last_turn_at: Option<String>,
    remint_fence_cells: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(any(test, feature = "dashboard-ts"), ts(optional))]
    tui_output_gateway_channels: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(
        any(test, feature = "dashboard-ts"),
        ts(as = "Option<Vec<String>>", optional)
    )]
    role_expected_reasons: Vec<String>,
}

pub(super) struct ProviderProbe {
    pub(super) mailbox_snapshots: HashMap<ChannelId, ChannelMailboxSnapshot>,
    pub(super) snapshot: ProviderHealthSnapshot,
    pub(super) status: HealthStatus,
    pub(super) fully_recovered: bool,
    pub(super) deferred_hooks: usize,
    pub(super) queue_depth: usize,
    pub(super) recovery_duration: f64,
    pub(super) degraded_reasons: Vec<String>,
}

struct ProviderProbeSignals {
    connected: bool,
    restart_pending: bool,
    reconcile_done: bool,
    reconcile_age: Duration,
    deferred_hooks: usize,
    recovering_channels: usize,
    tui_output_requires_gateway: bool,
    role_expected_standby: bool,
}

struct ProviderHealthClassification {
    status: HealthStatus,
    fully_recovered: bool,
    degraded_reasons: Vec<String>,
    role_expected_reasons: Vec<String>,
}

pub(super) fn probe_provider(
    entry: &ProviderEntry,
    observations: &HashMap<ChannelId, Result<ChannelMailboxSnapshot, MailboxObservationFailure>>,
    stored: RunningTurns,
    e2e_cells: &mut E2eCells,
) -> ProviderProbe {
    let session_count = entry
        .shared
        .core
        .try_lock()
        .map(|data| data.sessions.len())
        .unwrap_or(0);
    let mailbox_snapshots: HashMap<ChannelId, ChannelMailboxSnapshot> = observations
        .iter()
        .filter_map(|(channel, observation)| Some((*channel, observation.as_ref().ok()?.clone())))
        .collect();
    let running = stored.with_mailboxes(&mailbox_snapshots);
    let runtime_state_complete = running.complete()
        && !observations
            .values()
            .any(|observation| matches!(observation, Err(MailboxObservationFailure::Unreachable)));
    let active_turns = running.channels.len();
    let (queue_depth, recovering_channels) = mailbox_snapshots
        .iter()
        .filter_map(|(channel, snapshot)| (!e2e_cells.contains(*channel)).then_some(snapshot))
        .fold((0, 0), |(depth, recovering), snapshot| {
            (
                depth + snapshot.queue_depth(),
                recovering + usize::from(snapshot.recovery_started_at.is_some()),
            )
        });

    let restart_pending = entry
        .shared
        .restart
        .restart_pending
        .load(std::sync::atomic::Ordering::Relaxed);
    let connected = entry
        .shared
        .bot_connected
        .load(std::sync::atomic::Ordering::Relaxed);
    let reconcile_done = entry
        .shared
        .restart
        .reconcile_done
        .load(std::sync::atomic::Ordering::Relaxed);
    let deferred_hooks = entry
        .shared
        .restart
        .deferred_hook_backlog
        .load(std::sync::atomic::Ordering::Relaxed);
    let reconcile_age = entry.shared.restart.recovery_started_at.elapsed();
    if reconcile_stalled(reconcile_done, reconcile_age) {
        warn_reconcile_stall_once(&entry.name, entry.role, reconcile_age);
    }
    let recovery_duration = recovery_duration_secs(&entry.shared);
    let last_turn_at = entry
        .shared
        .last_turn_at
        .lock()
        .ok()
        .and_then(|g| g.clone());
    let gateway_channels = cutover::with_boot_channels(|boot| {
        tui_output_gateway(&entry.name, entry.role, boot, e2e_cells)
    });

    let mut classification = classify_provider(
        &entry.name,
        entry.role,
        ProviderProbeSignals {
            connected,
            restart_pending,
            reconcile_done,
            reconcile_age,
            deferred_hooks,
            recovering_channels,
            tui_output_requires_gateway: gateway_channels != Some(0),
            role_expected_standby: super::role_expected::configured_runner(),
        },
    );

    if adk_runtime::config::snapshot()
        .unwrap_or_default()
        .cluster
        .gateway_handback_breaker
        .enabled
        && let Some(reason) = entry.shared.restart.gateway_handback_reason()
    {
        classification.degraded_reasons.push(reason);
        classification.status = classification.status.worsen(HealthStatus::Degraded);
    }
    ProviderProbe {
        mailbox_snapshots,
        snapshot: ProviderHealthSnapshot {
            gateway_lease: entry.shared.restart.gateway_lease_diagnostics.projection(),
            name: entry.name.clone(),
            runtime_role: entry.role,
            connected,
            active_turns,
            runtime_state_complete,
            queue_depth,
            sessions: session_count,
            restart_pending,
            last_turn_at,
            remint_fence_cells: entry.shared.mailboxes.remint_fence_cells(),
            tui_output_gateway_channels: gateway_channels.filter(|count| *count > 0),
            role_expected_reasons: classification.role_expected_reasons,
        },
        status: classification.status,
        fully_recovered: classification.fully_recovered && runtime_state_complete,
        deferred_hooks,
        queue_depth,
        recovery_duration,
        degraded_reasons: classification.degraded_reasons,
    }
}

fn classify_provider(
    provider_name: &str,
    role: ProviderRuntimeRole,
    signals: ProviderProbeSignals,
) -> ProviderHealthClassification {
    let mut status = HealthStatus::Healthy;
    let mut fully_recovered = true;
    let mut degraded_reasons = Vec::new();
    let mut gateway_absent = Vec::new();

    if role.requires_gateway_connection() && !signals.connected {
        status = status.worsen(HealthStatus::Unhealthy);
        degraded_reasons.push(format!("provider:{provider_name}:{PROVIDER_DISCONNECTED}"));
    } else if role == ProviderRuntimeRole::Standby {
        gateway_absent.push(format!(
            "provider:{provider_name}:{PROVIDER_GATEWAY_STANDBY}"
        ));
    }
    if signals.tui_output_requires_gateway {
        gateway_absent.push(format!(
            "provider:{provider_name}:{}",
            crate::services::tui_o::topology::TUI_OUTPUT_REQUIRES_GATEWAY
        ));
    }
    let role_expected = signals.role_expected_standby && role != ProviderRuntimeRole::Gateway;
    let mut role_expected_reasons = Vec::new();
    if role_expected {
        role_expected_reasons = gateway_absent;
    } else if !gateway_absent.is_empty() {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.extend(gateway_absent);
    }
    if signals.restart_pending {
        status = status.worsen(HealthStatus::Unhealthy);
        degraded_reasons.push(format!(
            "provider:{provider_name}:{PROVIDER_RESTART_PENDING}"
        ));
    }
    if !signals.reconcile_done {
        status = status.worsen(HealthStatus::Degraded);
        let reason = if reconcile_stalled(signals.reconcile_done, signals.reconcile_age) {
            PROVIDER_RECONCILE_STALLED
        } else {
            PROVIDER_RECONCILE_IN_PROGRESS
        };
        degraded_reasons.push(format!("provider:{provider_name}:{reason}"));
        fully_recovered = false;
    }
    if signals.deferred_hooks > 0 {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(format!(
            "provider:{provider_name}:{PROVIDER_DEFERRED_HOOKS_BACKLOG}:{}",
            signals.deferred_hooks
        ));
    }
    if signals.recovering_channels > 0 {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(format!(
            "provider:{provider_name}:{PROVIDER_RECOVERING_CHANNELS}:{}",
            signals.recovering_channels
        ));
        fully_recovered = false;
    }

    ProviderHealthClassification {
        status,
        fully_recovered,
        degraded_reasons,
        role_expected_reasons,
    }
}

fn tui_output_gateway(
    provider_name: &str,
    role: ProviderRuntimeRole,
    boot: Option<&BootChannels>,
    e2e_cells: &mut E2eCells,
) -> Option<usize> {
    use crate::services::tui_o::topology::{self, HostRole};
    let role = match role {
        ProviderRuntimeRole::Gateway => HostRole::Gateway,
        ProviderRuntimeRole::Standby => HostRole::Standby,
        ProviderRuntimeRole::Worker => HostRole::Runner,
    };
    let gateway_only = topology::gateway_only_channel_ids(provider_name, role, boot)?;
    Some(
        gateway_only
            .into_iter()
            .filter(|id| !e2e_cells.record_gateway_only(*id))
            .count(),
    )
}

fn reconcile_stalled(reconcile_done: bool, reconcile_age: Duration) -> bool {
    !reconcile_done && reconcile_age >= super::RECONCILE_STALL_AFTER
}

static RECONCILE_STALL_WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn warn_reconcile_stall_once(provider_name: &str, role: ProviderRuntimeRole, age: Duration) {
    let Ok(mut warned) = RECONCILE_STALL_WARNED.lock() else {
        return;
    };
    if !warned.insert(provider_name.to_string()) {
        return;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] ⚠ provider {provider_name} reconcile unfinished after {}s (role={role:?}, startup_doctor_saw_empty_registry={}) — reported as reconcile_stalled; deploys stay blocked",
        age.as_secs(),
        super::startup_doctor_saw_empty_registry()
    );
}

fn recovery_duration_secs(shared: &super::super::SharedData) -> f64 {
    let recorded_ms = shared
        .restart
        .recovery_duration_ms
        .load(std::sync::atomic::Ordering::Relaxed);
    let duration_ms = if recorded_ms > 0 {
        recorded_ms
    } else {
        let elapsed_ms = shared.restart.recovery_started_at.elapsed().as_millis();
        elapsed_ms.min(u64::MAX as u128) as u64
    };
    duration_ms as f64 / 1000.0
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use crate::domain::ids::{ChannelId, MessageId, UserId};

    use crate::services::chat::status::role_expected::set_configured_runner_for_tests;
    use crate::services::chat::status::{HealthRegistry, HealthStatus, build_health_snapshot};
    use crate::services::provider::CancelToken;

    static NEXT_STANDBY_TEST_CHANNEL: AtomicU64 = AtomicU64::new(9_007_199_254_740_993);

    async fn snapshot_apart_from_process_alarms(
        registry: &HealthRegistry,
    ) -> (HealthStatus, serde_json::Value, Vec<String>) {
        let before = crate::services::tui_o::alarm::health_reasons();
        let snapshot = build_health_snapshot(registry).await;
        let alarms: std::collections::BTreeSet<String> = before
            .into_iter()
            .chain(crate::services::tui_o::alarm::health_reasons())
            .collect();
        let status = snapshot.status();
        let json = serde_json::to_value(snapshot).unwrap();
        let own = json["degraded_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|reason| reason.as_str())
            .filter(|reason| !alarms.contains(*reason))
            .map(str::to_string)
            .collect();
        (status, json, own)
    }

    #[tokio::test]
    async fn standby_live_and_finalizing_evidence_remains_visible_for_fail_closed_restart() {
        let registry = crate::services::chat::outbound::registry::new_registry();
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        registry
            .register_standby("codex".to_string(), shared.clone())
            .await;

        let channel = ChannelId::new(NEXT_STANDBY_TEST_CHANNEL.fetch_add(1, Ordering::Relaxed));
        assert!(
            crate::services::chat::mailbox_try_start_turn(
                shared.as_ref(),
                channel,
                Arc::new(CancelToken::new()),
                UserId::new(1),
                MessageId::new(channel.get() - 1),
            )
            .await
        );
        shared.restart.global_active.store(1, Ordering::Relaxed);
        shared.restart.global_finalizing.store(1, Ordering::Relaxed);

        let json = serde_json::to_value(build_health_snapshot(&registry).await)
            .expect("serialize active standby health");

        assert_eq!(json["global_active"], 1);
        assert_eq!(json["global_finalizing"], 1);
        assert_eq!(json["providers"][0]["active_turns"], 1);
        assert_eq!(json["providers"][0]["runtime_state_complete"], true);
        assert_eq!(json["mailboxes"][0]["has_cancel_token"], true);

        let channel_text = serde_json::json!(channel.to_string());
        let message_text = serde_json::json!((channel.get() - 1).to_string());
        let mailbox = &json["mailboxes"][0];
        let relay = &mailbox["relay_health"];
        let watcher = registry.snapshot_watcher_state(channel.get()).await;
        let watcher = serde_json::to_value(watcher).unwrap();
        for actual in [&mailbox["channel_id"], &relay["channel_id"]] {
            assert_eq!(actual, &channel_text, "{json}");
        }
        for actual in [
            &mailbox["active_user_message_id"],
            &relay["mailbox_active_user_msg_id"],
            &relay["pending_discord_callback_msg_id"],
            &watcher["mailbox_active_user_msg_id"],
        ] {
            assert_eq!(actual, &message_text, "{json} {watcher}");
        }
        assert_eq!(mailbox["active_request_owner"], "1", "{json}");
    }

    #[tokio::test]
    async fn snapshot_follows_the_configured_runner_role() {
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = crate::services::chat::outbound::registry::new_registry();
        let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        registry.register_standby("codex".to_string(), shared).await;
        for runner in [true, false] {
            let _role = set_configured_runner_for_tests(runner);
            let (status, json, own) = snapshot_apart_from_process_alarms(&registry).await;
            let provider = &json["providers"][0];
            if runner {
                assert!(own.is_empty(), "{own:?}");
                assert_eq!(
                    provider["role_expected_reasons"],
                    serde_json::json!(["provider:codex:gateway_standby"])
                );
            } else {
                assert_eq!(own, ["provider:codex:gateway_standby"]);
                assert!(
                    provider.get("role_expected_reasons").is_none(),
                    "{provider}"
                );
            }
            let expected = if json["degraded_reasons"].as_array().unwrap().is_empty() {
                HealthStatus::Healthy
            } else {
                HealthStatus::Degraded
            };
            assert_eq!(status, expected, "runner={runner} {json}");
        }
    }
}
