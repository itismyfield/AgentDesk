use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use poise::serenity_prelude::ChannelId;
use serde::Serialize;

use super::e2e_cells::E2eCells;
use super::provider_reasons::{
    PROVIDER_DEFERRED_HOOKS_BACKLOG, PROVIDER_DISCONNECTED, PROVIDER_GATEWAY_STANDBY,
    PROVIDER_PENDING_QUEUE_DEPTH, PROVIDER_RECONCILE_IN_PROGRESS, PROVIDER_RECONCILE_STALLED,
    PROVIDER_RECOVERING_CHANNELS, PROVIDER_RESTART_PENDING,
};
use super::{HealthStatus, ProviderEntry, ProviderRuntimeRole};
use crate::services::tui_o::{channel_policy::BootChannels, cutover};
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, MailboxObservationFailure};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub(super) struct ProviderHealthSnapshot {
    #[cfg_attr(test, ts(skip))]
    gateway_lease: crate::services::discord::shared_state::gateway_lease_diagnostics::Projection,
    name: String,
    #[cfg_attr(test, ts(skip))]
    runtime_role: ProviderRuntimeRole,
    connected: bool,
    pub(super) active_turns: usize,
    runtime_state_complete: bool,
    queue_depth: usize,
    sessions: usize,
    restart_pending: bool,
    last_turn_at: Option<String>,
    /// #5951 — per-channel re-mint fence cells; never pruned, so this only
    /// grows with the distinct channels the runtime has served.
    remint_fence_cells: usize,
    /// Boot writer channels this node leaves to the gateway; present only when there are some, since
    /// readiness reads it as proof the restriction is all.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    tui_output_gateway_channels: Option<usize>,
    /// Standby reasons this node's configured role makes normal; they do not move `status`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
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
    /// How long this runtime has been up, measured from the same anchor
    /// `recovery_duration_secs` uses. Only consulted while `reconcile_done` is
    /// false, to bound how long the block stays anonymous (#5449).
    reconcile_age: Duration,
    deferred_hooks: usize,
    queue_depth: usize,
    recovering_channels: usize,
    /// This node leaves some of the provider's writer channels to the gateway, cannot tell, or
    /// refuses the provider's intake outright.
    tui_output_requires_gateway: bool,
    /// The node is configured as a runner, so a non-gateway role is its job, not a failover.
    role_expected_standby: bool,
}

struct ProviderHealthClassification {
    status: HealthStatus,
    fully_recovered: bool,
    degraded_reasons: Vec<String>,
    role_expected_reasons: Vec<String>,
}

