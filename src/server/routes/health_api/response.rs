use serde_json::{Value, json};

use super::dashboard_response::PublicHealthResponse;
use super::db_collection::{self, Initial, LateReads, read_late};
use super::*;

pub(super) async fn health_response(state: &AppState, detailed: bool) -> Response {
    let deadline = db_collection::deadline();
    let Some(registry) = state.health_registry.as_ref() else {
        let (initial, ()) = db_collection::read_initial_alongside(state, deadline, async {}).await;
        return assemble(state, detailed, initial, None, Default::default()).await;
    };
    let snapshot = async {
        RegistrySnapshot::Live(Box::new(
            registry.health_snapshot_by(detailed, deadline).await,
        ))
    };
    registry_response(state, registry, detailed, deadline, snapshot).await
}

pub(super) enum RegistrySnapshot {
    Live(Box<status::DiscordHealthSnapshot>),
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

    fn provider_status(self, expected_standby: bool) -> (status::HealthStatus, bool) {
        match self {
            Self::Live(snapshot) => snapshot.provider_status(expected_standby),
            #[cfg(test)]
            Self::Injected(json) => (
                status::HealthStatus::Healthy,
                json["fully_recovered"].as_bool().unwrap_or(false),
            ),
        }
    }
}

pub(super) async fn registry_response(
    state: &AppState,
    registry: &status::HealthRegistry,
    detailed: bool,
    deadline: tokio::time::Instant,
    snapshot: impl std::future::Future<Output = RegistrySnapshot>,
) -> Response {
    let alongside = async {
        let snapshot = snapshot.await;
        let wire = snapshot.wire();
        let pool = state.pg_pool_ref();
        let late = read_late(pool, &state.config, detailed, &wire, deadline).await;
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
    let snapshot = Some((registry, response));
    assemble(state, detailed, initial, snapshot, results).await
}

pub(in crate::server) async fn ops_sample(
    pool: &sqlx::PgPool,
    registry: &status::HealthRegistry,
    config: &crate::config::Config,
    recipient: u64,
    db_elapsed: std::time::Duration,
) -> anyhow::Result<adk_runtime::services::observability::ops_alerts::Sample> {
    let deadline = db_collection::deadline();
    let snapshot = registry.health_snapshot_by(true, deadline).await;
    let mut json = json!({"degraded_reasons": snapshot.degraded_reasons()});
    let late = read_late(Some(pool), config, false, &json, deadline).await;
    let initial = Initial::from_recipient_lookup(db_elapsed);
    assess_health(&mut json, false, &initial, Some(&late), |expected| {
        snapshot.provider_status(expected)
    });
    let reasons = serde_json::from_value(json["degraded_reasons"].take())?;
    Ok(snapshot.ops_sample(config, recipient, reasons))
}

fn assess_health(
    json: &mut Value,
    detailed: bool,
    initial: &Initial,
    late: Option<&LateReads>,
    provider_status: impl FnOnce(bool) -> (status::HealthStatus, bool),
) -> (bool, Option<bool>) {
    use crate::config::test_instance::lifecycle::health_witness;
    use status::HealthStatus::{Degraded, Healthy, Unhealthy};
    let server_up = initial.server_up == Some(true);
    let standby = server_up && late.is_some_and(|read| read.standby_without_gateway);
    let runner = late.is_some() && status::role_expected::configured_runner();
    let expected = runner && standby;
    let (mut status, recovered) = provider_status(expected);
    let mut reasons = json["degraded_reasons"]
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    if late.is_some() {
        status::attach_turn_presence_unknown(&mut status, &mut reasons, json, detailed);
        if expected {
            reasons.retain(|reason| reason != "no_providers_registered");
        }
    }
    if !server_up {
        status = Unhealthy;
    }
    if initial.server_up == Some(false) {
        reasons.push(json!("db_unavailable"));
    }
    if initial.server_up.is_none() || initial.kv.is_err() || late.is_some_and(|read| read.timed_out)
    {
        status = status.worsen(Degraded);
        reasons.push(json!("db_slow"));
    }
    let path = crate::config::runtime_root().unwrap_or_else(|| "/".into());
    if let Some(disk) = disk_monitor::probe(&path) {
        if late.is_some() && disk.is_low() {
            status = status.worsen(Degraded);
            reasons.push(json!(format!("disk_low_free_bytes:{}", disk.free_bytes)));
        }
        json["disk_free_bytes"] = json!(disk.free_bytes);
        json["disk_total_bytes"] = json!(disk.total_bytes);
        json["disk_used_pct"] = json!(disk.used_pct());
        json["disk_low"] = json!(disk.is_low());
    }
    apply_worker_recovery_reasons(&mut status, &mut reasons);
    let backlog_recovered = late.map(|_| {
        provider_deferred_hooks_backlog_recovered(
            json["deferred_hooks"].as_u64().unwrap_or(0),
            &reasons,
        )
    });
    if late.is_some() {
        if standby {
            json["cluster_standby"] = json!(true);
            if !expected {
                status = status.worsen(Degraded);
                reasons.push(json!("gateway_standby"));
            }
        }
        let cluster_standby = json["cluster_standby"] == true;
        let role_reasons = expected
            .then(|| json!("gateway_standby"))
            .into_iter()
            .collect();
        status::role_expected::attach(json, cluster_standby, runner, role_reasons);
    } else {
        json["ok"] = json!(status == Healthy);
    }
    json["fully_recovered"] = json!(recovered);
    json["status"] = json!(status);
    json["degraded_reasons"] = Value::Array(reasons);
    json["db"] = json!(server_up);
    json["server_up"] = json!(server_up);
    let verified = attach_test_instance(json, health_witness());
    (verified && status.is_http_ready(), backlog_recovered)
}

type Snapshot<'a> = (
    &'a status::HealthRegistry,
    (RegistrySnapshot, Value, LateReads),
);

