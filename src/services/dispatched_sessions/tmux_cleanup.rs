//! Tmux-only cleanup of legacy tmux sessions, with owner forwarding and conservative idle guards.

use crate::services::session_host;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
};
use serde_json::json;
use std::sync::LazyLock;

use crate::app_state::AppState;
use crate::db::dispatched_sessions as dispatched_sessions_db;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::logging::observation::{Change, Observations};
use crate::services::session_forwarding::ForwardCallerContext;
use crate::services::tmux_common::runtime_activity::latest_runtime_activity_unix_nanos;
use crate::services::tmux_turn_liveness::cleanup_host::{
    CleanupHostRefusal, HostedIdlePort, confirm_idle_cleanup_key_pg,
};

use super::{
    ProviderOutputEvidence, RawProviderTranscriptObservationMode,
    classify_session_termination_reason, now_unix_nanos, provider_output_evidence,
    provider_resume_selector_is_effective,
    record_raw_provider_transcript_len_watermark_if_observed,
};

pub async fn kill_tmux_session_impl<R: HostedIdlePort>(
    state: &AppState<R>,
    headers: &HeaderMap,
    session_key: &str,
    reason: &str,
    minimum_idle_minutes: Option<u64>,
) -> (StatusCode, Json<serde_json::Value>) {
    kill_tmux_with_context(
        &ForwardCallerContext::from(state),
        state
            .health_registry
            .as_deref()
            .map(|port| port as &dyn HostedIdlePort),
        headers,
        session_key,
        reason,
        minimum_idle_minutes,
    )
    .await
}

