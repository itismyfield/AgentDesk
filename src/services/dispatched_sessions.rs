use crate::app_state::AppState;
use crate::db::dispatched_sessions as dispatched_sessions_db;
use crate::db::session_agent_resolution::{
    SessionAgentEvidence, normalize_thread_channel_id, parse_thread_channel_id_from_session_key,
    parse_thread_channel_name, resolve_session_agent_pg,
};
use crate::db::session_status::normalize_incoming_session_status;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::session_selector_validity::{
    claude_selector_file_activity_sample, provider_is_claude, raw_provider_resume_selector,
    selected_provider_resume_selector_with_claude_home, selected_provider_session,
};
use crate::services::{provider::ProviderKind, session_host};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

mod idle_candidates;
pub use idle_candidates::{
    CandidatePage, CandidateReply, IdleCleanupScan, idle_cleanup_candidates, cleanup_idle_session_impl,
};

#[path = "dispatched_sessions/canonical_identity.rs"]
mod canonical_identity;
pub mod hosted_cleanup;
mod listing;
#[cfg(feature = "dashboard-ts")]
pub use listing::DispatchedSessionListResponse;
pub use listing::list_dispatched_sessions_pg;
pub use listing::{ListDispatchedSessionsQuery, list_dispatched_sessions};
mod output;
#[cfg(all(test, unix))]
mod resume_fence_api_tests;
pub use output::session_output;

mod current_key;
pub use current_key::current_session_key_pg;

#[cfg(unix)]
mod herdr_kill;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod herdr_probe_tests;
mod hook;
mod termination;
pub use hook::{HookSessionQuery, hook_session_with_query};

// ── Query / Body types ────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct UpdateDispatchedSessionBody {
    pub status: Option<String>,
    pub active_dispatch_id: Option<String>,
    pub model: Option<String>,
    pub tokens: Option<i64>,
    pub cwd: Option<String>,
    pub session_info: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[allow(dead_code)]
pub struct HookSessionBody {
    pub session_key: String,
    pub instance_id: Option<String>,
    pub agent_id: Option<String>,
    pub status: Option<String>,
    pub provider: Option<String>,
    pub session_info: Option<String>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub tokens: Option<u64>,
    pub cwd: Option<String>,
    pub dispatch_id: Option<String>,
    pub thread_channel_id: Option<String>,
    pub claude_session_id: Option<String>,
    pub session_id: Option<String>,
    /// Numeric Discord channel id of the originating channel (#2097). Lets
    /// the upsert resolve `sessions.agent_id` by matching `agents.discord_channel_*`
    /// directly, which the session_key-derived channel *name* path can never
    /// satisfy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// Numeric parent channel of a thread session, as the runtime confirmed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_channel_id: Option<String>,
    /// Explicit semantic owner kind. Omitted by old binaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_kind: Option<String>,
    /// Existing SHA-256-derived Discord bot namespace; never a raw token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord_token_hash: Option<String>,
    /// Durable turn-start identity. Present only for an authoritative new turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_start_nonce: Option<String>,
    /// Whether the turn start was initiated by a dispatch. Paired with nonce.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatched_origin: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DeleteSessionQuery {
    pub session_key: String,
    pub provider: Option<String>,
}

// ── Handlers ──────────────────────────────────────────────────

/// DELETE /api/dispatched-sessions/cleanup — manual: delete disconnected sessions
pub async fn cleanup_sessions<R>(
    State(state): State<AppState<R>>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        return match hosted_cleanup::cleanup_disconnected_sessions_pg(pool).await {
            Ok(result) => Ok((StatusCode::OK, Json(json!({"ok": true, "deleted": result})))),
            Err(error) => {
                Err(AppError::internal(format!("{error}")).with_code(ErrorCode::Database))
            }
        };
    }

    Err(AppError::internal("postgres pool unavailable").with_code(ErrorCode::Database))
}

