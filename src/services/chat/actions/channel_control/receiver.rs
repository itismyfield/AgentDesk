use super::{ChannelClearBody, Reply};
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::{
    actions::{
        control::IdleClear,
        move_node::{cancel_here, verify_family},
        session_owner::remote_clear_owner,
        stop::run_slash_stop,
    },
    queue::input_owner::ingress,
    settings::author_authorized,
    status::{ChannelClearError, HealthRegistry},
};
use crate::services::turn_orchestrator::native_settlement::{IdleBlock, IdleFailure};
use serde_json::json;
use uuid::Uuid;

pub async fn receive(
    registry: &HealthRegistry,
    channel: ChannelId,
    body: &ChannelClearBody,
    actor: &str,
    operation: Option<Uuid>,
    local: Option<&str>,
    bot: Option<&str>,
) -> Reply {
    let provider = body.provider.as_deref();
    if body.cancel.is_some() != (body.reason == "/node cancel")
        || body.cancel.is_some() && (operation.is_none() || body.idle_family.is_none())
    {
        return Reply::error(409, "invalid_request");
    }
    if body.reason.trim() == super::LOGIN_CHECK {
        let Some(kind) = provider.and_then(ProviderKind::from_str) else {
            return Reply::error(400, "invalid_request");
        };
        if !body.login_check() || operation.is_none() || local.is_none() {
            return Reply::error(409, "invalid_request");
        }
        let workers = registry.all_shared_for_provider(&kind).await;
        if !workers
            .iter()
            .any(|w| bot.is_none_or(|token| token == w.token_hash))
        {
            return Reply::error(503, "not_ready");
        }
        let logged_in = super::local_login(kind, channel).await;
        return Reply(200, json!({ "logged_in": logged_in }), None);
    }
    if body.reason.trim() == "/stop" {
        let (Some(user), Some(kind), None, None, Some(_)) = (
            body.discord_actor,
            provider.and_then(ProviderKind::from_str),
            &body.idle_family,
            operation,
            local,
        ) else {
            return Reply::error(409, "invalid_request");
        };
        let mut checked = Ok(());
        for worker in registry.all_shared_for_provider(&kind).await {
            if bot.is_none_or(|token| token == worker.token_hash)
                && let Some(io) = worker.turn_io(channel)
            {
                checked = ingress::command_thread(&io, channel).await;
                if checked.is_ok() {
                    break;
                }
            }
        }
        if checked.is_err() {
            return Reply::error(409, "unresolved");
        }
        let Some(shared) = registry
            .shared_for_provider_on_channel(&kind, channel)
            .await
        else {
            return Reply::error(503, "not_ready");
        };
        if shared.provider != kind
            || bot.is_some_and(|token| token != shared.token_hash)
            || !author_authorized(&shared, user.get()).await
        {
            return Reply::error(403, "owner");
        }
        if bot.is_none() {
            let Some(pool) = &shared.pg_pool else {
                return Reply::error(503, "not_ready");
            };
            if !matches!(
                remote_clear_owner(&shared, pool, &kind, channel).await,
                Ok(None)
            ) {
                return Reply::error(409, "owner");
            }
        }
        let stop = run_slash_stop(&shared, &kind, channel, user.get()).await;
        return Reply(200, stop.finish_wire(&shared, &kind, channel).await, None);
    }
    if let Some(ids) = &body.idle_family {
        let invalid = || Reply::error(409, "unverified idle clear");
        if ids.first() != Some(&channel.get()) || body.discord_actor.is_some() {
            return invalid();
        }
        let (Ok((io, shared)), Some(local)) =
            (registry.channel_runtime(channel, provider).await, local)
        else {
            return Reply::error(503, "health registry unavailable in this runtime");
        };
        if bot.is_some_and(|token| token != shared.token_hash) {
            return Reply::error(409, "owner");
        }
        let runtime = IdleClear(&io, &shared);
        if let Some((revision, input)) = &body.cancel {
            if input.source != local || ids.len() != 1 || provider != Some(shared.provider.as_str())
            {
                return invalid();
            }
            return match cancel_here(runtime, channel.get(), *revision, input).await {
                Ok(()) => Reply(200, json!({"cancelled": input.message}), None),
                Err(error) => error
                    .downcast::<IdleBlock>()
                    .map_or_else(|_| invalid(), |at| Reply(409, json!(at), None)),
            };
        }
        let targets = match verify_family(runtime, ids, local).await {
            Ok(targets) => targets,
            Err(error) => {
                return error
                    .downcast::<IdleBlock>()
                    .map_or_else(|_| invalid(), |at| Reply(409, json!(at), None));
            }
        };
        let deliveries = targets.delivery_header();
        let result = targets
            .forwarded(runtime, actor, operation)
            .await
            .map_err(|e| IdleFailure::Blocked(e.at(channel.get())));
        return Reply(200, json!(result), result.is_ok().then_some(deliveries));
    }
    let reason = body.reason.trim().to_owned();
    let (actor, forwarded) = match (body.discord_actor, reason.as_str()) {
        (Some(user), "!clear") => (user.to_string(), Some("!clear")),
        (Some(user), "/clear") => (user.to_string(), Some("/clear")),
        (Some(_), _) => return Reply::error(400, "invalid clear command"),
        (None, _) => (actor.to_owned(), None),
    };
    let outcome = match registry
        .clear_channel(channel, provider, &actor, reason, forwarded, bot)
        .await
    {
        Ok(outcome) => outcome,
        Err(ChannelClearError::ProviderUnknown) => {
            return Reply::error(
                400,
                "channel has no provider binding; name one with provider",
            );
        }
        Err(ChannelClearError::Runtime(error)) => return Reply::error(503, &error),
    };
    let status = match (outcome.refused, outcome.cleared) {
        (true, _) => 409,
        (false, false) => 500,
        (false, true) => 200,
    };
    let mut body = json!(outcome);
    body["channel_id"] = json!(channel.to_string());
    Reply(status, body, None)
}

