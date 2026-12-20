use poise::serenity_prelude::ChannelId;

use super::*;
use crate::services::agents::delegation::thread_worker::{
    Claim, WorkerStarted, claim, parent_provider,
};

pub(crate) struct Request<'a> {
    pub agent: &'a str,
    pub bindings: &'a AgentChannelBindings,
    pub parent_turn_id: Option<&'a str>,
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
        bindings,
        parent_turn_id,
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
    let mut runtime = ready_parent
        .open()
        .await
        .map_err(AgentHandoffError::turn_unavailable)?;
    let child = runtime.child_id();
    admission
        .bind_child(pool, child, parent_turn_id)
        .await
        .map_err(AgentHandoffError::turn_unavailable)?;
    if runtime.archived_or_locked
        || !runtime
            .start_allowed()
            .await
            .map_err(|_| AgentHandoffError::turn_unavailable("thread_worker_parent_unverified"))?
    {
        return Err(forbidden());
    }
    let mut metadata = admission.metadata.clone();
    metadata["discord_thread_id"] = child.to_string().into();
    metadata["provider"] = provider.as_str().into();
    let start = health::HttpStart::prepare(
        registry,
        child,
        &provider,
        Some(runtime),
        None,
        Some(crate::services::agents::delegation::thread_worker::SOURCE.into()),
        Some(metadata),
    )
    .await
    .map_err(worker_start_error)?;
    let evaluation = start.start(
            format!(
                "{prompt}\n\nReturn the result in this worker thread. Delegation cards report back; do not create another handoff. Keep the original request's approvals and scope."
            ),
        )
        .await
        .map_err(worker_start_error)?;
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

fn worker_start_error(error: HeadlessTurnStartError) -> AgentHandoffError {
    match error {
        HeadlessTurnStartError::Conflict(error) | HeadlessTurnStartError::InvalidTarget(error) => {
            AgentHandoffError::conflict(error)
        }
        HeadlessTurnStartError::Internal(error) => AgentHandoffError::turn_unavailable(error),
    }
}
