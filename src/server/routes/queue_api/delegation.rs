use super::super::respond::fail;
use super::*;
use crate::services::agents::{delegation::VerifiedTarget, input_result::InputResult};
use std::future::Future;

#[derive(Deserialize)]
pub(super) struct Scope {
    delegation_origin_id: String,
    pub(super) requester_agent_id: Option<String>,
    expected_execution_id: Option<String>,
    #[serde(default)]
    pub(super) force: bool,
}

pub(super) fn parse(raw: &[u8]) -> AppResult<Option<Scope>> {
    let fields = [
        "delegation_origin_id",
        "requester_agent_id",
        "expected_execution_id",
    ];
    let Ok(serde_json::Value::Object(value)) = serde_json::from_slice(raw) else {
        if fields
            .iter()
            .any(|f| raw.windows(f.len()).any(|w| w == f.as_bytes()))
        {
            return Err(AppError::bad_request("invalid_delegation_fence"));
        }
        return Ok(None);
    };
    if !fields.iter().any(|field| value.get(*field).is_some()) {
        return Ok(None);
    }
    if fields.iter().any(|field| {
        value
            .get(*field)
            .is_some_and(|v| !v.as_str().is_some_and(|s| !s.trim().is_empty()))
    }) {
        return Err(AppError::bad_request("invalid_delegation_fence"));
    }
    let scope: Scope = serde_json::from_slice(raw)
        .map_err(|_| AppError::bad_request("invalid_delegation_fence"))?;
    if scope.delegation_origin_id.len() > crate::services::agents::input_result::MAX_ORIGIN_ID_LEN {
        return Err(AppError::bad_request("origin_id_too_long"));
    }
    Ok(Some(scope))
}

pub(super) async fn cancel(state: &AppState, channel: &str, scope: Scope) -> AppResult<Reply> {
    let uncertain = || AppError::conflict("stop_unconfirmed");
    let pool = state.pg_pool_ref().ok_or_else(uncertain)?;
    let Some(target) = VerifiedTarget::load(pool, &scope.delegation_origin_id)
        .await
        .map_err(|_| uncertain())?
    else {
        return Ok(fail(StatusCode::FORBIDDEN, "delegation_not_owned"));
    };
    if let Some(requester) = scope.requester_agent_id.as_deref()
        && !target
            .owned_by(pool, requester)
            .await
            .map_err(|_| uncertain())?
    {
        return Ok(fail(StatusCode::FORBIDDEN, "delegation_not_owned"));
    }
    if channel.parse::<u64>().ok() != Some(target.channel) {
        return Err(AppError::conflict("execution_mismatch"));
    }
    cancel_verified(
        channel,
        target.channel,
        scope.expected_execution_id.as_deref(),
        || async { target.state(pool).await.map_err(|_| uncertain()) },
        || async {
            let registry = state.health_registry.as_ref().ok_or_else(uncertain)?;
            registry
                .cancel_waiting_by_origin(
                    poise::serenity_prelude::ChannelId::new(target.channel),
                    None,
                    &target.proof,
                    None,
                )
                .await
                .map_err(|_| uncertain())
        },
        |execution_id| async move {
            state
                .queue_service()
                .cancel_turn_for_execution(state.health_registry.as_ref(), channel, &execution_id)
                .await
        },
    )
    .await
}

pub(super) async fn cancel_verified<L, Q, S>(
    channel: &str,
    destination: u64,
    expected: Option<&str>,
    mut lookup: impl FnMut() -> L,
    cancel_waiting: impl FnOnce() -> Q,
    stop: impl FnOnce(String) -> S,
) -> AppResult<Reply>
where
    L: Future<Output = AppResult<Option<InputResult>>>,
    Q: Future<Output = AppResult<bool>>,
    S: Future<Output = AppResult<serde_json::Value>>,
{
    let mut found = lookup().await?;
    if matches!(found, Some(InputResult::Accepted { channel_id }) if channel_id == destination)
        && expected.is_none()
    {
        if cancel_waiting().await? {
            return Ok(ok(
                json!({"ok":true, "status":"cancelled", "channel_id":channel}),
            ));
        }
        found = lookup().await?;
    }
    match found {
        Some(InputResult::Terminal(receipt)) => Ok(ok(
            json!({"ok":true,"status":"already_terminal","terminal":receipt.terminal_outcome}),
        )),
        Some(InputResult::Running {
            channel_id,
            execution_id,
        }) if channel_id == destination => {
            if expected.is_some_and(|id| id != execution_id) {
                return Err(AppError::conflict("execution_mismatch"));
            }
            let answer = stop(execution_id).await?;
            if answer["turn_status"] == "refused" {
                return Ok(fail(StatusCode::CONFLICT, "stop_refused"));
            }
            Ok(ok(answer))
        }
        _ => Err(AppError::conflict("stop_unconfirmed")),
    }
}

pub(in crate::server::routes) async fn before_replacement(
    state: &AppState,
    pool: &sqlx::PgPool,
    requester: &str,
    previous: &str,
    stop: bool,
) -> Result<(), Reply> {
    use crate::services::message_outbox::{
        LIFECYCLE_NOTIFIER_SOURCE, OutboxMessage, enqueue_outbox_pg_with_exact_origin,
    };
    let pending = || fail(StatusCode::CONFLICT, "previous_worker_not_stopped");
    let denied = || fail(StatusCode::FORBIDDEN, "delegation_not_owned");
    let target = VerifiedTarget::load(pool, previous)
        .await
        .map_err(|_| pending())?
        .ok_or_else(denied)?;
    if !target
        .owned_by(pool, requester.trim())
        .await
        .map_err(|_| pending())?
    {
        return Err(denied());
    }
    let mut current = target.state(pool).await;
    if stop
        && let Ok(Some(found)) = &current
        && !matches!(found, InputResult::Terminal(_))
    {
        let execution = match found {
            InputResult::Running { execution_id, .. } => Some(execution_id.clone()),
            _ => None,
        };
        let scope = Scope {
            delegation_origin_id: previous.into(),
            requester_agent_id: Some(requester.trim().into()),
            expected_execution_id: execution,
            force: false,
        };
        if cancel(state, &target.channel.to_string(), scope)
            .await
            .is_ok()
        {
            current = target.state(pool).await;
        }
    }
    if matches!(current, Ok(Some(InputResult::Terminal(_)))) {
        return Ok(());
    }
    let channel = format!("channel:{}", target.origin.requester_channel);
    let dedupe = format!("delegation-replace-held:{}", target.proof);
    let message = OutboxMessage {
        target: &channel,
        content: "이전 위임의 종료를 확인하지 못해 새 위임을 시작하지 않았습니다.",
        bot: "notify",
        source: LIFECYCLE_NOTIFIER_SOURCE,
        reason_code: Some("delegation.replace_held"),
        session_key: Some(previous),
    };
    enqueue_outbox_pg_with_exact_origin(pool, message, &dedupe, None, None, None, None)
        .await
        .map_err(|_| {
            fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "delegation_notice_unavailable",
            )
        })?;
    Err(pending())
}
