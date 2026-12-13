use super::super::*;
use super::task_effects::{FORCE_KILL_RETRY_LIMIT, activates_auto_queue, fail_or_retry};
use crate::db::dispatched_sessions::termination as termination_db;
use crate::services::cluster::node_registry::force_kill::{LegacyPermit, changed};
use crate::services::queue::CancelRegistry;
use crate::services::turn_lifecycle::{
    ForceKillRow, TurnLifecycleTarget, force_kill_turn_with_verdict, force_kill_verdict,
};

/// What a force-kill drives: the queue cancel's registry and the auto-queue slot reset.
pub trait ForceKillRegistry: CancelRegistry + ManagedResetPort {}
impl<T: CancelRegistry + ManagedResetPort> ForceKillRegistry for T {}

type Reply = (StatusCode, Json<serde_json::Value>);

/// What the session read and the forward fence settled for a force-kill run on this node.
pub(in super::super) struct Prepared<'a> {
    /// The row's current primary key; the tmux name and every write follow it.
    pub(in super::super) session_key: String,
    /// The key as asked, which may be an alias the row kept from an earlier name.
    pub(in super::super) requested_key: &'a str,
    pub(in super::super) tmux_name: String,
    pub(in super::super) provider: Option<ProviderKind>,
    pub(in super::super) pool: &'a sqlx::PgPool,
    pub(in super::super) active_dispatch_id: Option<String>,
    pub(in super::super) agent_id: Option<String>,
    pub(in super::super) runtime_channel_id: Option<String>,
    pub(in super::super) session_provider: Option<String>,
    execution: Option<(termination_db::KillExecution, Option<serde_json::Value>)>,
    #[cfg(unix)]
    pub(in super::super) hosted: Option<termination_db::ForceKillHosted>,
}

pub async fn force_kill_cli<R: ForceKillRegistry>(
    state: &AppState<R>,
    headers: &HeaderMap,
    key: &str,
    permit: LegacyPermit,
) -> Reply {
    run(state, headers, key, permit.options(), Some(&permit)).await
}

pub(in super::super) async fn run<R: ForceKillRegistry>(
    state: &AppState<R>,
    headers: &HeaderMap,
    session_key: &str,
    options: &ForceKillOptions,
    permit: Option<&LegacyPermit>,
) -> Reply {
    let retry = options.retry;
    let reason = options
        .reason
        .as_deref()
        .unwrap_or("force-kill API invoked");
    let prepared = match prepare(state, headers, session_key, options, reason, permit).await {
        Ok(prepared) => prepared,
        Err(reply) => return reply,
    };
    #[cfg(unix)]
    if let Some(reply) =
        super::super::herdr_kill::herdr_force_kill(state, &prepared, retry, reason).await
    {
        return reply;
    }
    legacy_force_kill(state, prepared, retry, reason).await
}

async fn prepare<'a, R>(
    state: &'a AppState<R>,
    headers: &HeaderMap,
    session_key: &'a str,
    options: &ForceKillOptions,
    reason: &str,
    permit: Option<&LegacyPermit>,
) -> Result<Prepared<'a>, Reply> {
    let malformed = || {
        let error = "invalid session_key format — expected legacy host:tmux or namespaced provider/token/host:tmux";
        (StatusCode::BAD_REQUEST, Json(json!({"error": error})))
    };
    if tmux_name_from_session_key(session_key).is_none() {
        return Err(malformed());
    }
    let requested_key = session_key;

    // Query session from the authoritative store.
    let Some(pool) = state.pg_pool_ref() else {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "postgres pool unavailable"})),
        ));
    };
    let loaded = termination_db::load_force_kill_session_hosted_pg(pool, requested_key).await;
    let (session, record) = match loaded {
        Ok(Some(selected)) => selected,
        Ok(None) => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(json!({"error": "session not found"})),
            ));
        }
        Err(error) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error})),
            ));
        }
    };
    let session_key = record.session_key.clone();
    // An alias names the row; only the row's current primary names the live tmux session.
    let tmux_name = tmux_name_from_session_key(&session_key).ok_or_else(malformed)?;
    let (active_dispatch_id, agent_id, runtime_channel_id, session_provider, owner_instance_id) =
        session;

    let forward_context = crate::services::session_forwarding::ForwardCallerContext::from(state);
    if let Err(response) = crate::services::session_forwarding::enforce_receiver_fence(
        headers,
        owner_instance_id.as_deref(),
        forward_context.cluster_instance_id.as_deref(),
    ) {
        return Err(response);
    }
    if let Some(permit) = permit {
        permit
            .route(&forward_context, &record.execution, pool)
            .await?;
    } else if !crate::services::session_forwarding::is_forwarded_request(headers) {
        match crate::services::session_forwarding::resolve_forward_target(
            &forward_context,
            owner_instance_id.as_deref(),
            pool,
        )
        .await
        {
            crate::services::session_forwarding::ForwardResolution::Local => {}
            crate::services::session_forwarding::ForwardResolution::Forward(target) => {
                return Err(crate::services::session_forwarding::forward_force_kill(
                    &forward_context,
                    &target,
                    &session_key,
                    options.retry,
                    reason,
                )
                .await);
            }
            crate::services::session_forwarding::ForwardResolution::Unavailable {
                status,
                body,
            } => {
                return Err((status, Json(body)));
            }
        }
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
        agent_id,
        runtime_channel_id,
        session_provider,
        execution: permit.map(|_| (record.execution.clone(), record.hosted.clone())),
        #[cfg(unix)]
        hosted: (permit.is_none()
            && crate::services::session_host::operation_policy::terminate_enabled())
        .then_some(record),
    })
}