/// DELETE /api/dispatched-sessions/gc-threads — periodic: delete stale thread sessions
pub async fn gc_thread_sessions<R>(
    State(state): State<AppState<R>>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        let children = crate::services::tui_o::writer::host::ChildStores;
        let deleted = hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg(pool, &children).await;
        return Ok((
            StatusCode::OK,
            Json(json!({"ok": true, "gc_threads": deleted.len()})),
        ));
    }

    Err(AppError::internal("postgres pool unavailable").with_code(ErrorCode::Database))
}

/// DELETE /api/dispatched-sessions/webhook — delete a session by session_key
pub async fn delete_session<R>(
    State(state): State<AppState<R>>,
    Query(params): Query<DeleteSessionQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        return match hosted_cleanup::delete_session_by_key_pg(pool, &params.session_key).await {
            Ok(result) => {
                if let Some(session_id) = result.session_id {
                    crate::eventbus::emit_event(
                        &state.broadcast_tx,
                        "dispatched_session_disconnect",
                        json!({"id": session_id.to_string()}),
                    );
                }
                Ok((
                    StatusCode::OK,
                    Json(json!({"ok": true, "deleted": result.deleted})),
                ))
            }
            Err(error) => {
                Err(AppError::internal(format!("{error}")).with_code(ErrorCode::Database))
            }
        };
    }

    Err(AppError::internal("postgres pool unavailable").with_code(ErrorCode::Database))
}

/// GET /api/dispatched-sessions/claude-session-id?session_key=...
/// Returns the stored provider session_id for the given session_key.
pub async fn get_claude_session_id<R>(
    State(state): State<AppState<R>>,
    Query(params): Query<DeleteSessionQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        let provider = params.provider.as_deref().filter(|s| !s.is_empty());
        return match dispatched_sessions_db::load_provider_session_ids_pg(
            pool,
            &params.session_key,
            provider,
        )
        .await
        {
            Ok(Some(ids)) => {
                let fenced =
                    dispatched_sessions_db::provider_resume_fence::load_by_resolved_key_pg(
                        pool,
                        &ids.resolved_session_key,
                    )
                    .await
                    .map_err(|error| AppError::internal(error).with_code(ErrorCode::Database))?;
                if fenced.is_some()
                    || crate::services::tui_o::cutover::requires_fresh_session(
                        ids.channel_id.as_deref(),
                        ids.instance_id.as_deref(),
                    )
                {
                    return Ok((
                        StatusCode::OK,
                        Json(json!({
                            "claude_session_id": null,
                            "session_id": null,
                            "raw_provider_session_id": null,
                        })),
                    ));
                }
                let selected_session_id =
                    selected_provider_resume_selector_for_provider_recording_observation(
                        pool, provider, &ids,
                    )
                    .await;
                Ok((
                    StatusCode::OK,
                    Json(json!({
                        "claude_session_id": ids.claude_session_id,
                        "session_id": selected_session_id,
                        "raw_provider_session_id": ids.raw_provider_session_id,
                    })),
                ))
            }
            Ok(None) => Ok((
                StatusCode::OK,
                Json(json!({
                    "claude_session_id": null,
                    "session_id": null,
                    "raw_provider_session_id": null,
                })),
            )),
            Err(error) => Err(AppError::internal(error).with_code(ErrorCode::Database)),
        };
    }

    Err(AppError::internal("postgres pool unavailable").with_code(ErrorCode::Database))
}

/// POST /api/dispatched-sessions/clear-stale-session-id
/// Clears the stale ID from every legacy row holding it outside the Herdr-configured channels.
pub async fn clear_stale_session_id<R>(
    State(state): State<AppState<R>>,
    Json(body): Json<serde_json::Value>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(sid) = body
        .get("session_id")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("claude_session_id").and_then(|v| v.as_str()))
    else {
        return Err(AppError::bad_request("session_id required"));
    };
    if let Some(pool) = state.pg_pool_ref() {
        return match dispatched_sessions_db::clear_stale_session_id_pg(pool, sid).await {
            Ok(result) => Ok((StatusCode::OK, Json(json!({"cleared": result})))),
            Err(error) => {
                Err(AppError::internal(format!("{error}")).with_code(ErrorCode::Database))
            }
        };
    }

    Err(AppError::internal("postgres pool unavailable").with_code(ErrorCode::Database))
}

