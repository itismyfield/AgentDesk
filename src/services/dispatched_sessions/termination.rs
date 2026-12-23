use super::*;
use crate::db::discord_audit::{Event, record_intent, stage};
use crate::db::dispatched_sessions::termination as termination_db;
use crate::services::cluster::node_registry::force_kill::{LegacyPermit, changed};
use crate::services::queue::CancelRegistry;
use crate::services::turn_lifecycle::{
    ForceKillRow, TurnLifecycleTarget, force_kill_turn_with_verdict, force_kill_verdict,
};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct ForceKillResponse {
    pub(super) ok: bool,
    pub(super) tmux_killed: bool,
    pub(super) inflight_cleared: bool,
    pub(super) lifecycle_path: &'static str,
    pub(super) queued_remaining: Option<usize>,
    pub(super) queue_preserved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    pub(super) termination: Option<ForceKillTermination>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub(super) struct ForceKillTermination {
    pub(super) result: &'static str,
    pub(super) detail: String,
}

type AuditOutcome = Option<&'static str>;

#[cfg(unix)]
async fn herdr_reply<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    prepared: &Prepared<'_>,
    reason: &str,
) -> Option<(Reply, AuditOutcome)> {
    use super::herdr_kill::{HERDR_TERMINATE, HerdrKill, herdr_force_kill};
    let request = HerdrKill {
        hosted: prepared.hosted.as_ref(),
        requested_key: prepared.requested_key,
        provider: prepared.provider.as_ref(),
        channel_id: prepared.runtime_channel_id.as_deref(),
        dispatch_id: prepared.active_dispatch_id.as_deref(),
        pool: prepared.pool,
    };
    let outcome = herdr_force_kill(state, request, reason).await?;
    let audited = match outcome.result {
        "disabled" | "refused" | "gate_refused" | "not_sent" | "confirmation_required" => None,
        result => Some(result),
    };
    let termination = ForceKillTermination {
        result: outcome.result,
        detail: outcome.detail,
    };
    let key = prepared.requested_key;
    let (status, body) = match outcome.error {
        Some((server_fault, error)) => (
            if server_fault {
                StatusCode::INTERNAL_SERVER_ERROR
            } else {
                StatusCode::CONFLICT
            },
            json!({"error": error, "session_key": key, "termination": termination}),
        ),
        None => (
            StatusCode::OK,
            json!(ForceKillResponse {
                ok: true,
                tmux_killed: false,
                inflight_cleared: outcome.inflight_cleared,
                lifecycle_path: HERDR_TERMINATE,
                queued_remaining: outcome.queued_remaining,
                queue_preserved: Some(true),
                termination: Some(termination),
            }),
        ),
    };
    Some(((status, Json(body)), audited))
}

/// What the session read and the forward fence settled for a force-kill run on this node.
pub(super) struct Prepared<'a> {
    /// The row's current primary key; the tmux name and every write follow it.
    pub(super) session_key: String,
    /// The key as asked, which may be an alias the row kept from an earlier name.
    pub(super) requested_key: &'a str,
    pub(super) tmux_name: String,
    pub(super) provider: Option<ProviderKind>,
    pub(super) pool: &'a sqlx::PgPool,
    pub(super) active_dispatch_id: Option<String>,
    pub(super) runtime_channel_id: Option<String>,
    pub(super) session_provider: Option<String>,
    execution: Option<(termination_db::KillExecution, Option<serde_json::Value>)>,
    #[cfg(unix)]
    pub(super) hosted: Option<termination_db::ForceKillHosted>,
}

pub async fn force_kill_cli<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    headers: &HeaderMap,
    key: &str,
    permit: LegacyPermit,
    caller: session_forwarding::AuditCaller,
) -> Reply {
    run(state, headers, key, permit.options(), Some(&permit), caller).await
}

