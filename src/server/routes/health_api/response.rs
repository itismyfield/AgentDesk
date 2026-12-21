//! `/api/health` response assembly for the registry and standalone arms.
use super::dashboard_response::PublicHealthResponse;
use super::db_collection::{self, Initial};
use super::*;

/// Build combined DB + Discord provider health: a redacted summary for public
/// callers, full diagnostics for authenticated/local detail callers.
pub(super) async fn health_response(state: &AppState, detailed: bool) -> Response {
    let deadline = db_collection::deadline();
    let Some(registry) = state.health_registry.as_ref() else {
        let (initial, ()) = db_collection::read_initial_alongside(state, deadline, async {}).await;
        return assemble(state, detailed, initial, None, Default::default()).await;
    };
    let snapshot = async {
        // The mailbox reads end by the same deadline as the database reads.
        RegistrySnapshot::Live(Box::new(
            registry.health_snapshot_by(detailed, deadline).await,
        ))
    };
    registry_response(state, registry, detailed, deadline, snapshot).await
}

pub(super) enum RegistrySnapshot {
    Live(Box<health::DiscordHealthSnapshot>),
    #[cfg(test)]
    Injected(serde_json::Value),
}

impl RegistrySnapshot {
    fn wire(&self) -> serde_json::Value {
        match self {
            Self::Live(snapshot) => {
                serde_json::to_value(snapshot).unwrap_or_else(|_| serde_json::json!({}))
            }
            #[cfg(test)]
            Self::Injected(json) => json.clone(),
        }
    }

    fn provider_status(self, expected_standby: bool) -> (health::HealthStatus, bool) {
        match self {
            Self::Live(snapshot) => snapshot.provider_status(expected_standby),
            #[cfg(test)]
            Self::Injected(json) => (
                health::HealthStatus::Healthy,
                json["fully_recovered"].as_bool().unwrap_or(false),
            ),
        }
    }
}

/// The registry arm; `snapshot` runs alongside the initial reads, then the late reads use
/// whatever time it left before `deadline`.
pub(super) async fn registry_response(
    state: &AppState,
    registry: &health::HealthRegistry,
    detailed: bool,
    deadline: tokio::time::Instant,
    snapshot: impl std::future::Future<Output = RegistrySnapshot>,
) -> Response {
    let alongside = async {
        let snapshot = snapshot.await;
        let wire = snapshot.wire();
        let late = db_collection::read_late(state, detailed, &wire, deadline).await;
        (snapshot, wire, late)
    };
    let reads = db_collection::read_initial_alongside(state, deadline, alongside);
    let readiness = async {
        #[cfg(unix)]
        if detailed {
            let channels = crate::services::tui_o::cutover::with_boot_channels(|boot| {
                boot.into_iter()
                    .flat_map(|boot| boot.agy_channels().iter().copied())
                    .collect::<Vec<_>>()
            });
            return registry
                .agy_recorded_input_readiness_by(&channels, deadline)
                .await;
        }
        Default::default()
    };
    let ((initial, response), results) = tokio::join!(reads, readiness);
    assemble(
        state,
        detailed,
        initial,
        Some((registry, response)),
        results,
    )
    .await
}

type Snapshot<'a> = (
    &'a health::HealthRegistry,
    (
        RegistrySnapshot,
        serde_json::Value,
        db_collection::LateReads,
    ),
);