/// PATCH /api/dispatched-sessions/:id
pub async fn update_dispatched_session<R>(
    State(state): State<AppState<R>>,
    Path(id): Path<i64>,
    Json(body): Json<UpdateDispatchedSessionBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    if let Some(pool) = state.pg_pool_ref() {
        if body.status.is_none()
            && body.active_dispatch_id.is_none()
            && body.model.is_none()
            && body.tokens.is_none()
            && body.cwd.is_none()
            && body.session_info.is_none()
        {
            return Err(AppError::bad_request("no fields to update"));
        }

        let normalized_status = body
            .status
            .as_deref()
            .map(|status| normalize_incoming_session_status(Some(status)));

        return match dispatched_sessions_db::update_session_pg(
            pool,
            id,
            dispatched_sessions_db::UpdateSessionParams {
                status: normalized_status,
                active_dispatch_id: body.active_dispatch_id.as_deref(),
                model: body.model.as_deref(),
                tokens: body.tokens,
                cwd: body.cwd.as_deref(),
                session_info: body.session_info.as_deref(),
            },
        )
        .await
        {
            Ok(0) => Err(AppError::not_found("session not found")),
            Ok(_) => {
                match dispatched_sessions_db::load_session_update_payload_pg(pool, id).await {
                    Ok(Some(session)) => {
                        crate::eventbus::emit_batched_event(
                            &state.batch_buffer,
                            "dispatched_session_update",
                            &id.to_string(),
                            session,
                        );
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!(
                        "[dispatched-sessions] update_dispatched_session: failed to load postgres session payload {}: {}",
                        id,
                        error
                    ),
                }
                Ok((StatusCode::OK, Json(json!({"ok": true}))))
            }
            Err(error) => Err(AppError::internal(error).with_code(ErrorCode::Database)),
        };
    }

    Err(AppError::internal("postgres pool unavailable").with_code(ErrorCode::Database))
}

pub use crate::services::cluster::node_registry::force_kill::ForceKillOptions;
pub use termination::{ForceKillResponse, session::{force_kill_cli, stop_agent_process}};

fn classify_session_termination_reason(reason: &str) -> &'static str {
    // #2045 Finding 16 (P3): honor an explicit `auto:` / `manual:` prefix
    // from callers that know their own intent. Substring matching alone
    // mis-classifies user-supplied reasons such as "user idle for 5 min"
    // as `auto_cleanup`, which downstream metrics treat as a system event.
    let trimmed = reason.trim();
    let lower_trimmed = trimmed.to_ascii_lowercase();
    if lower_trimmed.starts_with("auto:") || lower_trimmed.starts_with("system:") {
        return "auto_cleanup";
    }
    if lower_trimmed.starts_with("manual:") || lower_trimmed.starts_with("user:") {
        return "force_kill";
    }

    let lower = lower_trimmed.as_str();
    if lower.contains("idle")
        || lower.contains("auto cleanup")
        || lower.contains("자동 정리")
        || lower.contains("turn cap")
        || lower.contains("cleanup")
    {
        "auto_cleanup"
    } else {
        "force_kill"
    }
}



#[derive(Debug, Deserialize, Default)]
pub struct SessionOutputQuery {
    pub lines: Option<i32>,
}

const SESSION_OUTPUT_DEFAULT_LINES: i32 = 80;
const SESSION_OUTPUT_MAX_LINES: i32 = 2000;

pub async fn force_kill_session<R: crate::services::queue::CancelRegistry + 'static>(
    State(state): State<AppState<R>>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
    Json(body): Json<ForceKillOptions>,
) -> (StatusCode, Json<serde_json::Value>) {
    termination::session::run(&state, &headers, &session_key, &body, None).await
}

