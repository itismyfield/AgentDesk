use super::{
    AgentHandoffError, AgentHandoffResponse, HealthRegistry, ReplyRoute, available_channel_kinds,
    build_agent_handoff_content, channel_for_kind, map_send_failure, parse_health_status_code,
    resolve_reply_route,
};
use crate::domain::agent_handoff::AgentHandoffChannelKind;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::announce_audit::AnnounceActor;
use crate::services::discord::outbound::send_gate::{
    ManualOutboundOptions, send_message_with_backends_and_delivery_options,
};
use serde_json::{Value, json};
use sqlx::PgPool;

pub(crate) struct AgentAnnounceRequest<'a> {
    pub(crate) from_agent_id: &'a str,
    pub(crate) to_agent_id: &'a str,
    pub(crate) message: &'a str,
    pub(crate) channel_kind: AgentHandoffChannelKind,
    pub(crate) prefix: bool,
    pub(crate) expect_reply: Option<bool>,
}

pub(crate) async fn send_agent_handoff(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    request: AgentAnnounceRequest<'_>,
    audit_actor: AnnounceActor,
) -> Result<AgentHandoffResponse, AgentHandoffError> {
    let AgentAnnounceRequest {
        from_agent_id,
        to_agent_id,
        message,
        channel_kind,
        prefix,
        expect_reply,
    } = request;
    let from_agent_id = from_agent_id.trim();
    if from_agent_id.is_empty() {
        return Err(AgentHandoffError::bad_request("from_agent_id is required"));
    }
    let to_agent_id = to_agent_id.trim();
    if to_agent_id.is_empty() {
        return Err(AgentHandoffError::bad_request("to_agent_id is required"));
    }
    if message.is_empty() {
        return Err(AgentHandoffError::bad_request("message is required"));
    }

    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pg_pool, to_agent_id)
        .await
        .map_err(|error| AgentHandoffError::internal(format!("query agent channels: {error}")))?
        .ok_or_else(|| AgentHandoffError::agent_not_found(to_agent_id))?;

    // Honor an explicit cc/cdx binding when present, but fall back to the
    // agent's primary channel so single-provider mailboxes that are not a
    // cc/cdx slot (opencode/gemini/qwen — e.g. monitoring) and cross-provider
    // sends (claude↔codex) remain reachable instead of erroring "channel_kind
    // unset". The receiving channel's intake resolves the agent's real provider.
    let Some(channel_id) =
        channel_for_kind(&bindings, channel_kind).or_else(|| bindings.primary_channel())
    else {
        return Err(AgentHandoffError::channel_kind_unset(
            to_agent_id,
            channel_kind,
            available_channel_kinds(&bindings),
        ));
    };

    let reply_route = if expect_reply == Some(true) {
        resolve_reply_route(pg_pool, from_agent_id).await?
    } else {
        ReplyRoute::Mailbox
    };
    let content = build_agent_handoff_content(
        from_agent_id,
        to_agent_id,
        message,
        prefix,
        expect_reply,
        reply_route,
    );
    let target = format!("channel:{channel_id}");
    let (status, response_body) = send_message_with_backends_and_delivery_options(
        registry,
        Some(pg_pool),
        &target,
        &content,
        from_agent_id,
        UtilityBotRole::Announce.alias(),
        None,
        None,
        ManualOutboundOptions {
            announce_audit_actor: Some(audit_actor),
            ..Default::default()
        },
    )
    .await;
    let status = parse_health_status_code(status);
    let response_json: Value = serde_json::from_str(&response_body)
        .unwrap_or_else(|_| json!({"error": response_body.clone()}));

    if !status.is_success() {
        return Err(map_send_failure(status, response_json));
    }

    Ok(AgentHandoffResponse {
        to_agent_id: to_agent_id.to_string(),
        channel_id,
        channel_kind: channel_kind.as_str(),
        message_id: response_json
            .get("message_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        bot: UtilityBotRole::Announce.alias(),
        prefixed: prefix,
    })
}