async fn assemble(
    state: &AppState,
    detailed: bool,
    initial: Initial,
    snapshot: Option<Snapshot<'_>>,
    agy_readiness: std::collections::HashMap<u64, Result<(), &'static str>>,
) -> Response {
    let server_up = matches!(initial.server_up, Ok(true));
    // A SELECT 1 still pending at the deadline is `db_slow`, not a failed database.
    let db_unavailable = !server_up && initial.server_up.is_ok();
    let late_timed_out = snapshot
        .as_ref()
        .is_some_and(|(_, (_, _, late))| late.timed_out());
    let db_slow = initial.timed_out() || late_timed_out;
    // ENOSPC silently breaks inflight state writes and tool buffers, so surface free
    // disk on the runtime partition for the dashboard and `agentdesk doctor` to warn on.
    let disk_probe_path =
        crate::config::runtime_root().unwrap_or_else(|| std::path::PathBuf::from("/"));
    let disk_snapshot = disk_monitor::probe(&disk_probe_path);
    let mut kv = initial.kv.ok().flatten();
    let config_audit_report = kv.as_mut().and_then(|kv| kv.config_audit.take());

    let mut json = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "deferred_hooks": 0,
        "queue_depth": 0,
        "watcher_count": 0,
        "recovery_duration": 0.0,
    });
    let mut status = health::HealthStatus::Healthy;
    let mut degraded_reasons = Vec::new();
    // Recovery axis only: live degradation is reported by `status` and `degraded_reasons`.
    let mut fully_recovered = server_up;
    let mut role = None;
    if let Some((registry, (snapshot, wire, late))) = snapshot {
        json = wire;
        let cluster_standby_without_gateway = late.standby_without_gateway && server_up;
        let configured_runner = health::role_expected::configured_runner();
        let expected_standby = configured_runner && cluster_standby_without_gateway;
        (status, fully_recovered) = snapshot.provider_status(expected_standby);
        if let Some(lookups) = &late.sessions {
            health_diagnostics::enrich_mailbox_sessions(&mut json, lookups).await;
        }
        if let Some(mailboxes) = json["mailboxes"].as_array_mut() {
            for mailbox in mailboxes
                .iter_mut()
                .filter_map(serde_json::Value::as_object_mut)
            {
                mailbox.remove("tmux_present");
                mailbox.remove("process_present");
            }
        }
        degraded_reasons = json["degraded_reasons"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        health::attach_turn_presence_unknown(
            &mut status,
            &mut degraded_reasons,
            &mut json,
            detailed,
        );
        if expected_standby {
            degraded_reasons.retain(|reason| reason.as_str() != Some("no_providers_registered"));
        }
        let all_registered_providers_standby = registry.all_providers_are_standby().await;
        let cluster_standby = cluster_standby_without_gateway || all_registered_providers_standby;
        if cluster_standby {
            json["cluster_standby"] = serde_json::json!(true);
        }
        role = Some((
            cluster_standby,
            configured_runner,
            expected_standby,
            cluster_standby_without_gateway,
        ));
    }

    if !server_up {
        status = status.worsen(health::HealthStatus::Unhealthy);
    }
    if db_unavailable {
        degraded_reasons.push(serde_json::json!("db_unavailable"));
    }
    if db_slow {
        status = status.worsen(health::HealthStatus::Degraded);
        degraded_reasons.push(serde_json::json!("db_slow"));
    }
    if role.is_some()
        && let Some(snapshot) = disk_snapshot
        && snapshot.is_low()
    {
        status = status.worsen(health::HealthStatus::Degraded);
        degraded_reasons.push(serde_json::json!(format!(
            "disk_low_free_bytes:{}",
            snapshot.free_bytes
        )));
    }
    apply_worker_recovery_reasons(&mut status, &mut degraded_reasons);

    let mut startup_reasons = None;
    if let Some((cluster_standby, configured_runner, expected_standby, standby_without_gateway)) =
        role
    {
        // Startup doctor findings are boot diagnostics, not runtime health; a separate
        // startup axis keeps them from blocking gates that read runtime health.
        let live_deferred_hooks = json["deferred_hooks"].as_u64().unwrap_or(0);
        let (doctor_failed, doctor_warned) =
            crate::cli::doctor::startup::latest_startup_doctor_effective_counts(
                provider_deferred_hooks_backlog_recovered(live_deferred_hooks, &degraded_reasons),
            );
        startup_reasons = Some(startup_doctor_count_reasons(doctor_failed, doctor_warned));

        // A standby without a gateway is relay-dead even while HTTP and the worker heartbeat are
        // live, so it never reads as healthy unless the node is configured as a runner.
        let mut node_role_expected_reasons = Vec::new();
        if expected_standby {
            node_role_expected_reasons.push(serde_json::json!("gateway_standby"));
        } else if standby_without_gateway {
            status = status.worsen(health::HealthStatus::Degraded);
            degraded_reasons.push(serde_json::json!("gateway_standby"));
        }
        health::role_expected::attach(
            &mut json,
            cluster_standby,
            configured_runner,
            node_role_expected_reasons,
        );
        // Credential-free dispatch-gate counters, detail body only: `public_health_json` does
        // not allowlist this key.
        json["rate_limit_dispatch_gate"] = dispatch_gate_json(kv.as_ref());
    } else {
        // `ok` tracks full health: a degraded warm pool keeps the server HTTP-ready but is not "ok".
        json["ok"] = serde_json::json!(status == health::HealthStatus::Healthy);
    }

    json["fully_recovered"] = serde_json::json!(fully_recovered);
    json["status"] =
        serde_json::to_value(status).unwrap_or_else(|_| serde_json::json!("unhealthy"));
    json["degraded_reasons"] = serde_json::Value::Array(degraded_reasons);
    json["db"] = serde_json::json!(server_up);
    json["server_up"] = serde_json::json!(server_up);
    if let Some(snapshot) = disk_snapshot {
        json["disk_free_bytes"] = serde_json::json!(snapshot.free_bytes);
        json["disk_total_bytes"] = serde_json::json!(snapshot.total_bytes);
        json["disk_used_pct"] = serde_json::json!(snapshot.used_pct());
        json["disk_low"] = serde_json::json!(snapshot.is_low());
    }
    if let Some(report) = config_audit_report {
        json["config_audit"] = report;
    }
    let agy = |channel: u64| {
        agy_readiness
            .get(&channel)
            .copied()
            .unwrap_or(Err("ACP channel owner is unconfirmed"))
    };
    finalize_health_body(
        state,
        detailed,
        json,
        status.is_http_ready(),
        startup_reasons,
        role.map(|_| &agy as &dyn Fn(u64) -> Result<(), &'static str>),
    )
}

fn dispatch_gate_json(kv: Option<&health_diagnostics::HealthKvMeta>) -> serde_json::Value {
    let (enabled_override, danger_override) = kv
        .map(|kv| kv.dispatch_gate_overrides())
        .unwrap_or((None, None));
    let mut gate = serde_json::to_value(
        crate::services::provider_usage::admission::diagnostics_with_overrides(
            enabled_override,
            danger_override,
        ),
    )
    .unwrap_or_else(|_| serde_json::json!({}));
    // A cut or failed kv read leaves the overrides unknown, so no fallback is shown as effective.
    if let (None, Some(gate)) = (kv, gate.as_object_mut()) {
        for field in [
            "enabled",
            "enabled_source",
            "danger_pct",
            "danger_pct_source",
        ] {
            gate.remove(field);
        }
    }
    gate
}

fn finalize_health_body(
    state: &AppState,
    detailed: bool,
    mut json: serde_json::Value,
    http_ready: bool,
    startup_reasons: Option<Vec<serde_json::Value>>,
    agy_readiness: Option<&dyn Fn(u64) -> Result<(), &'static str>>,
) -> Response {
    json["dashboard"] = serde_json::json!(
        state.config.cluster.runtime_profile.modules().dashboard
            && crate::config::runtime_root()
                .map(|r| r.join("dashboard/dist"))
                .unwrap_or_else(|| std::path::PathBuf::from("dashboard/dist"))
                .join("index.html")
                .exists()
    );
    let worker_restart_flapping = crate::server::worker_recovery::recovery_flapping_info();
    if !worker_restart_flapping.is_empty() {
        json["worker_restart_flapping"] = serde_json::Value::Array(worker_restart_flapping);
    }
    json["delivery_record_rollout"] = outbound::delivery_record_rollout_health_json();
    json["resident_loops"] = crate::services::resident_loops::health_json();
    if detailed {
        json["pg_census"] = crate::logging::pg_census::health_json(state.pg_pool_ref());
    }
    json["release_source"] = crate::services::release_source::health_json(detailed);
    crate::services::running_binary::attach(&mut json, detailed);
    json["boot_incarnation"] = serde_json::json!(boot_incarnation());
    attach_runtime_profile(&mut json, &state.config);
    super::writer_readiness::attach(&mut json, detailed, agy_readiness);
    json["intake_routing"] =
        crate::services::cluster::intake_router_hook::intake_routing_status_json();
    json["intake_routing"]["input_fallback"] =
        crate::services::cluster::input_fallback_config::status_json();

    let instance_verified = attach_test_instance(
        &mut json,
        crate::config::test_instance::lifecycle::health_witness(),
    );
    let http_status = if http_ready && instance_verified {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let startup = latest_startup_health(startup_reasons, detailed);
    if detailed {
        json["decision_gate"] = crate::services::decision_gate::usage();
        json["route_calls"] = super::super::route_calls::snapshot();
        json["startup_status"] = startup.status.into();
        json["startup_degraded"] = startup.degraded.into();
        json["startup_degraded_reasons"] = serde_json::Value::Array(startup.degraded_reasons);
        json["latest_startup_doctor"] = startup.doctor;
        return (http_status, Json(json)).into_response();
    }
    let public = PublicHealthResponse {
        summary: public_projection::public_health_projection(&json),
        startup_status: startup.status.to_owned(),
        startup_degraded: startup.degraded,
        startup_degraded_reasons: startup.degraded_reasons,
        latest_startup_doctor: startup.doctor,
    };
    (http_status, Json(public)).into_response()
}

fn attach_test_instance(
    json: &mut serde_json::Value,
    witness: Result<Option<serde_json::Value>, String>,
) -> bool {
    if let Some(object) = json.as_object_mut() {
        object.remove("test_instance");
    }
    match witness {
        Ok(Some(witness)) => {
            json["test_instance"] = witness;
            true
        }
        Ok(None) => true,
        Err(_) => {
            json["status"] = serde_json::json!("unhealthy");
            json["ok"] = serde_json::json!(false);
            json["fully_recovered"] = serde_json::json!(false);
            if let Some(reasons) = json["degraded_reasons"].as_array_mut() {
                reasons.push(serde_json::json!("test_instance_unverified"));
            }
            false
        }
    }
}

/// Random once per process, so a changed value proves the server restarted.
/// Detail-only: `public_health_json` does not allowlist it.
fn boot_incarnation() -> &'static str {
    &crate::services::process_boot::initialize().id
}

#[cfg(test)]
#[path = "kv_gate_tests.rs"]
mod kv_gate_tests;

#[cfg(test)]
#[path = "boot_incarnation_tests.rs"]
mod boot_incarnation_tests;

#[cfg(test)]
#[path = "test_instance_response_tests.rs"]
mod test_instance_response_tests;
