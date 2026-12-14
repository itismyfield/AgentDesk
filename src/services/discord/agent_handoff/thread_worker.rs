use poise::serenity_prelude::ChannelId;

use super::*;
use crate::services::agents::delegation::thread_worker::{
    Claim, WorkerStarted, claim, parent_provider,
};

pub(crate) struct Request<'a> {
    pub agent: &'a str,
    pub parent: ChannelId,
    pub origin_id: &'a str,
    pub prompt: &'a str,
    pub channel_kind: Option<AgentHandoffChannelKind>,
}

fn provider_and_kind(
    provider: ProviderKind,
    requested: Option<AgentHandoffChannelKind>,
) -> Result<(ProviderKind, AgentHandoffChannelKind), AgentHandoffError> {
    let kind = match &provider {
        ProviderKind::Claude | ProviderKind::Antigravity => AgentHandoffChannelKind::Cc,
        ProviderKind::Codex => AgentHandoffChannelKind::Cdx,
        ProviderKind::Unsupported(_) => {
            return Err(AgentHandoffError::upstream(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"ok": false, "error": "thread_worker_provider_unsupported"}),
            ));
        }
    };
    if requested.is_some_and(|requested| requested != kind) {
        return Err(AgentHandoffError::bad_request(
            "thread_worker_provider_mismatch",
        ));
    }
    Ok((provider, kind))
}

pub(crate) async fn run(
    registry: &HealthRegistry,
    pool: &PgPool,
    request: Request<'_>,
) -> Result<Value, AgentHandoffError> {
    let Request {
        agent,
        parent,
        origin_id,
        prompt,
        channel_kind,
    } = request;
    let forbidden = || {
        AgentHandoffError::upstream(
            StatusCode::FORBIDDEN,
            json!({"ok": false, "error": "thread_worker_parent_forbidden"}),
        )
    };
    let config = crate::config::snapshot().ok_or_else(forbidden)?;
    let (provider, kind) = provider_and_kind(
        parent_provider(&config, parent, agent).ok_or_else(forbidden)?,
        channel_kind,
    )?;
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, agent)
        .await
        .map_err(|error| AgentHandoffError::internal(format!("query agent channels: {error}")))?
        .ok_or_else(forbidden)?;
    let registered = bindings.provider_for_channel(|channel| {
        crate::config::resolve_channel_alias(channel).or_else(|| channel.trim().parse().ok())
            == Some(parent.get())
    });
    let role = super::super::settings::resolve_role_binding(parent, None);
    if registered.as_ref() != Some(&provider)
        || !role.is_some_and(|role| {
            role.role_id == agent
                && role
                    .provider
                    .as_ref()
                    .is_none_or(|expected| expected == &provider)
        })
    {
        return Err(forbidden());
    }
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(AgentHandoffError::bad_request("prompt is required"));
    }
    let ready_parent =
        health::ThreadTurnRuntime::prepare_worker_parent(registry, parent, &provider)
            .await
            .map_err(AgentHandoffError::turn_unavailable)?;
    let admission = match claim(pool, agent, (parent, &provider), origin_id, prompt).await {
        Ok(Claim::Fresh(admission)) => admission,
        Ok(Claim::Replay(Some(started))) => return Ok(response(agent, kind, origin_id, started)),
        Ok(Claim::Replay(None)) => {
            return Err(AgentHandoffError::upstream(
                StatusCode::CONFLICT,
                json!({"ok": false, "error": "thread_worker_start_unconfirmed", "origin_id": origin_id}),
            ));
        }
        Err((status, error)) => {
            return Err(AgentHandoffError::upstream(
                StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                json!({"ok": false, "error": error}),
            ));
        }
    };
    let runtime = ready_parent
        .open()
        .await
        .map_err(AgentHandoffError::turn_unavailable)?;
    let child = runtime.child_id();
    admission
        .bind_child(pool, child)
        .await
        .map_err(AgentHandoffError::turn_unavailable)?;
    let evaluation = runtime
        .start_new_worker(
            format!(
                "{prompt}\n\nReturn the result in this worker thread. Delegation cards report back; do not create another handoff. Keep the original request's approvals and scope."
            ),
            admission.metadata.clone(),
        )
        .await
        .map_err(|error| match error {
            HeadlessTurnStartError::Conflict(error) | HeadlessTurnStartError::InvalidTarget(error) => {
                AgentHandoffError::conflict(error)
            }
            HeadlessTurnStartError::Internal(error) => AgentHandoffError::turn_unavailable(error),
        })?;
    let started = WorkerStarted {
        channel: child.get(),
        turn_id: evaluation.turn_id,
        status: evaluation.status.as_str().to_owned(),
    };
    if let Err(error) = admission.store_started(pool, &started).await {
        tracing::warn!(channel_id = child.get(), %error, "worker handoff start response not saved");
    }
    let mut value = response(agent, kind, origin_id, started);
    value["accept_card"] = match super::super::delegation_card::post_accept_card(
        registry,
        &admission.delegation,
        child.get(),
    )
    .await
    {
        Ok(message) => json!({"message_id": message.to_string()}),
        Err(error) => json!({"error": error}),
    };
    Ok(value)
}

fn response(
    agent: &str,
    kind: AgentHandoffChannelKind,
    origin: &str,
    started: WorkerStarted,
) -> Value {
    json!({
        "ok": true, "to_agent_id": agent, "channel_id": started.channel.to_string(),
        "channel_kind": kind.as_str(), "turn_id": started.turn_id, "status": started.status,
        "origin_id": origin,
    })
}