pub(super) async fn kill_tmux_with_context(
    forward_context: &ForwardCallerContext,
    hosted: Option<&dyn HostedIdlePort>,
    headers: &HeaderMap,
    session_key: &str,
    reason: &str,
    minimum_idle_minutes: Option<u64>,
) -> (StatusCode, Json<serde_json::Value>) {
    let malformed = || {
        let error = "invalid session_key format — expected legacy host:tmux or namespaced provider/token/host:tmux";
        (StatusCode::BAD_REQUEST, Json(json!({"error": error})))
    };
    if tmux_name_from_session_key(session_key).is_none() {
        return malformed();
    }

    let Some(pool) = forward_context.pg_pool.as_ref() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "postgres pool unavailable"})),
        );
    };
    let (current_key, session) =
        match dispatched_sessions_db::termination::load_force_kill_session_pg(pool, session_key)
            .await
        {
            Ok(Some(selected)) => selected,
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "session not found"})),
                );
            }
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": error})),
                );
            }
        };
    // The request may name an alias; the name, markers, probe and kill follow the row's primary.
    let primary = current_key == session_key;
    let session_key = current_key.as_str();
    let Some(tmux_name) = tmux_name_from_session_key(session_key) else {
        return malformed();
    };
    let (active_dispatch_id, _agent_id, runtime_channel_id, session_provider, owner_instance_id) =
        session;
    let provider = crate::services::provider::session_source::session_provider(
        session_provider.as_deref(),
        Some(session_key),
        &tmux_name,
    );

    if let Err(response) = crate::services::session_forwarding::enforce_receiver_fence(
        headers,
        owner_instance_id.as_deref(),
        forward_context.cluster_instance_id.as_deref(),
    ) {
        return response;
    }
    if !crate::services::session_forwarding::is_forwarded_request(headers) {
        match crate::services::session_forwarding::resolve_forward_target(
            forward_context,
            owner_instance_id.as_deref(),
            pool,
        )
        .await
        {
            crate::services::session_forwarding::ForwardResolution::Local => {}
            crate::services::session_forwarding::ForwardResolution::Forward(target) => {
                return crate::services::session_forwarding::forward_kill_tmux(
                    forward_context,
                    &target,
                    session_key,
                    reason,
                    minimum_idle_minutes,
                )
                .await;
            }
            crate::services::session_forwarding::ForwardResolution::Unavailable {
                status,
                body,
            } => {
                return (status, Json(body));
            }
        }
    }
    let effective_provider_name =
        (provider.as_ref().map(|provider| provider.as_str())).or(session_provider.as_deref());

    // The owner checks the host before its first probe or write, whatever the reason.
    let hosted_threshold = minimum_idle_minutes
        .filter(|_| primary && active_dispatch_id.is_none() && reason.starts_with("idle "));
    let host = confirm_idle_cleanup_key_pg(pool, session_key, hosted_threshold).await;
    static OBSERVATIONS: LazyLock<Observations<String, Option<CleanupHostRefusal>>> =
        LazyLock::new(Observations::default);
    let change = OBSERVATIONS.record(session_key.to_owned(), host.as_ref().err().copied());
    if let Err(refusal) = host {
        adk_runtime::log_observation!(
            change,
            WARN,
            target: module_path!(),
            session_key,
            preserved_reason = refusal.reason(),
            reason,
            "kill-tmux: not a legacy tmux session; tmux, row and selectors left untouched"
        );
        return preserved_without_probe(pool, session_key, &tmux_name, refusal.reason()).await;
    }
    if change == Change::Changed {
        tracing::info!(
            session_key,
            reason,
            "kill-tmux: host check admitted cleanup"
        );
    }
    if let Ok(Some(guard)) = host {
        if runtime_channel_id
            .as_deref()
            .is_some_and(|channel| channel != guard.channel_id())
        {
            return preserved_without_probe(pool, session_key, &tmux_name, "host_row_conflict")
                .await;
        }
        let Some(port) = hosted else {
            return preserved_without_probe(
                pool,
                session_key,
                &tmux_name,
                "idle_runtime_unavailable",
            )
            .await;
        };
        if let Err(reason) = port
            .terminate_idle(pool.clone(), current_key.clone(), guard)
            .await
        {
            return preserved_without_probe(pool, session_key, &tmux_name, reason).await;
        }
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "tmux_killed": false,
                "tmux_was_alive": null,
                "hosted_terminated": true,
                "session_row_disconnected": true,
                "session_row_preserved": true,
            })),
        );
    }
    let reason_is_idle_cleanup = reason_is_idle_cleanup_reason(reason);
    use crate::services::{platform::tmux::session_presence, session_host::SessionPresence};
    let probe_name = tmux_name.clone();
    let tmux_presence = tokio::task::spawn_blocking(move || session_presence(&probe_name))
        .await
        .unwrap_or(SessionPresence::ProbeFailed);
    // A failed probe is not a missing session: no kill and no disconnected row.
    if tmux_presence == SessionPresence::ProbeFailed {
        return preserved_without_probe(pool, session_key, &tmux_name, "tmux_probe_failed").await;
    }
    let tmux_was_alive = tmux_presence == SessionPresence::Present;
    let mut idle_decision_last_seen_nanos = None;
    let mut idle_decision_runtime_activity_nanos = None;
    let mut idle_decision_runtime_activity_age_minutes = None;

    if should_skip_idle_cleanup_for_active_dispatch(active_dispatch_id.as_deref(), reason) {
        let last_seen_nanos =
            dispatched_sessions_db::session_last_seen_unix_nanos_pg(pool, session_key)
                .await
                .unwrap_or(0);
        let runtime_activity_nanos = latest_runtime_activity_unix_nanos(&tmux_name);
        let runtime_activity_age_minutes =
            runtime_activity_age_minutes(runtime_activity_nanos, now_unix_nanos());
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(
            session_key,
            tmux_session = %tmux_name,
            active_dispatch_id = ?active_dispatch_id,
            last_seen_unix_nanos = last_seen_nanos,
            runtime_activity_unix_nanos = runtime_activity_nanos,
            runtime_activity_age_minutes,
            minimum_idle_minutes,
            reason,
            decision = "skip_active_dispatch",
            "  [{ts}] 🛡 kill-tmux: SKIPPED idle cleanup — active dispatch is still attached, dispatch cleanup owns this session (#3718).",
        );
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "tmux_killed": false,
                "tmux_was_alive": tmux_was_alive,
                "tmux_session_name": tmux_name,
                "session_row_preserved": true,
                "skipped_active_dispatch_guard": true,
                "runtime_activity_age_minutes": runtime_activity_age_minutes,
                "minimum_idle_minutes": minimum_idle_minutes,
                "active_dispatch_id": active_dispatch_id,
            })),
        );
    }

    // #3053: live-activity guard. idle-kill selects on COALESCE(last_heartbeat,
    // created_at); if the matching heartbeat path silently missed this row,
    // a still-working tmux session can be selected for kill while it is alive.
    // Before killing a live session, compare its idle-kill "last seen" instant
    // against the most recent runtime activity (relay output / generation
    // marker mtime). When runtime activity is NEWER, the session is not idle:
    // refresh the heartbeat and SKIP the kill so the next idle-kill tick no
    // longer selects it. Forced/explicit reasons are not affected — this guard
    // only fires for the idle-cleanup reason shape and a live tmux.
    if tmux_was_alive && reason_is_idle_cleanup && active_dispatch_id.is_none() {
        let last_seen_nanos =
            dispatched_sessions_db::session_last_seen_unix_nanos_pg(pool, session_key)
                .await
                .unwrap_or(0);
        // Provider output and open turns only; spawn markers and touched mtimes
        // no longer count as activity.
        let evidence = provider_output_evidence(&tmux_name);
        let runtime_activity_nanos = evidence.output_unix_nanos;
        let now_nanos = now_unix_nanos();
        let runtime_activity_age_minutes =
            runtime_activity_age_minutes(runtime_activity_nanos, now_nanos);
        idle_decision_last_seen_nanos = Some(last_seen_nanos);
        idle_decision_runtime_activity_nanos = Some(runtime_activity_nanos);
        idle_decision_runtime_activity_age_minutes = runtime_activity_age_minutes;
        if let Some(decision) =
            idle_kill_skip_decision(last_seen_nanos, evidence, now_nanos, minimum_idle_minutes)
        {
            // An open turn is re-checked every tick instead of buying another idle window.
            let refreshed = decision == "skip_live_output"
                && dispatched_sessions_db::refresh_session_heartbeat_by_key_to_unix_nanos_pg(
                    pool,
                    session_key,
                    runtime_activity_nanos,
                )
                .await;
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                session_key,
                tmux_session = %tmux_name,
                last_seen_unix_nanos = last_seen_nanos,
                runtime_activity_unix_nanos = runtime_activity_nanos,
                runtime_activity_age_minutes,
                minimum_idle_minutes,
                heartbeat_refreshed = refreshed,
                turn_open = evidence.turn_open,
                reason,
                decision,
                "  [{ts}] 🛡 kill-tmux: SKIPPED idle kill — provider output newer than last_heartbeat and within idle threshold, or a turn is still open (#3053/#7897). Heartbeat refreshed to provider output.",
            );
            return (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "tmux_killed": false,
                    "tmux_was_alive": true,
                    "tmux_session_name": tmux_name,
                    "session_row_preserved": true,
                    "skipped_live_activity_guard": true,
                    "decision": decision,
                    "turn_open": evidence.turn_open,
                    "heartbeat_refreshed": refreshed,
                    "runtime_activity_age_minutes": runtime_activity_age_minutes,
                    "minimum_idle_minutes": minimum_idle_minutes,
                    "active_dispatch_id": active_dispatch_id,
                })),
            );
        }
    }

    // The final decision reads the provider-native transcript and live pane,
    // independently of inflight/relay health. Quiet long turns, approval waits,
    // background children and unknown evidence must all survive idle cleanup.
    let mut idle_tmux_kill_result = None;
    if tmux_was_alive && (reason_is_idle_cleanup || minimum_idle_minutes.is_some()) {
        let unoccupied = crate::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(
            pool,
            session_key,
        )
        .await;
        let probe_name = tmux_name.clone();
        let probe_reason = reason.to_string();
        // The stored provider session id can re-prove a Codex rollout after its binding and marker are gone.
        let stored = match dispatched_sessions_db::load_provider_session_ids_pg(
            pool,
            session_key,
            effective_provider_name,
        )
        .await
        {
            Ok(ids) => ids.map(|ids| (ids.raw_provider_session_id, ids.cwd)),
            Err(error) => {
                tracing::warn!(
                    session_key,
                    error,
                    "kill-tmux: stored provider session unreadable"
                );
                None
            }
        };
        let probe = if unoccupied {
            tokio::task::spawn_blocking(move || {
                crate::services::tmux_turn_liveness::kill_proven_idle_provider_session(
                    &probe_name,
                    &probe_reason,
                    || {
                        let (id, cwd) = stored.unwrap_or_default();
                        crate::services::codex_tui::session::prove_codex_rollout_by_session_id(
                            id.as_deref(),
                            cwd.as_deref(),
                            None,
                        )
                        .map_err(Some)
                    },
                )
            })
            .await
            .unwrap_or(Err(("probe_task_failed", None)))
        } else {
            Err(("session_occupied", None))
        };
        match probe {
            Ok(killed) => idle_tmux_kill_result = Some(killed),
            Err((preserved_reason, transcript_diagnostic)) => {
                tracing::info!(
                    session_key,
                    preserved_reason,
                    transcript_diagnostic = ?transcript_diagnostic,
                    "idle cleanup preserved provider: idle state not proven"
                );
                record_idle_cleanup_preserved(
                    pool,
                    session_key,
                    &tmux_name,
                    preserved_reason,
                    idle_decision_last_seen_nanos,
                )
                .await;
                return (
                    StatusCode::OK,
                    Json(json!({
                        "ok": true,
                        "tmux_killed": false,
                        "tmux_was_alive": true,
                        "tmux_session_name": tmux_name,
                        "session_row_preserved": true,
                        "skipped_provider_activity_guard": true,
                        "preserved_reason": preserved_reason,
                        "transcript_diagnostic": transcript_diagnostic,
                    })),
                );
            }
        }
    }

    let tmux_killed = if let Some(killed) = idle_tmux_kill_result {
        killed
    } else if tmux_was_alive {
        session_host::TmuxHost.kill(&tmux_name, reason)
    } else {
        false
    };

    // #3052/#3693: a tmux-only idle cleanup must not silently claim
    // "preserved for resume". For Claude TUI, selector presence alone is not
    // enough: the next launch only resumes when the selected UUID has a
    // transcript under the persisted cwd; otherwise it forces a fresh UUID.
    // Non-Claude providers keep the existing selector-presence contract.
    let resumable = match dispatched_sessions_db::load_provider_session_ids_pg(
        pool,
        session_key,
        effective_provider_name,
    )
    .await
    {
        Ok(Some(ids)) => {
            let resumable = provider_resume_selector_is_effective(effective_provider_name, &ids);
            record_raw_provider_transcript_len_watermark_if_observed(
                pool,
                &ids.resolved_session_key,
                effective_provider_name,
                &ids,
                None,
                RawProviderTranscriptObservationMode::GrowthFlagOnly,
            )
            .await;
            resumable
        }
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(
                "  [kill-tmux] failed to verify resume selector for {}: {}",
                session_key,
                error
            );
            false
        }
    };

    let ts = chrono::Local::now().format("%H:%M:%S");
    if resumable {
        tracing::info!(
            "  [{ts}] ✂ kill-tmux: session={}, tmux_killed={}, tmux_was_alive={}, active_dispatch_id={:?} (DB row preserved for resume, resumable=true)",
            session_key,
            tmux_killed,
            tmux_was_alive,
            active_dispatch_id
        );
    } else {
        tracing::info!(
            "  [{ts}] ✂ kill-tmux: session={}, tmux_killed={}, tmux_was_alive={}, active_dispatch_id={:?} (DB row retained but no effective provider resume selector present, resumable=false)",
            session_key,
            tmux_killed,
            tmux_was_alive,
            active_dispatch_id
        );
    }

    // #2861: when the tmux session is already gone, the row is a zombie — it
    // claims a live process that no longer exists. Reconcile it to
    // `disconnected` (selectors preserved) so idle-kill stops re-selecting it
    // every tick and starving genuinely-alive idle sessions behind it. Only
    // rows with no in-flight dispatch are touched (force-kill owns those).
    let mut session_row_disconnected = false;
    if !tmux_was_alive && active_dispatch_id.is_none() {
        session_row_disconnected =
            dispatched_sessions_db::reconcile_orphaned_tmuxless_session_pg(pool, session_key).await;
        if session_row_disconnected {
            tracing::info!(
                "  [{ts}] ↪ kill-tmux: tmux already gone for {} — reconciled stale row to disconnected (selectors preserved)",
                session_key
            );
            crate::services::termination_audit::record_termination_with_handles(
                Some(pool),
                session_key,
                None,
                "kill_tmux_api",
                "stale_tmux_reconcile",
                Some("tmux already gone; idle row reconciled to disconnected"),
                None,
                None,
                Some(false),
            );
        }
    }

    if tmux_killed {
        let termination_reason_code = classify_session_termination_reason(reason);
        crate::services::termination_audit::record_termination_with_handles(
            Some(pool),
            session_key,
            active_dispatch_id.as_deref(),
            "kill_tmux_api",
            termination_reason_code,
            Some(reason),
            None,
            None,
            Some(false),
        );
    }

    if reason_is_idle_cleanup {
        if idle_decision_last_seen_nanos.is_none() {
            idle_decision_last_seen_nanos = Some(
                dispatched_sessions_db::session_last_seen_unix_nanos_pg(pool, session_key)
                    .await
                    .unwrap_or(0),
            );
        }
        if idle_decision_runtime_activity_nanos.is_none() {
            let runtime_activity_nanos = latest_runtime_activity_unix_nanos(&tmux_name);
            idle_decision_runtime_activity_nanos = Some(runtime_activity_nanos);
            idle_decision_runtime_activity_age_minutes =
                runtime_activity_age_minutes(runtime_activity_nanos, now_unix_nanos());
        }
        tracing::info!(
            session_key,
            tmux_session = %tmux_name,
            tmux_killed,
            tmux_was_alive,
            session_row_disconnected,
            resumable,
            active_dispatch_id = ?active_dispatch_id,
            last_seen_unix_nanos = idle_decision_last_seen_nanos,
            runtime_activity_unix_nanos = idle_decision_runtime_activity_nanos,
            runtime_activity_age_minutes = idle_decision_runtime_activity_age_minutes,
            minimum_idle_minutes,
            reason,
            decision = "kill_idle",
            "kill-tmux: idle cleanup decision (#3718)"
        );
    }

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "tmux_killed": tmux_killed,
            "tmux_was_alive": tmux_was_alive,
            "tmux_session_name": tmux_name,
            "session_row_preserved": true,
            "session_row_disconnected": session_row_disconnected,
            "resumable": resumable,
            "active_dispatch_id": active_dispatch_id,
        })),
    )
}

