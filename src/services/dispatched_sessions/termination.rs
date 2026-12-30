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
async fn hosted_reply<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    prepared: &Prepared<'_>,
    reason: &str,
) -> Option<(Reply, AuditOutcome)> {
    use super::hosted_kill::{HOSTED_TERMINATE, hosted_force_kill_effects};
    use crate::db::dispatched_sessions::hosted_execution::http_force::placed_execution;
    use crate::services::turn_orchestrator::Expected;
    use futures::FutureExt;

    if !prepared.hosted_enabled {
        return None;
    }
    let hosted = &prepared.record;
    let record = placed_execution(hosted.hosted.as_ref(), &hosted.identity)?;
    let provider = ProviderKind::from_str(&record.owner.provider)?;
    let key = prepared.requested_key;
    if hosted.session_key != key
        || prepared
            .runtime_channel_id
            .as_deref()
            .is_some_and(|c| c != record.owner.channel_id)
        || prepared
            .provider
            .as_ref()
            .is_some_and(|named| named != &provider)
    {
        return None;
    }
    let registry = state.health_registry.as_ref()?;
    #[cfg(any(test, feature = "test-support"))]
    super::hosted_probe_tests::run_before_selection_probe().await;
    let expected = Expected {
        owner: record.owner,
        dispatch: hosted.execution.dispatch.clone(),
        captured_dispatch: true,
    };
    let bound = (hosted.session_key.clone(), record.execution_nonce, expected);
    let ((result, detail), effects) = registry
        .terminate_for_http(prepared.pool.clone(), bound, reason, {
            let registry = registry.clone();
            let pool = prepared.pool.clone();
            let key = key.to_owned();
            let reason = reason.to_owned();
            move |exclusion| {
                hosted_force_kill_effects(exclusion, registry, pool, key, reason).boxed()
            }
        })
        .await;
    let audited = match result {
        "disabled" | "refused" | "gate_refused" | "not_sent" | "confirmation_required" => None,
        _ => Some(result),
    };
    let termination = ForceKillTermination { result, detail };
    let error = |status, message: String| {
        let body = json!({"error": message, "session_key": key, "termination": termination});
        Some(((status, Json(body)), audited))
    };
    let Some(effects) = effects else {
        let status = if result == "indeterminate" {
            StatusCode::INTERNAL_SERVER_ERROR
        } else {
            StatusCode::CONFLICT
        };
        return error(
            status,
            format!("hosted terminate {result}: {}", termination.detail),
        );
    };
    if let Some(step) = effects.failed {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("hosted terminate retired the execution; {step}"),
        );
    }
    let body = json!(ForceKillResponse {
        ok: true,
        tmux_killed: false,
        inflight_cleared: effects.inflight_cleared,
        lifecycle_path: HOSTED_TERMINATE,
        queued_remaining: effects.queued_remaining,
        queue_preserved: Some(true),
        termination: Some(termination),
    });
    Some(((StatusCode::OK, Json(body)), audited))
}

pub(super) struct Prepared<'a> {
    pub(super) session_key: String,
    pub(super) requested_key: &'a str,
    pub(super) provider: Option<ProviderKind>,
    pub(super) pool: &'a sqlx::PgPool,
    pub(super) runtime_channel_id: Option<String>,
    execution: Option<termination_db::KillExecution>,
    record: termination_db::ForceKillHosted,
    project_close: bool,
    #[cfg(unix)]
    hosted_enabled: bool,
}

