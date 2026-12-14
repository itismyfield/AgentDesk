//! Discord side of a delegation: the accept card with its `[상태]`/`[중단]` controls, and the
//! click handler. Decisions live in `services::agents::delegation`.

use poise::serenity_prelude as serenity;
use serde_json::Value;

use super::{Data, Error};
use crate::services::agents::delegation::{
    Actor, Click, DelegationControl, DelegationIncarnation, ExactStop, ForwardedExactStop,
    accept_content, click_reply, parse_click, stored_delegation, verified_accept_message,
};

pub(crate) async fn prepare_accept_card(
    pool: &sqlx::PgPool,
    (target, bot, origin, content): (&str, &str, Option<&str>, &str),
) -> Result<
    (
        crate::services::provider::ProviderKind,
        serenity::ChannelId,
        Vec<serenity::CreateActionRow>,
    ),
    (String, String),
> {
    let refused = || {
        (
            "409 Conflict".to_string(),
            "delegation acceptance route mismatch".to_string(),
        )
    };
    let origin = origin.ok_or_else(refused)?;
    let route = stored_delegation(pool, origin)
        .await
        .map_err(|_| {
            (
                "pre_post_unavailable".to_string(),
                "delegation route unavailable".to_string(),
            )
        })?
        .ok_or_else(refused)?;
    let delegation = route.delegation();
    let requester = delegation.origin.requester_channel;
    if target != format!("channel:{requester}")
        || bot != delegation.requester_provider.as_str()
        || accept_content(&route).as_deref() != Some(content)
    {
        return Err(refused());
    }
    let buttons = vec![
        serenity::CreateButton::new(Click::Status.custom_id(&delegation.origin))
            .label("상태")
            .style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(Click::Stop.custom_id(&delegation.origin))
            .label("중단")
            .style(serenity::ButtonStyle::Danger),
    ];
    Ok((
        delegation.requester_provider,
        serenity::ChannelId::new(requester),
        vec![serenity::CreateActionRow::Buttons(buttons)],
    ))
}

async fn authorized_route(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    pool: Option<&sqlx::PgPool>,
    origin: crate::services::agents::delegation::CardOrigin,
) -> Result<crate::services::agents::delegation::CallerRoute, String> {
    let channel = component.channel_id.get();
    let current_bot = ctx.cache.current_user().id.get();
    if component.message.author.id.get() != current_bot
        || component.application_id.get() != current_bot
        || component.message.channel_id.get() != channel
    {
        return Err("검증된 접수 카드가 아닙니다.".into());
    }
    let pool = pool.ok_or("위임 기록을 사용할 수 없습니다.")?;
    let origin = origin.resolve(Some(pool)).await?;
    let route = stored_delegation(pool, &origin.id())
        .await?
        .filter(|route| route.origin() == origin && origin.requester_channel == channel)
        .ok_or("검증된 위임 접수 기록이 없습니다.")?;
    if !verified_accept_message(pool, &route, channel, component.message.id.get()).await? {
        return Err("검증된 접수 카드가 아닙니다.".into());
    }
    Ok(route)
}

/// Answers a delegation card click privately; any other component goes to the next handler.
pub(super) async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    let delegation = parse_click(&component.data.custom_id);
    #[cfg(unix)]
    let connect = component.data.custom_id == super::subagent_card::CONNECT;
    #[cfg(not(unix))]
    let connect = false;
    if delegation.is_none() && !connect {
        return Ok(false);
    }
    let defer = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Defer(defer))
        .await?;
    let reply = if let Some((click, origin)) = delegation {
        let bot_owner = data.shared.settings.read().await.owner_user_id;
        let config = crate::config::snapshot();
        let actor = Actor::for_card_click(
            config.as_deref(),
            bot_owner,
            component.user.id.get(),
            component.channel_id,
        );
        if !actor.owns_channel() {
            "이 채널의 소유자만 위임 카드를 조작할 수 있습니다.".into()
        } else {
            match authorized_route(ctx, component, data.shared.pg_pool.as_ref(), origin).await {
                Ok(route) => {
                    let origin = route.origin();
                    match route.run {
                        Some(run) => {
                            click_reply(&Loopback, click, &origin, &actor, &run.execution).await
                        }
                        None => "검증된 위임 실행이 없습니다.".to_string(),
                    }
                }
                Err(error) => {
                    tracing::warn!(channel_id = component.channel_id.get(), %error, "delegation card verification refused");
                    "검증된 위임 접수 카드를 확인하지 못했습니다.".into()
                }
            }
        }
    } else {
        #[cfg(not(unix))]
        unreachable!("only delegation clicks are handled on this platform");
        #[cfg(unix)]
        super::subagent_card::connect(ctx, component).await
    };
    component
        .edit_response(ctx, serenity::EditInteractionResponse::new().content(reply))
        .await?;
    Ok(true)
}