/// Counts and classifies a provider from its mailbox reads: only answered reads are counted,
/// and an unanswered one leaves the runtime state incomplete instead of idle.
pub(super) fn probe_provider(
    entry: &ProviderEntry,
    observations: &HashMap<ChannelId, Result<ChannelMailboxSnapshot, MailboxObservationFailure>>,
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
    let runtime_state_complete = !observations
        .values()
        .any(|observation| matches!(observation, Err(MailboxObservationFailure::Unreachable)));
    let active_turns = mailbox_snapshots
        .values()
        .filter(|snapshot| snapshot.cancel_token.is_some())
        .count();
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
            queue_depth,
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
        // A channel that did not answer may be recovering, so recovery is not claimed.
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
    // A configured runner leaves the gateway to the hub by design; elsewhere its absence degrades.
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
        // The promotion renames a finite obligation; the `status` and
        // `fully_recovered` effects are identical to `reconcile_in_progress`, so
        // no reader of those two axes changes polarity. The reason STRING is what
        // discriminates the two: the deploy readiness gate tolerates
        // `reconcile_in_progress` and denies `reconcile_stalled`
        // (`_defaults.sh::_health_json_has_reconcile_stalled`, #5071 S0 r2 F3).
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
    if signals.queue_depth > 0 {
        status = status.worsen(HealthStatus::Degraded);
        degraded_reasons.push(format!(
            "provider:{provider_name}:{PROVIDER_PENDING_QUEUE_DEPTH}:{}",
            signals.queue_depth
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

/// Writer channels this entry's role leaves to the gateway; `None` when the boot list is unknown.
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

/// Whether an unfinished reconcile has outlived its boot-relative deadline and
/// must be reported as stalled rather than in-progress (#5449). One predicate so
/// the reason string and the WARN cannot disagree about the promotion.
fn reconcile_stalled(reconcile_done: bool, reconcile_age: Duration) -> bool {
    !reconcile_done && reconcile_age >= super::RECONCILE_STALL_AFTER
}

/// Providers already WARNed about a stalled reconcile in this process. The
/// promotion is re-derived on every health poll, so the diagnostic is latched per
/// provider name instead of repeating once per poll.
static RECONCILE_STALL_WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Name a stalled reconcile once per provider per process. The registry is not
/// reachable from a per-provider probe, so this reports the entry's own name and
/// role plus the one process-wide fact that explains the common cause — whether
/// this boot's startup doctor found an empty provider registry.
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

    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    use std::time::Duration;

    use super::super::provider_reasons::{PROVIDER_BARE_REASONS, PROVIDER_COUNTED_REASONS};
    use super::{ProviderProbeSignals, classify_provider};
    use crate::services::discord::health::role_expected::set_configured_runner_for_tests;
    use crate::services::discord::health::{
        HealthRegistry, HealthStatus, ProviderRuntimeRole, RECONCILE_STALL_AFTER,
        build_health_snapshot,
    };
    use crate::services::provider::CancelToken;

    static NEXT_STANDBY_TEST_CHANNEL: AtomicU64 = AtomicU64::new(9_700_000_000);

    #[test]
    fn gateway_channels_follow_supplied_boot() {
        use super::{BootChannels, E2eCells, cutover, tui_output_gateway};
        use crate::services::tui_o::cutover::test_override;
        use ProviderRuntimeRole::{Gateway, Standby, Worker};
        use serde_json::json;

        if !test_override::in_empty_list_process(concat!(
            module_path!(),
            "::gateway_channels_follow_supplied_boot"
        )) {
            return;
        }
        const REGULAR: u64 = 9_106_001;
        const CELL: u64 = 9_106_002;
        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "agents": [
                {"id": "regular", "name": "Regular", "channels": {
                    "claude": {"id": REGULAR.to_string(), "runtime": "tui"}
                }},
                {"id": "cell", "name": "Cell", "channels": {
                    "claude": {"id": CELL.to_string(), "runtime": "tui", "e2e_cell": true}
                }}
            ],
            "tui_o": {"writer": {"channels": [REGULAR, CELL]}}
        }))
        .unwrap();
        let selected = BootChannels::validate(&config).unwrap();
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _live = crate::config_live_reload::test_live_guard(lock);
        crate::config_live_reload::install(config);
        let current = || {
            cutover::with_boot_channels(|boot| {
                tui_output_gateway("claude", Worker, boot, &mut E2eCells::new())
            })
        };
        assert_eq!(current(), Some(0));
        let _outer = test_override::force_channels(&[]);
        let empty = BootChannels::default();
        let mixed = Some(&selected);
        for (provider, role, boot, count, recorded) in [
            ("claude", Worker, None, None, json!([])),
            ("claude", Standby, None, None, json!([])),
            ("claude", Worker, Some(&empty), Some(0), json!([])),
            ("claude", Worker, mixed, Some(1), json!([CELL])),
            ("claude", Standby, mixed, Some(1), json!([CELL])),
            ("claude", Gateway, mixed, Some(0), json!([])),
            ("claude", Gateway, None, Some(0), json!([])),
            ("codex", Worker, mixed, Some(0), json!([])),
            ("other", Worker, None, Some(0), json!([])),
        ] {
            let mut cells = E2eCells::new();
            let actual = tui_output_gateway(provider, role, boot, &mut cells);
            assert_eq!(actual, count, "{provider} {role:?}");
            assert_eq!(
                serde_json::to_value(cells).unwrap()["gateway_only_channels"],
                recorded,
                "{provider} {role:?}"
            );
        }
        let _mixed = test_override::force_boot(selected);
        assert_eq!(current(), Some(1));
    }

    #[tokio::test]
    async fn provider_pressure_counts_only_operational_mailboxes() {
        use super::{
            ChannelMailboxSnapshot, E2eCells, HashMap, ProviderEntry, cutover::test_override,
            probe_provider,
        };
        if !test_override::isolated_binding_case(concat!(
            module_path!(),
            "::provider_pressure_counts_only_operational_mailboxes"
        )) {
            return;
        }
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _boot = test_override::force_channels(&[]);
        let cell = ChannelId::new(9_106_003);
        crate::config_live_reload::install(
            serde_json::from_value(serde_json::json!({
                "server": {}, "agents": [{"id":"cell", "name":"Cell", "channels":{
                    "claude":{"id":cell.get().to_string(), "e2e_cell":true}
                }}]
            }))
            .unwrap(),
        );
        let entry = ProviderEntry {
            name: "claude".into(),
            role: ProviderRuntimeRole::Worker,
            shared: crate::services::discord::make_shared_data_for_tests(),
        };
        let recovering = |depth| {
            Ok(ChannelMailboxSnapshot {
                v2_queue: Some((depth, true)),
                recovery_started_at: Some(std::time::Instant::now()),
                ..Default::default()
            })
        };
        let mut observations = HashMap::from([(cell, recovering(7))]);
        let isolated = probe_provider(&entry, &observations, &mut E2eCells::new());
        assert_eq!(isolated.mailbox_snapshots[&cell].queue_depth(), 7);
        assert_eq!(isolated.queue_depth, 0);
        assert!(isolated.fully_recovered && isolated.degraded_reasons.is_empty());
        observations.insert(ChannelId::new(9_106_004), recovering(2));
        let mixed = probe_provider(&entry, &observations, &mut E2eCells::new());
        assert_eq!(mixed.queue_depth, 2);
        assert!(!mixed.fully_recovered);
        assert_eq!(mixed.status, HealthStatus::Degraded);
        for reason in [
            "provider:claude:pending_queue_depth:2",
            "provider:claude:recovering_channels:1",
        ] {
            assert!(mixed.degraded_reasons.iter().any(|r| r == reason));
        }
    }

    #[tokio::test]
    async fn registered_idle_standby_is_degraded_but_http_ready() {
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry.register_standby("codex".to_string(), shared).await;

        let snapshot = build_health_snapshot(&registry).await;

        assert_eq!(snapshot.status(), HealthStatus::Degraded);
        assert!(snapshot.status().is_http_ready());
        assert!(registry.all_providers_are_standby().await);
        let json = serde_json::to_value(snapshot).expect("serialize standby health");
        assert_eq!(json["providers"][0]["connected"], false);
        assert_eq!(json["providers"][0]["runtime_state_complete"], true);
        // TUI-O writer alarms are process-global and raised by concurrent tests.
        let reasons: Vec<&str> = json["degraded_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|reason| reason.as_str())
            .filter(|reason| !reason.starts_with("tui_o:"))
            .collect();
        assert_eq!(reasons, ["provider:codex:gateway_standby"]);
    }

    /// #5951 — the fence cell of a purged channel stays, and health says so.
    #[tokio::test]
    async fn provider_health_counts_fence_cells_that_outlive_their_actor() {
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry.register("codex".to_string(), shared.clone()).await;
        let channel = ChannelId::new(NEXT_STANDBY_TEST_CHANNEL.fetch_add(1, Ordering::Relaxed));
        let _ = shared.mailbox(channel);
        assert_eq!(
            shared.mailboxes.remove_idle_entry(channel).await,
            crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome::Removed
        );

        let json = serde_json::to_value(build_health_snapshot(&registry).await).unwrap();
        assert_eq!(json["providers"][0]["remint_fence_cells"], 1);
    }

    /// The snapshot with its reasons other than the process-global TUI-O writer alarms read just
    /// before and after it; a `tui_o:` prefix alone does not make a reason such an alarm.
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
    async fn queued_input_keeps_provider_health_healthy() {
        if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
            module_path!(),
            "::queued_input_keeps_provider_health_healthy"
        )) {
            return;
        }
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared.bot_connected.store(true, Ordering::Relaxed);
        shared.restart.reconcile_done.store(true, Ordering::Relaxed);
        registry.register("codex".to_string(), shared.clone()).await;
        let channel = ChannelId::new(NEXT_STANDBY_TEST_CHANNEL.fetch_add(1, Ordering::Relaxed));
        let queued = crate::services::discord::mailbox_enqueue_intervention(
            &shared,
            &crate::services::provider::ProviderKind::Codex,
            channel,
            crate::services::discord::health::test_support::queued(channel.get() + 1),
        )
        .await;
        assert!(queued.enqueued);

        let json = serde_json::to_value(build_health_snapshot(&registry).await).unwrap();

        assert_eq!(json["providers"][0]["queue_depth"], 1);
        assert_eq!(json["degraded_reasons"], serde_json::json!([]));
        assert_eq!(json["status"], "healthy");
    }

    #[tokio::test]
    async fn standby_live_and_finalizing_evidence_remains_visible_for_fail_closed_restart() {
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry
            .register_standby("codex".to_string(), shared.clone())
            .await;

        let channel = ChannelId::new(NEXT_STANDBY_TEST_CHANNEL.fetch_add(1, Ordering::Relaxed));
        assert!(
            crate::services::discord::mailbox_try_start_turn(
                shared.as_ref(),
                channel,
                Arc::new(CancelToken::new()),
                UserId::new(1),
                MessageId::new(2),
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
    }

    /// The snapshot reads the configured role: a runner's idle standby is healthy and lists the
    /// reason it set aside, while the same standby elsewhere stays degraded.
    #[tokio::test]
    async fn snapshot_follows_the_configured_runner_role() {
        let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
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
            // Concurrent tests raise process-global writer alarms; only they may degrade it beyond `own`.
            let expected = if json["degraded_reasons"].as_array().unwrap().is_empty() {
                HealthStatus::Healthy
            } else {
                HealthStatus::Degraded
            };
            assert_eq!(status, expected, "runner={runner} {json}");
        }
    }

    fn reconcile_pending_signals(reconcile_age: Duration) -> ProviderProbeSignals {
        ProviderProbeSignals {
            connected: true,
            restart_pending: false,
            reconcile_done: false,
            reconcile_age,
            deferred_hooks: 0,
            queue_depth: 0,
            recovering_channels: 0,
            tui_output_requires_gateway: false,
            role_expected_standby: false,
        }
    }

    // T-S0-3: an unfinished reconcile is a finite obligation — once it outlives
    // the threshold it must stop being reported as merely in progress.
    #[test]
    fn unfinished_reconcile_is_promoted_to_stalled_after_the_threshold() {
        let stalled = classify_provider(
            "codex",
            ProviderRuntimeRole::Gateway,
            reconcile_pending_signals(RECONCILE_STALL_AFTER),
        );

        assert_eq!(
            stalled.degraded_reasons,
            ["provider:codex:reconcile_stalled"]
        );
    }

    fn reason_keyword(reason: &str) -> &str {
        let rest = reason
            .strip_prefix("provider:codex:")
            .expect("classify_provider prefixes provider:codex:");
        rest.split(':').next().expect("reason keyword")
    }

    #[test]
    fn classify_provider_emits_only_listed_reason_keywords() {
        let loaded = classify_provider(
            "codex",
            ProviderRuntimeRole::Gateway,
            ProviderProbeSignals {
                connected: false,
                restart_pending: true,
                reconcile_done: false,
                reconcile_age: RECONCILE_STALL_AFTER,
                deferred_hooks: 1,
                queue_depth: 1,
                recovering_channels: 1,
                tui_output_requires_gateway: true,
                role_expected_standby: false,
            },
        );
        let standby = classify_provider(
            "codex",
            ProviderRuntimeRole::Standby,
            ProviderProbeSignals {
                connected: true,
                restart_pending: false,
                reconcile_done: true,
                reconcile_age: Duration::ZERO,
                deferred_hooks: 0,
                queue_depth: 0,
                recovering_channels: 0,
                tui_output_requires_gateway: false,
                role_expected_standby: false,
            },
        );
        let in_progress = classify_provider(
            "codex",
            ProviderRuntimeRole::Gateway,
            reconcile_pending_signals(Duration::ZERO),
        );
        let emitted: Vec<&str> = loaded
            .degraded_reasons
            .iter()
            .chain(standby.degraded_reasons.iter())
            .chain(in_progress.degraded_reasons.iter())
            .map(String::as_str)
            .collect();
        for keyword in PROVIDER_BARE_REASONS
            .iter()
            .chain(PROVIDER_COUNTED_REASONS.iter())
        {
            assert!(
                emitted
                    .iter()
                    .any(|reason| reason_keyword(reason) == *keyword),
                "classify_provider did not emit {keyword}"
            );
        }
        for reason in emitted {
            let keyword = reason_keyword(reason);
            assert!(
                PROVIDER_BARE_REASONS.contains(&keyword)
                    || PROVIDER_COUNTED_REASONS.contains(&keyword),
                "{reason}"
            );
        }
    }
}