/// Kill-tmux answer when nothing was probed or changed; idle-kill does not count it.
async fn preserved_without_probe(
    pool: &sqlx::PgPool,
    session_key: &str,
    tmux_name: &str,
    preserved_reason: &'static str,
) -> (StatusCode, Json<serde_json::Value>) {
    record_idle_cleanup_preserved(pool, session_key, tmux_name, preserved_reason, None).await;
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "tmux_killed": false,
            "tmux_was_alive": null,
            "tmux_session_name": tmux_name,
            "session_row_preserved": true,
            "skipped_provider_activity_guard": true,
            "preserved_reason": preserved_reason,
        })),
    )
}

/// A kill skipped because idle could not be proven is recorded as an
/// `idle_cleanup_preserved` event and a WARN line (#5993): channel, preserve
/// reason and time since last heartbeat.
async fn record_idle_cleanup_preserved(
    pool: &sqlx::PgPool,
    session_key: &str,
    tmux_name: &str,
    preserved_reason: &str,
    last_seen_nanos: Option<i64>,
) {
    let last_seen_nanos = match last_seen_nanos {
        Some(nanos) => nanos,
        None => dispatched_sessions_db::session_last_seen_unix_nanos_pg(pool, session_key)
            .await
            .unwrap_or(0),
    };
    let channel = crate::services::provider::parse_provider_and_channel_from_tmux_name(tmux_name)
        .map_or_else(|| tmux_name.to_string(), |(_, channel)| channel);
    crate::services::observability::record_idle_cleanup_preserved(
        session_key,
        &channel,
        preserved_reason,
        runtime_activity_age_minutes(last_seen_nanos, now_unix_nanos()),
    );
}