async fn assemble(
    state: &AppState,
    detailed: bool,
    initial: Initial,
    snapshot: Option<Snapshot<'_>>,
    agy_readiness: std::collections::HashMap<u64, Result<(), &'static str>>,
) -> Response {
    let registered = snapshot.is_some();
    let (mut json, assessment) = if let Some((registry, (snapshot, mut wire, late))) = snapshot {
        if let Some(lookups) = &late.sessions {
            health_diagnostics::enrich_mailbox_sessions(&mut wire, lookups).await;
        }
        if registry.all_providers_are_standby().await {
            wire["cluster_standby"] = json!(true);
        }
        let health = assess_health(&mut wire, detailed, &initial, Some(&late), |expected| {
            snapshot.provider_status(expected)
        });
        (wire, health)
    } else {
        let mut json = json!({
            "version": env!("CARGO_PKG_VERSION"),
            "deferred_hooks": 0,
            "queue_depth": 0,
            "recovery_duration": 0.0,
        });
        let health = assess_health(&mut json, detailed, &initial, None, |_| {
            (
                status::HealthStatus::Healthy,
                initial.server_up == Some(true),
            )
        });
        (json, health)
    };
    let (ready, backlog_recovered) = assessment;
    let mut kv = initial.kv.ok().flatten();
    if registered {
        json["rate_limit_dispatch_gate"] = dispatch_gate_json(kv.as_ref());
    }
    if let Some(report) = kv.as_mut().and_then(|kv| kv.config_audit.take()) {
        json["config_audit"] = report;
    }
    #[cfg(unix)]
    if detailed {
        super::runtime_profile::attach_session_cores(&mut json).await;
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
        ready,
        backlog_recovered,
        registered.then_some(&agy as &dyn Fn(u64) -> Result<(), &'static str>),
    )
}

fn dispatch_gate_json(kv: Option<&health_diagnostics::HealthKvMeta>) -> serde_json::Value {
    let (enabled_override, danger_override) = kv
        .map(|kv| kv.dispatch_gate_overrides())
        .unwrap_or((None, None));
    let mut gate = serde_json::to_value(
        crate::services::provider_usage::policy::diagnostics_with_overrides(
            enabled_override,
            danger_override,
            crate::services::provider_usage::snapshots::providers_tracked(),
        ),
    )
    .unwrap_or_else(|_| serde_json::json!({}));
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
    backlog_recovered: Option<bool>,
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
    json["delivery_record_rollout"] = outbound::delivery_record_rollout_health_json();
    json["resident_loops"] = crate::services::resident_loops::health_json();
    if detailed {
        json["pg_census"] = crate::logging::pg_census::health_json(
            state.pg_pool_ref(),
            crate::db::postgres::pressure_snapshot,
            boot_incarnation,
        );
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

    let http_status = if http_ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let startup = latest_startup_health(backlog_recovered, detailed);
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