#[cfg(any(windows, test, feature = "test-support"))]
pub async fn consume(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    local: &str,
    bot: &str,
    provider: &str,
) -> anyhow::Result<()> {
    use super::{CHANNEL_CONTROL, Phase, Row, Setting, shared_config};
    for (key, raw) in shared_config::pending_controls(pool, local, bot, provider).await? {
        let mut row: Row = serde_json::from_str(&raw)?;
        let setting = Setting(CHANNEL_CONTROL, &key);
        row.phase = Phase::Claimed(Uuid::new_v4());
        let claim = row.encode();
        let acquired = match setting.exchange(pool, &raw, &claim).await {
            Ok(changed) => changed,
            Err(_) => setting.read(pool).await?.as_deref() == Some(claim.as_str()),
        };
        if !acquired {
            continue;
        }
        let req = &row.request;
        let actor = format!("api:{}", req.source);
        let bot = Some(req.bot.as_str());
        let reply = match req.check(pool, &key, provider).await {
            Err(reason) => Reply::error(409, reason),
            Ok(()) => {
                use crate::db::session_transcripts::{at_clear_request, clear_request_floor};
                let floor =
                    super::discord_event(&req.body, &key).unwrap_or_else(clear_request_floor);
                at_clear_request(
                    floor,
                    receive(
                        registry,
                        req.channel,
                        &req.body,
                        &actor,
                        req.operation,
                        Some(local),
                        bot,
                    ),
                )
                .await
            }
        };
        let Reply(status, body, _) = &reply;
        tracing::info!(%key,channel=%req.channel,status,reason=?body.get("error"),"channel control completed");
        row.phase = Phase::Finished(reply);
        setting.exchange(pool, &claim, &row.encode()).await?;
    }
    Ok(())
}