pub(super) async fn run<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    headers: &HeaderMap,
    session_key: &str,
    options: &ForceKillOptions,
    permit: Option<&LegacyPermit>,
    caller: session_forwarding::AuditCaller,
) -> Reply {
    let reason = options
        .reason
        .as_deref()
        .unwrap_or("force-kill API invoked");
    let prepared = match prepare(state, headers, session_key, reason, permit, caller).await {
        Ok(prepared) => prepared,
        Err(reply) => return reply,
    };
    let target = prepared.session_key.clone();
    let mut detail = json!({"session_key":target});
    if let Some(channel) = &prepared.runtime_channel_id {
        detail["channel_id"] = json!(channel);
    }
    let pool = prepared.pool;
    let actor = caller.actor(&mut detail);
    detail["outcome"] = json!("attempted");
    let key = format!("force_kill:{}", uuid::Uuid::new_v4());
    let event = |detail| Event {
        key: &key,
        entity_type: "session",
        entity_id: &target,
        action: "force_kill",
        actor,
        detail,
    };
    let intent = match record_intent(pool, event(detail.clone())).await {
        Ok(intent) => intent,
        Err(error) => {
            tracing::error!(%error, "could not persist force-kill audit intent");
            return error_reply(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not persist force-kill audit intent; nothing was terminated",
            );
        }
    };
    let (reply, outcome) = execute_local(state, prepared, reason).await;
    if let Some(outcome) = outcome {
        detail["outcome"] = json!(outcome);
        if let Err(error) = stage(pool, event(detail)).await {
            tracing::error!(%error, "force-kill audit left to its recorded intent");
            return reply;
        }
    }
    if let Err(error) = intent.retire().await {
        tracing::warn!(%error, "could not retire force-kill audit intent");
    }
    reply
}

async fn execute_local<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    prepared: Prepared<'_>,
    reason: &str,
) -> (Reply, AuditOutcome) {
    #[cfg(unix)]
    if let Some(reply) = herdr_reply(state, &prepared, reason).await {
        return reply;
    }
    legacy_force_kill(state, prepared, reason).await
}

async fn prepare<'a, R>(
    state: &'a AppState<R>,
    headers: &HeaderMap,
    session_key: &'a str,
    reason: &str,
    permit: Option<&LegacyPermit>,
    caller: session_forwarding::AuditCaller,
) -> Result<Prepared<'a>, Reply> {
    if tmux_name_from_session_key(session_key).is_none() {
        return Err(malformed_session_key());
    }
    let requested_key = session_key;

    let Some(pool) = state.pg_pool_ref() else {
        let error = "postgres pool unavailable";
        return Err(error_reply(StatusCode::INTERNAL_SERVER_ERROR, error));
    };
    let loaded = termination_db::load_force_kill_session_hosted_pg(pool, requested_key).await;
    let (session, record) = found_session(loaded)?;
    let session_key = record.session_key.clone();
    // An alias names the row; only the row's current primary names the live tmux session.
    let tmux_name = tmux_name_from_session_key(&session_key).ok_or_else(malformed_session_key)?;
    let (active_dispatch_id, _, runtime_channel_id, session_provider, owner_instance_id) = session;

    let forward_context = ForwardCallerContext::from(state);
    let owner = owner_instance_id.as_deref();
    if let Some(permit) = permit {
        let local = forward_context.cluster_instance_id.as_deref();
        session_forwarding::enforce_receiver_fence(headers, owner, local)?;
        permit
            .route(&forward_context, &record.execution, pool, caller)
            .await?;
    } else if let ForwardResolution::Forward(target) =
        resolve_forwarded_session(&forward_context, headers, owner, pool).await?
    {
        let forwarded = session_forwarding::forward_force_kill(
            &forward_context,
            &target,
            &session_key,
            reason,
            caller,
        );
        return Err(forwarded.await);
    }

    let provider = crate::services::provider::session_source::session_provider(
        session_provider.as_deref(),
        Some(&session_key),
        &tmux_name,
    );
    Ok(Prepared {
        session_key,
        requested_key,
        tmux_name,
        provider,
        pool,
        active_dispatch_id,
        runtime_channel_id,
        session_provider,
        execution: permit.map(|_| (record.execution.clone(), record.hosted.clone())),
        #[cfg(unix)]
        hosted: (permit.is_none()
            && crate::services::session_host::operation_policy::terminate_enabled())
        .then_some(record),
    })
}