async fn close_ended_project_session(
    pool: &sqlx::PgPool,
    record: &termination_db::ForceKillHosted,
) -> Option<(Reply, AuditOutcome)> {
    match record.disconnect_ended_project_session(pool).await {
        Ok(false) => None,
        Err(_) => Some((
            error_reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not close project session",
            ),
            None,
        )),
        Ok(true) => {
            let body = json!(ForceKillResponse {
                ok: true,
                tmux_killed: false,
                inflight_cleared: false,
                lifecycle_path: "already-absent",
                queued_remaining: None,
                queue_preserved: Some(true),
                termination: None,
            });
            Some(((StatusCode::OK, Json(body)), Some("completed")))
        }
    }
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
    let prepared = prepare(state, headers, session_key, reason, permit, &caller, true);
    let prepared = match prepared.await {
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
        actor: &actor,
        detail,
    };
    let intent = match record_intent(crate::config::runtime_root, pool, event(detail.clone())).await
    {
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
        if let Err(error) = stage(crate::config::runtime_root, pool, event(detail)).await {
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
    if prepared.project_close
        && prepared.record.hosted.is_some()
        && let Some(reply) = close_ended_project_session(prepared.pool, &prepared.record).await
    {
        return reply;
    }
    #[cfg(unix)]
    if let Some(reply) = hosted_reply(state, &prepared, reason).await {
        return reply;
    }
    force_kill_process(state, prepared, reason).await
}

async fn prepare<'a, R>(
    state: &'a AppState<R>,
    headers: &HeaderMap,
    session_key: &'a str,
    reason: &str,
    permit: Option<&LegacyPermit>,
    caller: &session_forwarding::AuditCaller,
    permit_forward: bool,
) -> Result<Prepared<'a>, Reply> {
    let requested_key = session_key;

    let Some(pool) = state.pg_pool_ref() else {
        let error = "postgres pool unavailable";
        return Err(error_reply(StatusCode::INTERNAL_SERVER_ERROR, error));
    };
    let loaded = termination_db::load_force_kill_session_hosted_pg(pool, requested_key).await;
    let (session, record) = found_session(loaded)?;
    let session_key = record.session_key.clone();
    let (_, runtime_channel_id, session_provider, _) = session;

    let forward_context = ForwardCallerContext::from(state);
    let executor = record.execution.execution_node.as_deref();
    if let Some(permit) = permit {
        let local = forward_context.cluster_instance_id.as_deref();
        session_forwarding::enforce_receiver_fence(headers, executor, local)?;
        permit
            .route(&forward_context, &record.execution, pool, caller)
            .await?;
    } else if let ForwardResolution::Forward(target) =
        resolve_forwarded_session(&forward_context, headers, executor, pool).await?
    {
        if !permit_forward {
            return Err(changed());
        }
        let forwarded = session_forwarding::forward_force_kill(
            &forward_context,
            &target,
            &session_key,
            reason,
            caller,
        );
        return Err(forwarded.await);
    }

    let provider = session_provider.as_deref().and_then(ProviderKind::from_str);
    let local = match (executor, forward_context.cluster_instance_id.as_deref()) {
        (Some(node), Some(instance)) => !node.trim().is_empty() && node == instance,
        (None, _) => !state.config.cluster.enabled,
        _ => false,
    };
    let project_close = local
        && permit.is_none()
        && permit_forward
        && requested_key == session_key
        && reason == crate::services::project_engine::planner::PROJECT_STOP;
    let execution =
        (record.hosted.is_none() && local && (record.execution.active() || project_close))
            .then(|| record.execution.clone());
    Ok(Prepared {
        session_key,
        requested_key,
        provider,
        pool,
        runtime_channel_id,
        execution,
        record,
        project_close,
        #[cfg(unix)]
        hosted_enabled: permit.is_none()
            && crate::services::session_host::operation_policy::terminate_enabled(),
    })
}

pub async fn stop_agent_process<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    key: &str,
    expected_nonce: &str,
    reason: &str,
) -> Reply {
    let headers = HeaderMap::new();
    let caller = session_forwarding::AuditCaller::default();
    let prepared = match prepare(state, &headers, key, reason, None, &caller, false).await {
        Ok(prepared) => prepared,
        Err(reply) => return reply,
    };
    if !prepared
        .execution
        .as_ref()
        .is_some_and(|execution| execution.nonce.as_deref() == Some(expected_nonce))
    {
        return changed();
    }
    force_kill_process(state, prepared, reason).await.0
}

async fn force_kill_process<R: CancelRegistry>(
    state: &AppState<R>,
    prepared: Prepared<'_>,
    reason: &str,
) -> (Reply, AuditOutcome) {
    let Prepared {
        session_key,
        provider,
        pool,
        runtime_channel_id,
        execution,
        record,
        project_close,
        ..
    } = prepared;
    let refused = |outcome: AuditOutcome| {
        let body =
            json!({"error": "no verified local process execution", "session_key": session_key});
        ((StatusCode::CONFLICT, Json(body)), outcome)
    };
    let (Some(provider), Some(channel), Some(execution)) = (
        provider,
        runtime_channel_id
            .as_deref()
            .and_then(|id| id.parse::<u64>().ok()),
        execution,
    ) else {
        return refused(None);
    };
    let target = TurnLifecycleTarget {
        provider: Some(provider.clone()),
        channel_id: Some(crate::domain::ids::ChannelId::new(channel)),
        tmux_name: String::new(),
    };
    let row = ForceKillRow {
        pool,
        session_key: &session_key,
        stored_provider: Some(provider.as_str()),
        project_token_hash: record.identity[2]
            .as_deref()
            .filter(|hash| project_close && !hash.is_empty()),
    };
    let mut verdict =
        force_kill_verdict(state.health_registry.as_deref(), &target, Some(row)).await;
    if project_close
        && verdict.idle()
        && let Some(reply) = close_ended_project_session(pool, &record).await
    {
        return reply;
    }
    if !verdict.bind_execution(&execution) {
        return refused(None);
    }
    #[cfg(all(any(test, feature = "test-support"), unix))]
    super::hosted_probe_tests::run_before_selection_probe().await;
    let Some(lock) = execution.lock(pool, None).await else {
        return (changed(), None);
    };
    let lifecycle = force_kill_turn_with_verdict(
        state.health_registry.as_deref(),
        verdict,
        reason,
        classify_session_termination_reason(reason),
    )
    .await;
    if lifecycle.host_guard_kept() {
        return refused(None);
    }
    if lifecycle.mailbox_foreground_free != Some(true) {
        return refused(Some("incomplete"));
    }
    if lock.disconnect(&execution).await.is_err() {
        return (changed(), Some("incomplete"));
    }
    let body = json!(ForceKillResponse {
        ok: true,
        tmux_killed: false,
        inflight_cleared: lifecycle.inflight_cleared,
        lifecycle_path: lifecycle.lifecycle_path,
        queued_remaining: lifecycle.queue_depth,
        queue_preserved: lifecycle.queue_preserved,
        termination: None,
    });
    ((StatusCode::OK, Json(body)), Some("completed"))
}
