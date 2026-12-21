use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, HookSessionUpsertError, SessionIdentityKind,
};
use crate::domain::session_identity::SessionIdentity;

async fn hook_session_pg<R>(
    state: &AppState<R>,
    pool: &sqlx::PgPool,
    body: HookSessionBody,
    expected_terminal_nonce: Option<&str>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let thread_channel_id = normalize_thread_channel_id(body.thread_channel_id.as_deref())
        .or_else(|| {
            body.name
                .as_deref()
                .and_then(parse_thread_channel_name)
                .map(|(_, tid)| tid.to_string())
        })
        .or_else(|| parse_thread_channel_id_from_session_key(&body.session_key));

    let evidence = SessionAgentEvidence {
        session_key: Some(&body.session_key),
        session_name: body.name.as_deref(),
        thread_channel_id: thread_channel_id.as_deref(),
        dispatch_id: body.dispatch_id.as_deref(),
        channel_id: body.channel_id.as_deref(),
        parent_channel_id: body.parent_channel_id.as_deref(),
        ..Default::default()
    };
    let agent_id = resolve_session_agent_pg(pool, evidence).await;

    let status = normalize_incoming_session_status(body.status.as_deref());
    let provider = body.provider.as_deref().unwrap_or("claude");
    // `None` here means "metadata-only hook" — the upsert must preserve the
    // existing `sessions.tokens` (#2045 follow-up: `save_provider_session_id`
    // and similar callers used to zero this column on every metadata update).
    let tokens = body.tokens.map(|t| t as i64);
    let reported_dispatch_id = body
        .dispatch_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let turn_start_nonce = body
        .turn_start_nonce
        .as_deref()
        .filter(|value| !value.is_empty());
    let dispatched_origin = body.dispatched_origin.unwrap_or(false);
    let instance_id = body
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or(state.cluster_instance_id.as_deref());
    let claude_session_id = body.claude_session_id.as_deref().filter(|s| !s.is_empty());
    let raw_provider_session_id = body.session_id.as_deref().filter(|s| !s.is_empty());
    let identity = parse_hook_identity(
        &body.session_key,
        provider,
        body.identity_kind.as_deref(),
        body.discord_token_hash.as_deref(),
        body.channel_id.as_deref(),
    )
    .map_err(|error| {
        AppError::bad_request(format!("invalid canonical session identity: {error:?}"))
    })?;

    // #2045 Finding 7 (P2): the upsert helper now reports whether the row
    // was inserted in this transaction (`xmax = 0` RETURNING). The earlier
    // pattern of "SELECT exists, then upsert" raced under cluster hand-off
    // and could broadcast `dispatched_session_new` twice for the same
    // session_key — once per concurrent webhook.
    let params = dispatched_sessions_db::HookSessionUpsert {
        session_key: &body.session_key,
        instance_id,
        agent_id: agent_id.as_deref(),
        provider,
        status,
        session_info: body.session_info.as_deref(),
        model: body.model.as_deref(),
        tokens,
        cwd: body.cwd.as_deref(),
        active_dispatch_id: reported_dispatch_id,
        thread_channel_id: thread_channel_id.as_deref(),
        // #3207 (part 2) P0: persist the unique channel id so worktree reuse
        // can require an exact channel match. Prefer the explicit channel id
        // from the hook body; fall back to the resolved thread channel id so
        // thread sessions (which set `thread_channel_id` but may omit
        // `channel_id`) still scope correctly.
        channel_id: body
            .channel_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or(thread_channel_id.as_deref()),
        claude_session_id,
        raw_provider_session_id,
        turn_start_nonce,
        dispatched_origin,
    };
    let result = match expected_terminal_nonce {
        Some(nonce) => {
            crate::db::dispatched_session_canonical_identity::upsert_hook_session_terminal_pg(
                pool, params, identity, nonce,
            )
            .await
        }
        None => {
            crate::db::dispatched_session_canonical_identity::upsert_hook_session_with_identity_pg(
                pool, params, identity,
            )
            .await
        }
    };

    match result {
        Ok(outcome) if outcome.stale_dispatch => Ok((StatusCode::OK, Json(json!({"ok": true})))),
        Ok(outcome) => {
            let is_new_session = outcome.inserted;
            let resolved_session_key = outcome.session_key;
            match dispatched_sessions_db::load_session_event_payload_pg(pool, &resolved_session_key)
                .await
            {
                Ok(Some(payload)) => {
                    if is_new_session {
                        crate::eventbus::emit_event(
                            &state.broadcast_tx,
                            "dispatched_session_new",
                            payload,
                        );
                    } else {
                        crate::eventbus::emit_batched_event(
                            &state.batch_buffer,
                            "dispatched_session_update",
                            &resolved_session_key,
                            payload,
                        );
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    "[dispatched-sessions] hook_session_pg: failed to load session payload for {}: {}",
                    body.session_key,
                    error
                ),
            }

            if let Some(aid) = agent_id.as_deref() {
                match dispatched_sessions_db::load_agent_status_payload_pg(
                    pool,
                    aid,
                    &resolved_session_key,
                )
                .await
                {
                    Ok(Some(agent)) => {
                        crate::eventbus::emit_batched_event(
                            &state.batch_buffer,
                            "agent_status",
                            aid,
                            agent,
                        );
                    }
                    Ok(None) => {}
                    Err(error) => tracing::warn!(
                        "[dispatched-sessions] hook_session_pg: failed to load agent payload for {} / {}: {}",
                        aid,
                        body.session_key,
                        error
                    ),
                }
            }

            Ok((StatusCode::OK, Json(json!({"ok": true}))))
        }
        Err(error) => {
            if let Some(kind) = error.conflict_kind() {
                let channel_id = body
                    .channel_id
                    .as_deref()
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(0);
                crate::services::observability::metrics::record_session_identity_conflict(
                    channel_id, provider, kind,
                );
                tracing::warn!(
                    conflict_kind = kind.as_str(),
                    provider,
                    channel_id,
                    "canonical session identity write rejected"
                );
            }
            Err(hook_session_upsert_error_to_app_error(error))
        }
    }
}

/// DB upsert 오류를 HTTP 응답 오류로 옮긴다. 충돌은 409, 저장 오류는 Database code의 500이다.
fn hook_session_upsert_error_to_app_error(error: HookSessionUpsertError) -> AppError {
    match error {
        HookSessionUpsertError::Conflict(conflict) => AppError::conflict(conflict.into_message()),
        HookSessionUpsertError::Database(error) => AppError::database(error),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct HookSessionQuery {
    pub expected_turn_nonce: Option<String>,
}

pub async fn hook_session_with_query<R>(
    State(state): State<AppState<R>>,
    Query(query): Query<HookSessionQuery>,
    Json(body): Json<HookSessionBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let pool = state.database_pool()?;
    hook_session_pg(&state, pool, body, query.expected_turn_nonce.as_deref()).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HookIdentityError {
    Partial,
    InvalidKind,
    InvalidTokenHash,
    InvalidChannelId,
    LocatorMismatch,
}

fn parse_hook_identity<'a>(
    session_key: &str,
    provider: &str,
    identity_kind: Option<&'a str>,
    discord_token_hash: Option<&'a str>,
    channel_id: Option<&'a str>,
) -> Result<Option<CanonicalSessionIdentity<'a>>, HookIdentityError> {
    let identity_fields = [identity_kind.is_some(), discord_token_hash.is_some()];
    if identity_fields.iter().all(|value| !value) {
        return Ok(None);
    }
    if !identity_fields.iter().all(|value| *value) || channel_id.is_none() {
        return Err(HookIdentityError::Partial);
    }

    let kind = SessionIdentityKind::parse(identity_kind.unwrap_or_default())
        .ok_or(HookIdentityError::InvalidKind)?;
    let discord_token_hash = discord_token_hash
        .map(str::trim)
        .filter(|value| valid_discord_token_hash(value))
        .ok_or(HookIdentityError::InvalidTokenHash)?;
    let channel_id = channel_id
        .map(str::trim)
        .filter(|value| valid_channel_id(value))
        .ok_or(HookIdentityError::InvalidChannelId)?;

    let locator = SessionIdentity::parse(session_key).ok_or(HookIdentityError::LocatorMismatch)?;
    if locator.provider_from_key.as_deref() != Some(provider)
        || locator.token_hash.as_deref() != Some(discord_token_hash)
    {
        return Err(HookIdentityError::LocatorMismatch);
    }

    Ok(Some(CanonicalSessionIdentity {
        kind,
        discord_token_hash,
        channel_id,
    }))
}

fn valid_discord_token_hash(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("discord_") else {
        return false;
    };
    hex.len() == 16
        && hex
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_channel_id(value: &str) -> bool {
    value.parse::<u64>().is_ok_and(|id| id != 0)
}

#[cfg(test)]
mod tests {
    use super::{
        HookIdentityError, HookSessionUpsertError, SessionIdentityKind,
        hook_session_upsert_error_to_app_error, parse_hook_identity,
    };
    use crate::db::dispatched_session_canonical_identity::SessionIdentityConflictKind;
    use crate::error::ErrorCode;
    use axum::http::StatusCode;

    #[test]
    fn canonical_identity_conflict_is_http_409_ready() {
        let error = hook_session_upsert_error_to_app_error(HookSessionUpsertError::test_conflict(
            SessionIdentityConflictKind::AmbiguousCanonical,
            "ambiguous canonical identity",
        ));
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert_eq!(error.code(), ErrorCode::Conflict);
        assert_eq!(error.to_string(), "ambiguous canonical identity");
        assert!(error.context().is_empty());
    }

    #[test]
    fn hook_session_database_error_is_http_500_with_database_code() {
        let error = hook_session_upsert_error_to_app_error(HookSessionUpsertError::Database(
            "pool closed".to_string(),
        ));
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(error.code(), ErrorCode::Database);
        assert_eq!(error.to_string(), "pool closed");
        assert!(error.context().is_empty());
    }

    const KEY: &str = "claude/discord_0123456789abcdef/host:AgentDesk-claude-sanitized-channel";

    #[test]
    fn mixed_version_body_without_identity_remains_legacy_compatible() {
        assert!(
            parse_hook_identity(KEY, "claude", None, None, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn partial_identity_fails_closed() {
        assert_eq!(
            parse_hook_identity(
                KEY,
                "claude",
                Some("discord_channel"),
                Some("discord_0123456789abcdef"),
                None,
            ),
            Err(HookIdentityError::Partial)
        );
    }

    #[test]
    fn provider_and_token_namespace_must_match_locator() {
        assert_eq!(
            parse_hook_identity(
                KEY,
                "codex",
                Some("discord_channel"),
                Some("discord_0123456789abcdef"),
                Some("123"),
            ),
            Err(HookIdentityError::LocatorMismatch)
        );
    }

    #[test]
    fn ordinary_channel_and_thread_use_the_exact_supplied_snowflake() {
        let ordinary = parse_hook_identity(
            KEY,
            "claude",
            Some("discord_channel"),
            Some("discord_0123456789abcdef"),
            Some("111"),
        )
        .unwrap()
        .unwrap();
        let thread = parse_hook_identity(
            KEY,
            "claude",
            Some("discord_channel"),
            Some("discord_0123456789abcdef"),
            Some("222"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(ordinary.channel_id, "111");
        assert_eq!(thread.channel_id, "222");
        assert_ne!(ordinary.channel_id, thread.channel_id);
    }

    #[test]
    fn scheduled_snapshot_kind_is_explicit_and_distinct() {
        let identity = parse_hook_identity(
            KEY,
            "claude",
            Some("scheduled_snapshot"),
            Some("discord_0123456789abcdef"),
            Some("111"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(identity.kind, SessionIdentityKind::ScheduledSnapshot);
    }

    #[test]
    fn malformed_hash_and_channel_are_rejected() {
        assert_eq!(
            parse_hook_identity(
                KEY,
                "claude",
                Some("discord_channel"),
                Some("raw-token"),
                Some("111"),
            ),
            Err(HookIdentityError::InvalidTokenHash)
        );
        assert_eq!(
            parse_hook_identity(
                KEY,
                "claude",
                Some("discord_channel"),
                Some("discord_0123456789abcdef"),
                Some("parent/thread"),
            ),
            Err(HookIdentityError::InvalidChannelId)
        );
    }
}