#[derive(Deserialize)]
pub struct IdleCleanupOptions {
    /// Human-readable reason for the kill (e.g. "idle 15시간 초과").
    #[serde(default)]
    pub reason: Option<String>,
    /// Policy threshold that selected this idle-cleanup candidate. When present,
    /// the kill-time live-activity guard treats runtime output newer than the
    /// DB heartbeat as the true idle anchor and skips the kill only while that
    /// output is still younger than this threshold.
    #[serde(default)]
    pub minimum_idle_minutes: Option<u64>,
}

pub async fn cleanup_idle_session<R: session_host::herdr_host::HostedIdlePort>(
    State(state): State<AppState<R>>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
    Json(body): Json<IdleCleanupOptions>,
) -> (StatusCode, Json<serde_json::Value>) {
    let reason = body.reason.as_deref().unwrap_or("manual: idle session cleanup");
    cleanup_idle_session_impl(
        &state,
        &headers,
        &session_key,
        reason,
        body.minimum_idle_minutes,
    )
    .await
}

fn now_unix_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(0)
}

pub fn selected_provider_resume_selector_for_provider<'a>(
    provider_name: Option<&str>,
    ids: &'a dispatched_sessions_db::ProviderSessionIds,
) -> Option<&'a str> {
    selected_provider_session(provider_name, ids, None)
}

pub async fn selected_provider_resume_selector_for_provider_recording_observation(
    pool: &sqlx::PgPool,
    provider_name: Option<&str>,
    ids: &dispatched_sessions_db::ProviderSessionIds,
) -> Option<String> {
    let selected =
        selected_provider_resume_selector_for_provider(provider_name, ids).map(str::to_string);
    record_raw_provider_transcript_len_watermark_if_observed(
        pool,
        &ids.resolved_session_key,
        provider_name,
        ids,
        None,
        RawProviderTranscriptObservationMode::AdvanceWatermark,
    )
    .await;
    selected
}

#[derive(Clone, Copy)]
enum RawProviderTranscriptObservationMode {
    AdvanceWatermark,
    GrowthFlagOnly,
}

async fn record_raw_provider_transcript_len_watermark_if_observed(
    pool: &sqlx::PgPool,
    session_key: &str,
    provider_name: Option<&str>,
    ids: &dispatched_sessions_db::ProviderSessionIds,
    claude_home: Option<&std::path::Path>,
    mode: RawProviderTranscriptObservationMode,
) {
    if !provider_is_claude(provider_name) {
        return;
    }
    let Some(cwd) = ids
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let Some(raw) = raw_provider_resume_selector(ids) else {
        return;
    };
    let Some(activity) = claude_selector_file_activity_sample(cwd, raw, claude_home) else {
        return;
    };
    if !activity.exists || activity.len == 0 {
        return;
    }
    let update_result = match mode {
        RawProviderTranscriptObservationMode::AdvanceWatermark => {
            dispatched_sessions_db::update_raw_provider_transcript_len_watermark_pg(
                pool,
                session_key,
                provider_name,
                raw,
                activity.len,
            )
            .await
        }
        RawProviderTranscriptObservationMode::GrowthFlagOnly => {
            dispatched_sessions_db::mark_raw_provider_transcript_growth_if_observed_pg(
                pool,
                session_key,
                provider_name,
                raw,
                activity.len,
            )
            .await
        }
    };
    if let Err(error) = update_result {
        tracing::warn!(
            session_key,
            provider = provider_name.unwrap_or(""),
            raw_provider_session_id = raw,
            observed_len = activity.len,
            error,
            mode = match mode {
                RawProviderTranscriptObservationMode::AdvanceWatermark => "advance_watermark",
                RawProviderTranscriptObservationMode::GrowthFlagOnly => "growth_flag_only",
            },
            "failed to record raw provider transcript length observation"
        );
    }
}

