//! Send-to-agent dispatch (#3038).
//!
//! Extracted from `services::discord::health`: parses an announce-bot
//! send-to-agent request body and routes the message to a peer agent via
//! the `agent:<role_id>` outbound target. This is the agent-to-agent
//! relay entry point; it is intentionally separate from the health-check
//! logic it used to be fused with.
//!
//! Behavior is unchanged from the prior in-`health` implementation: this
//! is a pure move/regroup. Delivery still flows through
//! `outbound::send_gate::send_message_with_backends_and_delivery_options`.

use sqlx::PgPool;

use super::send_gate::{ManualOutboundOptions, send_message_with_backends_and_delivery_options};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::command_audit::CommandActor;
use crate::services::discord::session_notice::ChannelRuntimeHttp;
use crate::services::discord::shared_state::health_ports::RuntimeHealth;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParsedSendToAgentRequest {
    pub(crate) role_id: String,
    pub(crate) message: String,
    pub(crate) mode: UtilityBotRole,
}

pub(crate) fn parse_send_to_agent_body(
    body: &str,
) -> Result<ParsedSendToAgentRequest, &'static str> {
    let json: serde_json::Value = serde_json::from_str(body).map_err(|_| "invalid JSON")?;
    let role_id = json
        .get("role_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if role_id.is_empty() {
        return Err("role_id is required");
    }

    let message = json
        .get("message")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    if message.is_empty() {
        return Err("message is required");
    }

    let mode = json
        .get("mode")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(UtilityBotRole::from_alias)
        .unwrap_or(UtilityBotRole::Command);
    if json
        .get("mode")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .is_some_and(|value| !value.is_empty() && UtilityBotRole::from_alias(value).is_none())
    {
        return Err("mode must be command or notify");
    }

    Ok(ParsedSendToAgentRequest {
        role_id,
        message,
        mode,
    })
}

pub async fn handle_send_to_agent(
    registry: &(impl RuntimeHealth + ChannelRuntimeHttp),
    pg_pool: Option<&PgPool>,
    body: &str,
    audit_actor: CommandActor,
) -> (&'static str, String) {
    let request = match parse_send_to_agent_body(body) {
        Ok(request) => request,
        Err(error) => {
            return (
                "400 Bad Request",
                serde_json::json!({"ok": false, "error": error}).to_string(),
            );
        }
    };

    let target = format!("agent:{}", request.role_id);
    send_message_with_backends_and_delivery_options(
        registry,
        pg_pool,
        &target,
        &request.message,
        "system",
        request.mode.alias(),
        None,
        None,
        ManualOutboundOptions {
            command_audit_actor: (request.mode == UtilityBotRole::Command).then_some(audit_actor),
            ..Default::default()
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_request_defaults_mode_announce() {
        for (body, mode) in [
            (
                r#"{"role_id":"td","message":"hi"}"#,
                UtilityBotRole::Command,
            ),
            (
                r#"{"role_id":"td","message":"hi","mode":"command"}"#,
                UtilityBotRole::Command,
            ),
            (
                r#"{"role_id":"td","message":"hi","mode":"announce"}"#,
                UtilityBotRole::Command,
            ),
            (
                r#"{"role_id":"  td  ","message":"hi","mode":"notify"}"#,
                UtilityBotRole::Notify,
            ),
        ] {
            assert_eq!(
                parse_send_to_agent_body(body).expect("should parse"),
                ParsedSendToAgentRequest {
                    role_id: "td".into(),
                    message: "hi".into(),
                    mode,
                }
            );
        }
    }

    #[test]
    fn rejects_missing_role_id() {
        for (body, message) in [
            (r#"{"message":"hi"}"#, "role_id is required"),
            (r#"{"role_id":"td"}"#, "message is required"),
            (
                r#"{"role_id":"td","message":"hi","mode":"shout"}"#,
                "mode must be command or notify",
            ),
        ] {
            assert_eq!(parse_send_to_agent_body(body), Err(message), "{body}");
        }
    }
}