async fn legacy_force_kill<R: ForceKillRegistry>(
    state: &AppState<R>,
    prepared: Prepared<'_>,
    retry: bool,
    reason: &str,
) -> Reply {
    let Prepared {
        session_key,
        tmux_name,
        provider,
        pool,
        active_dispatch_id,
        agent_id,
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
            return changed();
        }
        #[cfg(all(any(test, feature = "test-support"), unix))]
        super::super::herdr_probe_tests::run_before_selection_probe().await;
        let Some(lock) = execution.lock(pool, hosted.as_ref()).await else {
            return changed();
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
        return (StatusCode::CONFLICT, Json(body));
    }

    // 1. Kill tmux session (or confirm the runtime path already stopped it).
    let tmux_killed = lifecycle.tmux_killed;

    // 2. Clear persistent inflight state by matching tmux_session_name/channel_id.
    let inflight_cleared = lifecycle.inflight_cleared;

    // 3. Update session → disconnected, clear active fields
    // 4. Mark dispatch → failed
    // 5. Optionally create retry dispatch via central path (#108)
    let dispatch = active_dispatch_id.as_deref();
    let set_status = crate::dispatch::set_dispatch_status_on_pg_boxed;
    let result = if let (Some(lock), Some((execution, _))) = (lock, execution) {
        if lock.disconnect(&execution).await.is_err() {
            return changed();
        }
        termination_db::prepare_force_kill_retry_pg(pool, session_key, dispatch, retry, set_status)
            .await
    } else {
        termination_db::disconnect_session_and_prepare_retry_pg(
            pool,
            session_key,
            dispatch,
            retry,
            set_status,
        )
        .await
    };
    let retry_meta = match result {
        Ok(meta) => meta,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error})),
            );
        }
    };
    let (retry_dispatch_id, retry_skipped_reason) =
        match fail_or_retry(pool, session_key, retry_meta).await {
            Ok(outcome) => outcome,
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": error})),
                );
            }
        };

    let queue_activation_requested =
        if activates_auto_queue(retry_dispatch_id.as_deref(), retry_skipped_reason) {
            if let Some(ref aid) = agent_id {
                spawn_auto_queue_activate_for_agent(state.clone(), aid.clone());
                true
            } else {
                false
            }
        } else {
            false
        };

    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] ⚡ force-kill: session={}, tmux_killed={}, inflight_cleared={}, dispatch_failed={:?}, lifecycle={}",
        session_key,
        tmux_killed,
        inflight_cleared,
        active_dispatch_id,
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
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "tmux_killed": tmux_killed,
            "inflight_cleared": inflight_cleared,
            "lifecycle_path": lifecycle.lifecycle_path,
            "queued_remaining": lifecycle.queue_depth,
            "queue_preserved": lifecycle.queue_preserved,
            "dispatch_failed": active_dispatch_id,
            "retry_dispatch_id": retry_dispatch_id,
            "retry_limit": FORCE_KILL_RETRY_LIMIT,
            "retry_skipped_reason": retry_skipped_reason,
            "queue_activation_requested": queue_activation_requested,
        })),
    )
}
