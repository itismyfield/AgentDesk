use super::*;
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

#[cfg(unix)]
async fn herdr_reply<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    prepared: &Prepared<'_>,
    reason: &str,
) -> Option<Reply> {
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
    Some((status, Json(body)))
}

/// What the session read and the forward fence settled for a force-kill run on this node.
pub(super) struct Prepared<'a> {
    pub(super) session_key: String,
    /// The key as asked, which may be an alias the row kept from an earlier name.
    pub(super) requested_key: &'a str,
    pub(super) provider: Option<ProviderKind>,
    pub(super) pool: &'a sqlx::PgPool,
    pub(super) active_dispatch_id: Option<String>,
    pub(super) runtime_channel_id: Option<String>,
    execution: Option<termination_db::KillExecution>,
    #[cfg(unix)]
    pub(super) hosted: Option<termination_db::ForceKillHosted>,
}

pub async fn force_kill_cli<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    headers: &HeaderMap,
    key: &str,
    permit: LegacyPermit,
) -> Reply {
    run(state, headers, key, permit.options(), Some(&permit)).await
}

pub(super) async fn run<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    headers: &HeaderMap,
    session_key: &str,
    options: &ForceKillOptions,
    permit: Option<&LegacyPermit>,
) -> Reply {
    let reason = options
        .reason
        .as_deref()
        .unwrap_or("force-kill API invoked");
    let prepared = match prepare(state, headers, session_key, reason, permit, true).await {
        Ok(prepared) => prepared,
        Err(reply) => return reply,
    };
    #[cfg(unix)]
    if let Some(reply) = herdr_reply(state, &prepared, reason).await {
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
    let (active_dispatch_id, _, runtime_channel_id, session_provider, owner_instance_id) = session;

    let forward_context = ForwardCallerContext::from(state);
    let owner = owner_instance_id.as_deref();
    if let Some(permit) = permit {
        let local = forward_context.cluster_instance_id.as_deref();
        session_forwarding::enforce_receiver_fence(headers, owner, local)?;
        permit
            .route(&forward_context, &record.execution, pool)
            .await?;
    } else if let ForwardResolution::Forward(target) =
        resolve_forwarded_session(&forward_context, headers, owner, pool).await?
    {
        if !permit_forward {
            return Err(changed());
        }
        return Err(session_forwarding::forward_force_kill(
            &forward_context,
            &target,
            &session_key,
            reason,
        )
        .await);
    }

    let provider = session_provider.as_deref().and_then(ProviderKind::from_str);
    let local = match (
        record.execution.owner.as_deref(),
        forward_context.cluster_instance_id.as_deref(),
    ) {
        (Some(owner), Some(instance)) => !owner.trim().is_empty() && owner == instance,
        (None, _) => !state.config.cluster.enabled,
        _ => false,
    };
    let execution = (record.hosted.is_none() && local && record.execution.active())
        .then(|| record.execution.clone());
    Ok(Prepared {
        session_key,
        requested_key,
        provider,
        pool,
        active_dispatch_id,
        runtime_channel_id,
        execution,
        #[cfg(unix)]
        hosted: (permit.is_none()
            && crate::services::session_host::operation_policy::terminate_enabled())
        .then_some(record),
    })
}

pub async fn stop_agent_process<R: CancelRegistry + 'static>(
    state: &AppState<R>,
    key: &str,
    expected_nonce: &str,
    reason: &str,
) -> Reply {
    let prepared = match prepare(state, &HeaderMap::new(), key, reason, None, false).await {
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
    force_kill_process(state, prepared, reason).await
}

async fn force_kill_process<R: CancelRegistry>(
    state: &AppState<R>,
    prepared: Prepared<'_>,
    reason: &str,
) -> Reply {
    let Prepared {
        session_key,
        provider,
        pool,
        runtime_channel_id,
        execution,
        ..
    } = prepared;
    let refused = || {
        (
            StatusCode::CONFLICT,
            Json(
                json!({"error": "no verified local process execution", "session_key": session_key}),
            ),
        )
    };
    let (Some(provider), Some(channel), Some(execution)) = (
        provider,
        runtime_channel_id
            .as_deref()
            .and_then(|id| id.parse::<u64>().ok()),
        execution,
    ) else {
        return refused();
    };
    let target = TurnLifecycleTarget {
        provider: Some(provider.clone()),
        channel_id: Some(poise::serenity_prelude::ChannelId::new(channel)),
        tmux_name: String::new(),
    };
    let row = ForceKillRow {
        pool,
        session_key: &session_key,
        stored_provider: Some(provider.as_str()),
    };
    let mut verdict =
        force_kill_verdict(state.health_registry.as_deref(), &target, Some(row)).await;
    if !verdict.bind_execution(&execution) {
        return refused();
    }
    #[cfg(all(any(test, feature = "test-support"), unix))]
    super::herdr_probe_tests::run_before_selection_probe().await;
    let Some(lock) = execution.lock(pool, None).await else {
        return changed();
    };
    let lifecycle = force_kill_turn_with_verdict(
        state.health_registry.as_deref(),
        verdict,
        reason,
        classify_session_termination_reason(reason),
    )
    .await;
    if lifecycle.host_guard_kept() || lifecycle.mailbox_foreground_free != Some(true) {
        return refused();
    }
    if lock.disconnect(&execution).await.is_err() {
        return changed();
    }
    (
        StatusCode::OK,
        Json(json!(ForceKillResponse {
            ok: true,
            tmux_killed: false,
            inflight_cleared: lifecycle.inflight_cleared,
            lifecycle_path: lifecycle.lifecycle_path,
            queued_remaining: lifecycle.queue_depth,
            queue_preserved: lifecycle.queue_preserved,
            termination: None,
        })),
    )
}