fn reason_is_idle_cleanup_reason(reason: &str) -> bool {
    reason.contains("idle") || reason.contains("자동 정리")
}

pub(super) fn runtime_activity_age_minutes(
    runtime_activity_nanos: i64,
    now_nanos: i64,
) -> Option<u64> {
    if runtime_activity_nanos <= 0 {
        return None;
    }
    if now_nanos <= runtime_activity_nanos {
        return Some(0);
    }
    Some(((now_nanos - runtime_activity_nanos) / 60_000_000_000) as u64)
}

pub(super) fn should_skip_idle_kill_for_live_runtime_activity(
    last_seen_nanos: i64,
    runtime_activity_nanos: i64,
    now_nanos: i64,
    minimum_idle_minutes: Option<u64>,
) -> bool {
    if runtime_activity_nanos <= 0 || runtime_activity_nanos <= last_seen_nanos {
        return false;
    }
    match (
        runtime_activity_age_minutes(runtime_activity_nanos, now_nanos),
        minimum_idle_minutes,
    ) {
        (Some(age), Some(threshold)) => age < threshold,
        (Some(_), None) => true,
        _ => false,
    }
}

/// An open turn (user submitted, assistant mid-tool) protects even a quiet long tool run;
/// otherwise the provider-output age decides exactly as the live-activity guard did.
pub(super) fn idle_kill_skip_decision(
    last_seen_nanos: i64,
    evidence: ProviderOutputEvidence,
    now_nanos: i64,
    minimum_idle_minutes: Option<u64>,
) -> Option<&'static str> {
    if evidence.turn_open {
        return Some("skip_open_turn");
    }
    should_skip_idle_kill_for_live_runtime_activity(
        last_seen_nanos,
        evidence.output_unix_nanos,
        now_nanos,
        minimum_idle_minutes,
    )
    .then_some("skip_live_output")
}

pub(super) fn should_skip_idle_cleanup_for_active_dispatch(
    active_dispatch_id: Option<&str>,
    reason: &str,
) -> bool {
    active_dispatch_id.is_some() && reason_is_idle_cleanup_reason(reason)
}