fn provider_resume_selector_is_effective_with_claude_home(
    provider_name: Option<&str>,
    ids: &dispatched_sessions_db::ProviderSessionIds,
    claude_home: Option<&std::path::Path>,
) -> bool {
    if !provider_is_claude(provider_name) {
        return selected_provider_session(provider_name, ids, claude_home).is_some();
    }

    let Some(selector) = selected_provider_resume_selector_with_claude_home(ids, claude_home)
    else {
        return false;
    };

    let Some(cwd) = ids
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };

    crate::services::claude_tui::transcript_tail::claude_transcript_path(
        std::path::Path::new(cwd),
        selector,
        claude_home,
    )
    .is_ok_and(|path| path.exists())
}

#[cfg(test)]
mod provider_resume_tests {
    use super::{provider_resume_selector_is_effective_with_claude_home, selected_provider_resume_selector_with_claude_home};
    use crate::db::dispatched_sessions::ProviderSessionIds;

    fn ids(
        claude_session_id: Option<&str>,
        raw_provider_session_id: Option<&str>,
        cwd: Option<&std::path::Path>,
        raw_provider_transcript_len_watermark: Option<i64>,
        raw_provider_transcript_growth_proven: bool,
    ) -> ProviderSessionIds {
        ProviderSessionIds {
            channel_id: None,
            discord_token_hash: None,
            instance_id: None,
            resolved_session_key: "test-session".to_string(),
            claude_session_id: claude_session_id.map(str::to_string),
            raw_provider_session_id: raw_provider_session_id.map(str::to_string),
            cwd: cwd.map(|path| path.display().to_string()),
            cache_entry_age_secs: Some(3_600),
            raw_provider_transcript_len_watermark,
            raw_provider_transcript_watermark_session_id: raw_provider_session_id
                .map(str::to_string),
            raw_provider_transcript_growth_proven,
        }
    }