async fn legacy_force_kill<R: CancelRegistry>(
    state: &AppState<R>,
    prepared: Prepared<'_>,
    reason: &str,
) -> (Reply, AuditOutcome) {
    let Prepared {
        session_key,
        tmux_name,
        provider,
        pool,
        active_dispatch_id,
        runtime_channel_id,
        session_provider,
        execution,
        ..
    } = prepared;
    let session_key = session_key.as_str();
    let termination_reason_code = classify_session_termination_reason(reason);

    let row = ForceKillRow {
        pool,
        session_key,
        stored_provider: session_provider.as_deref(),
    };
    let mut verdict = force_kill_verdict(
        state.health_registry.as_deref(),
        &TurnLifecycleTarget {
            provider,
            channel_id: runtime_channel_id
                .as_deref()
                .and_then(|channel_id| channel_id.parse::<u64>().ok())
                .map(poise::serenity_prelude::ChannelId::new),
            tmux_name: tmux_name.clone(),
        },
        Some(row),
    )
    .await;
    let lock = if let Some((execution, hosted)) = &execution {
        if !verdict.bind_execution(execution) {
            return (changed(), None);
        }
        #[cfg(all(any(test, feature = "test-support"), unix))]
        super::herdr_probe_tests::run_before_selection_probe().await;
        let Some(lock) = execution.lock(pool, hosted.as_ref()).await else {
            return (changed(), None);
        };
        Some(lock)
    } else {
        None
    };
    let lifecycle = force_kill_turn_with_verdict(
        state.health_registry.as_deref(),
        verdict,
        reason,
        termination_reason_code,
    )
    .await;
    // A refused kill changed nothing, so the session and its dispatch stay as they are.
    if lifecycle.host_guard_kept() {
        let (error, unsupported) = ("session host is not legacy tmux", "session_host_not_tmux");
        let body = json!({"error": error, "unsupported": unsupported, "session_key": session_key});
        return ((StatusCode::CONFLICT, Json(body)), None);
    }

    // 1. Kill tmux session (or confirm the runtime path already stopped it).
    let tmux_killed = lifecycle.tmux_killed;

    // 2. Clear persistent inflight state by matching tmux_session_name/channel_id.
    let inflight_cleared = lifecycle.inflight_cleared;
    let applied = (tmux_killed || inflight_cleared).then_some("incomplete");

    if let (Some(lock), Some((execution, _))) = (lock, execution) {
        if lock.disconnect(&execution).await.is_err() {
            return (changed(), applied);
        }
    } else if let Err(error) = termination_db::disconnect_session_pg(pool, session_key).await {
        return (
            error_reply(StatusCode::INTERNAL_SERVER_ERROR, error),
            applied,
        );
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] ⚡ force-kill: session={}, tmux_killed={}, inflight_cleared={}, lifecycle={}",
        session_key,
        tmux_killed,
        inflight_cleared,
        lifecycle.lifecycle_path
    );

    if tmux_killed && !lifecycle.termination_recorded {
        crate::services::termination_audit::record_termination_with_handles(
            state.pg_pool_ref(),
            session_key,
            active_dispatch_id.as_deref(),
            "force_kill_api",
            termination_reason_code,
            Some(reason),
            None,
            None,
            Some(false),
        );
    }

    (
        (
            StatusCode::OK,
            Json(json!(ForceKillResponse {
                ok: true,
                tmux_killed,
                inflight_cleared,
                lifecycle_path: lifecycle.lifecycle_path,
                queued_remaining: lifecycle.queue_depth,
                queue_preserved: lifecycle.queue_preserved,
                termination: None,
            })),
        ),
        Some("completed"),
    )
}