pub(crate) async fn stop_exact(
    state: &crate::services::session_forwarding::ForwardCallerContext,
    registry: &crate::services::discord::health::HealthRegistry,
    headers: &axum::http::HeaderMap,
    (worker, input): (&str, ExactStop),
    forwarded: Option<DelegationIncarnation>,
) -> Result<Value, (axum::http::StatusCode, Value)> {
    use crate::services::agents::input_result::InputResult;
    use crate::services::session_forwarding as forwarding;
    use axum::http::StatusCode;
    let fail = |status, reason: &str| (status, serde_json::json!({"ok": false, "error": reason}));
    let unavailable = || {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "delegation_stop_unavailable",
        )
    };
    let stale = || fail(StatusCode::CONFLICT, "delegation_execution_changed");
    if worker.is_empty()
        || !worker
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        || input.origin_id.trim().is_empty()
        || input.origin_id.len() > crate::services::agents::input_result::MAX_ORIGIN_ID_LEN
    {
        return Err(fail(StatusCode::BAD_REQUEST, "delegation_stop_invalid"));
    }
    let pool = state.pg_pool.as_ref().ok_or_else(unavailable)?;
    let route = stored_delegation(pool, &input.origin_id)
        .await
        .map_err(|_| unavailable())?
        .filter(|route| route.is_worker(worker))
        .ok_or_else(stale)?;
    let run = route
        .run
        .as_ref()
        .filter(|run| run.execution == input.execution_id)
        .ok_or_else(stale)?;
    let local = state
        .cluster_instance_id
        .as_deref()
        .ok_or_else(unavailable)?;
    let incarnation = run.incarnation.as_ref();
    let owner = incarnation.map_or(run.owner.as_str(), |bound| bound.owner.as_str());
    if forwarded.is_some() != forwarding::is_forwarded_request(headers)
        || forwarded
            .as_ref()
            .is_some_and(|proof| Some(proof) != incarnation)
        || forwarding::enforce_receiver_fence(headers, Some(owner), Some(local)).is_err()
    {
        return Err(stale());
    }
    if route
        .committed_receipt(pool)
        .await
        .map_err(|_| unavailable())?
        .is_some()
    {
        return Err(stale());
    }
    if owner != local {
        let proof = incarnation.cloned().ok_or_else(stale)?;
        let forwarding::ForwardResolution::Forward(target) =
            forwarding::resolve_forward_target(state, Some(owner), pool).await
        else {
            return Err(unavailable());
        };
        let endpoint = format!("/api/agents/{worker}/turn/stop");
        let request =
            forwarding::trusted_request(state, &target, reqwest::Method::PATCH, &endpoint)
                .map_err(|(status, body)| (status, body.0))?
                .json(&ForwardedExactStop {
                    input: input.clone(),
                    incarnation: proof,
                });
        let (status, body) =
            forwarding::forward_json_response(request, "delegation-stop", &target).await;
        if status.is_success()
            && body.0["origin_id"].as_str() == Some(input.origin_id.as_str())
            && body.0["execution_id"].as_str() == Some(input.execution_id.as_str())
            && body.0["ok"] == true
        {
            return Ok(body.0);
        }
        return Err(fail(
            StatusCode::CONFLICT,
            "delegation_stop_remote_unconfirmed",
        ));
    }
    let current = route
        .input_result(pool)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(stale)?;
    let (status, mut answer) = match current {
        InputResult::Accepted { .. } if incarnation.is_none() && forwarded.is_none() => {
            if !registry
                .withdraw_delegated_input(&route)
                .await
                .map_err(|_| unavailable())?
            {
                return Err(stale());
            }
            (
                "withdrawal_requested",
                serde_json::json!({"settlement":"pending"}),
            )
        }
        InputResult::Running { .. } => {
            let proof = incarnation.ok_or_else(stale)?;
            let answer = registry
                .stop_delegated_active((pool, worker), &route, proof)
                .await
                .ok_or_else(stale)?;
            if !matches!(
                answer["intent"].as_str(),
                Some("recorded" | "already_recorded")
            ) {
                return Err(fail(StatusCode::CONFLICT, "delegation_stop_not_admitted"));
            }
            ("stopping", answer)
        }
        _ => return Err(stale()),
    };
    answer["ok"] = Value::Bool(true);
    answer["status"] = Value::String(status.into());
    answer["queue_preserved"] = Value::Bool(true);
    answer["origin_id"] = Value::String(input.origin_id);
    answer["execution_id"] = Value::String(input.execution_id);
    Ok(answer)
}

struct Loopback;

#[async_trait::async_trait]
impl DelegationControl for Loopback {
    async fn input_result(&self, agent_id: &str, origin_id: &str) -> Result<Value, String> {
        super::internal_api::get_input_result(agent_id, origin_id).await
    }

    async fn stop(&self, agent: &str, origin: &str, execution: &str) -> Result<Value, String> {
        super::internal_api::stop_delegated_turn(agent, origin, execution).await
    }
}