    fn selector_observation_test_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    #[test]
    fn claude_selector_switches_to_raw_only_after_observed_growth() {
        let _selector_guard = selector_observation_test_lock();
        let cwd = tempfile::tempdir().expect("cwd tempdir");
        let claude_home = tempfile::tempdir().expect("claude home tempdir");
        let cached_session_id = uuid::Uuid::new_v4().to_string();
        let raw_session_id = uuid::Uuid::new_v4().to_string();
        let cached_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &cached_session_id,
            Some(claude_home.path()),
        )
        .expect("cached transcript path");
        let raw_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &raw_session_id,
            Some(claude_home.path()),
        )
        .expect("raw transcript path");
        std::fs::create_dir_all(cached_path.parent().expect("cached parent"))
            .expect("create cached parent");
        std::fs::create_dir_all(raw_path.parent().expect("raw parent")).expect("create raw parent");
        std::fs::write(&cached_path, b"cached\n").expect("write cached transcript");
        std::fs::write(&raw_path, b"raw\n").expect("write raw transcript");
        let now = std::time::SystemTime::now();
        filetime::set_file_mtime(
            &cached_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(700)),
        )
        .expect("set cached mtime");
        filetime::set_file_mtime(
            &raw_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(5)),
        )
        .expect("set raw mtime");
        let ids = ids(
            Some(&cached_session_id),
            Some(&raw_session_id),
            Some(cwd.path()),
            None,
            false,
        );

        assert_eq!(
            selected_provider_resume_selector_with_claude_home(&ids, Some(claude_home.path())),
            Some(cached_session_id.as_str()),
            "recent raw mtime alone is not growth evidence"
        );

        std::fs::write(&raw_path, b"raw\ngrown\n").expect("grow raw transcript");
        filetime::set_file_mtime(
            &raw_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(4)),
        )
        .expect("refresh raw mtime");

        assert_eq!(
            selected_provider_resume_selector_with_claude_home(&ids, Some(claude_home.path())),
            Some(raw_session_id.as_str()),
            "the second raw sample with a larger length is required before flipping"
        );
    }

    #[test]
    fn claude_selector_uses_raw_growth_from_persisted_watermark_after_restart() {
        let _selector_guard = selector_observation_test_lock();
        crate::services::session_selector_validity::tests::clear_selector_observations_for_tests();
        let cwd = tempfile::tempdir().expect("cwd tempdir");
        let claude_home = tempfile::tempdir().expect("claude home tempdir");
        let cached_session_id = uuid::Uuid::new_v4().to_string();
        let raw_session_id = uuid::Uuid::new_v4().to_string();
        let cached_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &cached_session_id,
            Some(claude_home.path()),
        )
        .expect("cached transcript path");
        let raw_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &raw_session_id,
            Some(claude_home.path()),
        )
        .expect("raw transcript path");
        std::fs::create_dir_all(cached_path.parent().expect("cached parent"))
            .expect("create cached parent");
        std::fs::create_dir_all(raw_path.parent().expect("raw parent")).expect("create raw parent");
        std::fs::write(&cached_path, b"cached\n").expect("write cached transcript");
        std::fs::write(&raw_path, b"raw\ngrown\n").expect("write raw transcript");
        let now = std::time::SystemTime::now();
        filetime::set_file_mtime(
            &cached_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(700)),
        )
        .expect("set cached mtime");
        filetime::set_file_mtime(
            &raw_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(5)),
        )
        .expect("set raw mtime");
        let ids = ids(
            Some(&cached_session_id),
            Some(&raw_session_id),
            Some(cwd.path()),
            Some(4),
            false,
        );

        assert_eq!(
            selected_provider_resume_selector_with_claude_home(&ids, Some(claude_home.path())),
            Some(raw_session_id.as_str()),
            "a persisted raw length watermark below the current length is durable growth evidence"
        );
    }

    #[test]
    fn claude_selector_keeps_cached_when_raw_len_equals_persisted_watermark() {
        let _selector_guard = selector_observation_test_lock();
        crate::services::session_selector_validity::tests::clear_selector_observations_for_tests();
        let cwd = tempfile::tempdir().expect("cwd tempdir");
        let claude_home = tempfile::tempdir().expect("claude home tempdir");
        let cached_session_id = uuid::Uuid::new_v4().to_string();
        let raw_session_id = uuid::Uuid::new_v4().to_string();
        let cached_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &cached_session_id,
            Some(claude_home.path()),
        )
        .expect("cached transcript path");
        let raw_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &raw_session_id,
            Some(claude_home.path()),
        )
        .expect("raw transcript path");
        std::fs::create_dir_all(cached_path.parent().expect("cached parent"))
            .expect("create cached parent");
        std::fs::create_dir_all(raw_path.parent().expect("raw parent")).expect("create raw parent");
        std::fs::write(&cached_path, b"cached\n").expect("write cached transcript");
        std::fs::write(&raw_path, b"raw\n").expect("write raw transcript");
        let raw_len = std::fs::metadata(&raw_path).expect("raw metadata").len() as i64;
        let now = std::time::SystemTime::now();
        filetime::set_file_mtime(
            &cached_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(700)),
        )
        .expect("set cached mtime");
        filetime::set_file_mtime(
            &raw_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(5)),
        )
        .expect("set raw mtime");
        let ids = ids(
            Some(&cached_session_id),
            Some(&raw_session_id),
            Some(cwd.path()),
            Some(raw_len),
            false,
        );

        assert_eq!(
            selected_provider_resume_selector_with_claude_home(&ids, Some(claude_home.path())),
            Some(cached_session_id.as_str()),
            "an equal persisted watermark means the raw transcript has not grown"
        );
    }

    #[test]
    fn claude_selector_ignores_raw_growth_evidence_for_different_raw_id() {
        let _selector_guard = selector_observation_test_lock();
        crate::services::session_selector_validity::tests::clear_selector_observations_for_tests();
        let cwd = tempfile::tempdir().expect("cwd tempdir");
        let claude_home = tempfile::tempdir().expect("claude home tempdir");
        let cached_session_id = uuid::Uuid::new_v4().to_string();
        let raw_session_id = uuid::Uuid::new_v4().to_string();
        let stale_watermark_session_id = uuid::Uuid::new_v4().to_string();
        let cached_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &cached_session_id,
            Some(claude_home.path()),
        )
        .expect("cached transcript path");
        let raw_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &raw_session_id,
            Some(claude_home.path()),
        )
        .expect("raw transcript path");
        std::fs::create_dir_all(cached_path.parent().expect("cached parent"))
            .expect("create cached parent");
        std::fs::create_dir_all(raw_path.parent().expect("raw parent")).expect("create raw parent");
        std::fs::write(&cached_path, b"cached\n").expect("write cached transcript");
        std::fs::write(&raw_path, b"raw\ngrown\n").expect("write raw transcript");
        let now = std::time::SystemTime::now();
        filetime::set_file_mtime(
            &cached_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(700)),
        )
        .expect("set cached mtime");
        filetime::set_file_mtime(
            &raw_path,
            filetime::FileTime::from_system_time(now - std::time::Duration::from_secs(5)),
        )
        .expect("set raw mtime");
        let mut ids = ids(
            Some(&cached_session_id),
            Some(&raw_session_id),
            Some(cwd.path()),
            Some(1),
            true,
        );
        ids.raw_provider_transcript_watermark_session_id = Some(stale_watermark_session_id);

        assert_eq!(
            selected_provider_resume_selector_with_claude_home(&ids, Some(claude_home.path())),
            Some(cached_session_id.as_str()),
            "watermark and sticky growth proof belong only to their recorded raw id"
        );
    }

    #[test]
    fn claude_resumable_requires_existing_transcript_for_selected_selector() {
        let _selector_guard = selector_observation_test_lock();
        let cwd = tempfile::tempdir().expect("cwd tempdir");
        let claude_home = tempfile::tempdir().expect("claude home tempdir");
        let session_id = uuid::Uuid::new_v4().to_string();
        let transcript_path = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            &session_id,
            Some(claude_home.path()),
        )
        .expect("transcript path");

        std::fs::create_dir_all(transcript_path.parent().expect("transcript parent"))
            .expect("create transcript parent");
        std::fs::write(&transcript_path, b"{}\n").expect("write transcript");

        let ids = ids(Some(&session_id), None, Some(cwd.path()), None, false);
        assert!(provider_resume_selector_is_effective_with_claude_home(
            Some("claude"),
            &ids,
            Some(claude_home.path()),
        ));
    }

    #[test]
    fn claude_resumable_rejects_missing_transcript_or_cwd() {
        let _selector_guard = selector_observation_test_lock();
        let cwd = tempfile::tempdir().expect("cwd tempdir");
        let claude_home = tempfile::tempdir().expect("claude home tempdir");
        let session_id = uuid::Uuid::new_v4().to_string();

        let missing_transcript = ids(Some(&session_id), None, Some(cwd.path()), None, false);
        assert!(!provider_resume_selector_is_effective_with_claude_home(
            Some("claude"),
            &missing_transcript,
            Some(claude_home.path()),
        ));

        let missing_cwd = ids(Some(&session_id), None, None, None, false);
        assert!(!provider_resume_selector_is_effective_with_claude_home(
            Some("claude"),
            &missing_cwd,
            Some(claude_home.path()),
        ));
    }

    #[test]
    fn non_claude_resumable_uses_existing_selector_presence_contract() {
        let codex_ids = ids(None, Some("codex-selector"), None, None, false);
        assert!(provider_resume_selector_is_effective_with_claude_home(
            Some("codex"),
            &codex_ids,
            None,
        ));

        let no_selector = ids(None, Some("   "), None, None, false);
        assert!(!provider_resume_selector_is_effective_with_claude_home(
            Some("codex"),
            &no_selector,
            None,
        ));
    }
}
