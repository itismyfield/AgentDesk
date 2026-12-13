use super::super::*;
use crate::db::dispatched_sessions::termination as termination_db;
use crate::services::queue::CancelRegistry;
use crate::services::turn_lifecycle::{ForceKillRow, TurnLifecycleTarget, force_kill_turn_for_row};

type Reply = (StatusCode, Json<serde_json::Value>);

/// The surface that asked: only the HTTP route may hand a Herdr execution to the terminate service.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Entry {
    Direct,
    Http,
}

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
    pub(in super::super) runtime_channel_id: Option<String>,
    pub(in super::super) session_provider: Option<String>,
    /// The same read's hosted record; read only for an HTTP force-kill with terminate on.
    #[cfg(unix)]
    pub(in super::super) hosted: Option<termination_db::ForceKillHosted>,
}

/// The terminate switch decides, before any IO, whether the session read also takes the record.
fn reads_hosted(entry: Entry) -> bool {
    #[cfg(unix)]
    return entry == Entry::Http
        && crate::services::session_host::operation_policy::terminate_enabled();
    #[cfg(not(unix))]
    let _ = entry;
    #[cfg(not(unix))]
    return false;
}

pub(in super::super) async fn force_kill_session_impl_with_reason_and_forwarding<
    R: CancelRegistry + 'static,
>(
    state: &AppState<R>,
    headers: &HeaderMap,
    session_key: &str,
    reason: &str,
    entry: Entry,
) -> Reply {
    let hosted = reads_hosted(entry);
    let prepared = match prepare(state, headers, session_key, reason, hosted).await {
        Ok(prepared) => prepared,
        Err(reply) => return reply,
    };
    #[cfg(unix)]
    if let Some(reply) = super::super::herdr_kill::herdr_force_kill(state, &prepared, reason).await
    {
        return reply;
    }
    legacy_force_kill(state, prepared, reason).await
}

async fn prepare<'a, R>(
    state: &'a AppState<R>,
    headers: &HeaderMap,
    session_key: &'a str,
    reason: &str,
    hosted: bool,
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
    #[cfg(unix)]
    let loaded = if hosted {
        termination_db::load_force_kill_session_hosted_pg(pool, requested_key)
            .await
            .map(|row| {
                row.map(|(session, record)| (record.session_key.clone(), session, Some(record)))
            })
    } else {
        termination_db::load_force_kill_session_pg(pool, requested_key)
            .await
            .map(|row| row.map(|(current, session)| (current, session, None)))
    };
    #[cfg(not(unix))]
    let loaded = {
        let _ = hosted;
        termination_db::load_force_kill_session_pg(pool, requested_key)
            .await
            .map(|row| row.map(|(current, session)| (current, session, ())))
    };
    let (session_key, session, _record) = match loaded {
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
    // An alias names the row; only the row's current primary names the live tmux session.
    let tmux_name = tmux_name_from_session_key(&session_key).ok_or_else(malformed)?;
    let (active_dispatch_id, _, runtime_channel_id, session_provider, owner_instance_id) = session;

    let forward_context = crate::services::session_forwarding::ForwardCallerContext::from(state);
    if let Err(response) = crate::services::session_forwarding::enforce_receiver_fence(
        headers,
        owner_instance_id.as_deref(),
        forward_context.cluster_instance_id.as_deref(),
    ) {
        return Err(response);
    }
    if !crate::services::session_forwarding::is_forwarded_request(headers) {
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
        runtime_channel_id,
        session_provider,
        #[cfg(unix)]
        hosted: _record,
    })
}

async fn legacy_force_kill<R: CancelRegistry>(
    state: &AppState<R>,
    prepared: Prepared<'_>,
    reason: &str,
) -> Reply {
    let Prepared {
        session_key,
        tmux_name,
        provider,
        pool,
        active_dispatch_id,
        runtime_channel_id,
        session_provider,
        ..
    } = prepared;
    let session_key = session_key.as_str();
    let termination_reason_code = classify_session_termination_reason(reason);

    let row = ForceKillRow {
        pool,
        session_key,
        stored_provider: session_provider.as_deref(),
    };
    let lifecycle = force_kill_turn_for_row(
        state.health_registry.as_deref(),
        &TurnLifecycleTarget {
            provider,
            channel_id: runtime_channel_id
                .as_deref()
                .and_then(|channel_id| channel_id.parse::<u64>().ok())
                .map(poise::serenity_prelude::ChannelId::new),
            tmux_name: tmux_name.clone(),
        },
        row,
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

    if let Err(error) = termination_db::disconnect_session_pg(pool, session_key).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error})),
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
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "tmux_killed": tmux_killed,
            "inflight_cleared": inflight_cleared,
            "lifecycle_path": lifecycle.lifecycle_path,
            "queued_remaining": lifecycle.queue_depth,
            "queue_preserved": lifecycle.queue_preserved,
        })),
    )
}
