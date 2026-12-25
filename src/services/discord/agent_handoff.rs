use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};

use super::health::{self, HealthRegistry};
use super::router::{HeadlessTurnStartError, HeadlessTurnStartOutcome};
use crate::db::agents::AgentChannelBindings;
use crate::domain::agent_handoff::{AgentHandoffChannelKind, HandoffMessageKind, InterruptPolicy};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::services::agents::delegation::DelegationTerms;
use crate::services::discord::command_audit::CommandActor;
use crate::services::discord::outbound::send_gate::{
    ManualOutboundOptions, send_message_with_backends_and_delivery_options,
};
use crate::services::provider::ProviderKind;

mod thread_worker;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AgentHandoffResponse {
    pub(crate) to_agent_id: String,
    pub(crate) channel_id: String,
    pub(crate) channel_kind: &'static str,
    pub(crate) message_id: String,
    pub(crate) bot: &'static str,
    pub(crate) prefixed: bool,
}

impl AgentHandoffResponse {
    pub(crate) fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentHandoffError {
    status: StatusCode,
    body: Value,
}

impl AgentHandoffError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            body: json!({"error": message.into()}),
        }
    }

    fn agent_not_found(to_agent_id: &str) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            body: json!({"error": "agent not found", "to_agent_id": to_agent_id}),
        }
    }

    fn channel_kind_unset(
        to_agent_id: &str,
        channel_kind: AgentHandoffChannelKind,
        available_kinds: Vec<&'static str>,
    ) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            body: json!({
                "error": "channel_kind unset",
                "to_agent_id": to_agent_id,
                "channel_kind": channel_kind.as_str(),
                "available_kinds": available_kinds,
            }),
        }
    }

    fn command_bot_not_configured() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: json!({"error": "command bot not configured"}),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            body: json!({"error": message.into(), "status": "conflict"}),
        }
    }

    fn turn_unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: json!({"error": message.into()}),
        }
    }

    fn discord_send_failed(detail: String) -> Self {
        let discord_status = extract_discord_status(&detail);
        let mut body = json!({
            "error": "Discord send failed",
            "detail": detail,
        });
        if let Some(status) = discord_status {
            body["discord_status"] = json!(status);
        }
        Self {
            status: StatusCode::BAD_GATEWAY,
            body,
        }
    }

    fn upstream(status: StatusCode, body: Value) -> Self {
        Self { status, body }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            body: json!({"error": message.into()}),
        }
    }

    pub(crate) fn status(&self) -> StatusCode {
        self.status
    }

    pub(crate) fn body(&self) -> Value {
        self.body.clone()
    }

    pub(crate) fn one_line(&self) -> String {
        crate::domain::agent_handoff::one_line(&self.body).unwrap_or_else(|| {
            self.body["error"]
                .as_str()
                .unwrap_or("send-to-agent failed")
                .to_owned()
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyRoute {
    Mailbox,
    ChannelOnly,
    Requester(u64),
}

async fn resolve_reply_route(
    pg_pool: &PgPool,
    agent_id: &str,
) -> Result<ReplyRoute, AgentHandoffError> {
    let routable = crate::db::agents::load_agent_channel_bindings_pg(pg_pool, agent_id.trim())
        .await
        .map_err(|error| {
            AgentHandoffError::internal(format!("query reply-target channels: {error}"))
        })?
        .and_then(|bindings| bindings.primary_channel())
        .is_some();
    Ok(if routable {
        ReplyRoute::Mailbox
    } else {
        ReplyRoute::ChannelOnly
    })
}

fn reply_expectation_contract(
    from_agent_id: &str,
    expect_reply: bool,
    reply_route: ReplyRoute,
) -> String {
    match (expect_reply, reply_route) {
        (true, ReplyRoute::Requester(channel)) => format!(
            "──────────\n📨 **회신 필수 계약**: 작업 결과와 상세 결론을 원 요청 채널 <#{channel}>에 `agentdesk send --target channel:{channel} --content \"...\"`로 직접 게시하세요."
        ),
        (true, ReplyRoute::Mailbox) => format!(
            "──────────\n📨 **회신 필수 계약**: 이 핸드오프는 회신을 요구합니다. 작업/검토를 마치면 결과·결론을 요청자 `{from_agent_id}`에게 반드시 회신하세요. 회신은 `agentdesk send-to-agent --from <self> --to {from_agent_id} --message \"...\" --expect-reply false` 로 보냅니다(현재 요청의 callback 정보·채널 규칙 우선)."
        ),
        (true, ReplyRoute::ChannelOnly) => format!(
            "──────────\n📨 **회신 필수 계약**: 이 핸드오프는 회신을 요구합니다. 작업/검토를 마치면 결과·결론을 반드시 보고하세요. 단 요청자 `{from_agent_id}`는 메일박스가 없어 `send-to-agent`로 회신할 수 없습니다 — 이 핸드오프가 도착한 채널에 결과를 보고하세요."
        ),
        (false, _) => "──────────\n📭 **회신 불필요 계약**: 이 핸드오프는 회신을 요구하지 않습니다. 별도 보고 없이 처리하세요(중대한 이슈를 발견한 경우에만 자율적으로 회신).".to_string(),
    }
}

pub(crate) fn build_agent_handoff_content(
    from_agent_id: &str,
    to_agent_id: &str,
    message: &str,
    header: Option<HandoffMessageKind>,
    expect_reply: Option<bool>,
    reply_route: ReplyRoute,
) -> String {
    let mut content = match header {
        Some(kind) => format!(
            "↪ {from_agent_id} → {to_agent_id} · {}\n\n> {}",
            kind.label(),
            message.replace('\n', "\n> ")
        ),
        None => message.to_string(),
    };
    if let Some(expect_reply) = expect_reply {
        content.push_str("\n\n");
        content.push_str(&reply_expectation_contract(
            from_agent_id,
            expect_reply,
            reply_route,
        ));
    }
    content
}

pub(crate) struct ThreadWorkerHandoff<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) prompt: &'a str,
    pub(crate) header: Option<HandoffMessageKind>,
    pub(crate) expect_reply: Option<bool>,
    pub(crate) source: Option<String>,
    pub(crate) metadata: Option<Value>,
    pub(crate) terms: DelegationTerms,
    pub(crate) delegation: &'a crate::services::agents::delegation::Delegation,
    pub(crate) parent: u64,
    pub(crate) private: bool,
    pub(crate) reused: Option<crate::services::agents::delegation::thread_worker::ThreadWorker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AgentHandoffTurnResponse {
    #[serde(skip)]
    pub(crate) channel_id_num: u64,
    pub(crate) to_agent_id: String,
    pub(crate) channel_id: String,
    pub(crate) channel_kind: &'static str,
    pub(crate) turn_id: String,
    pub(crate) status: &'static str,
}

impl AgentHandoffTurnResponse {
    pub(crate) fn to_value(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Value::Object(map) = &mut value {
            map.insert("ok".to_string(), Value::Bool(true));
        }
        value
    }
}

fn provider_for_channel_kind(channel_kind: AgentHandoffChannelKind) -> ProviderKind {
    match channel_kind {
        AgentHandoffChannelKind::Cc => ProviderKind::Claude,
        AgentHandoffChannelKind::Cdx => ProviderKind::Codex,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentHandoffTurnTarget {
    pub(crate) to_agent_id: String,
    pub(crate) channel_id: String,
    pub(crate) channel_id_num: u64,
    pub(crate) channel_kind: AgentHandoffChannelKind,
    pub(crate) provider: ProviderKind,
    pub(crate) content: String,
}

#[allow(clippy::too_many_arguments)]
fn resolve_agent_handoff_turn_target(
    bindings: &AgentChannelBindings,
    from_agent_id: &str,
    to_agent_id: &str,
    prompt: &str,
    channel_kind: AgentHandoffChannelKind,
    header: Option<HandoffMessageKind>,
    expect_reply: Option<bool>,
    reply_route: ReplyRoute,
) -> Result<AgentHandoffTurnTarget, AgentHandoffError> {
    let from_agent_id = from_agent_id.trim();
    if from_agent_id.is_empty() {
        return Err(AgentHandoffError::bad_request("from_agent_id is required"));
    }
    let to_agent_id = to_agent_id.trim();
    if to_agent_id.is_empty() {
        return Err(AgentHandoffError::bad_request("to_agent_id is required"));
    }
    if prompt.trim().is_empty() {
        return Err(AgentHandoffError::bad_request("prompt is required"));
    }

    let (channel_id, provider) = match channel_for_kind(bindings, channel_kind) {
        Some(channel_id) => (channel_id, provider_for_channel_kind(channel_kind)),
        None => {
            let Some(channel_id) = bindings.primary_channel() else {
                return Err(AgentHandoffError::channel_kind_unset(
                    to_agent_id,
                    channel_kind,
                    available_channel_kinds(bindings),
                ));
            };
            let provider = bindings
                .resolved_primary_provider_kind()
                .unwrap_or_else(|| provider_for_channel_kind(channel_kind));
            (channel_id, provider)
        }
    };

    let Some(channel_id_num) = crate::config::resolve_channel_alias(&channel_id)
        .or_else(|| channel_id.parse::<u64>().ok())
        .filter(|id| *id > 0)
    else {
        return Err(AgentHandoffError::internal(format!(
            "agent {to_agent_id} {} channel is invalid: {channel_id}",
            channel_kind.as_str()
        )));
    };

    let content = build_agent_handoff_content(
        from_agent_id,
        to_agent_id,
        prompt,
        header,
        expect_reply,
        reply_route,
    );

    Ok(AgentHandoffTurnTarget {
        to_agent_id: to_agent_id.to_string(),
        channel_id,
        channel_id_num,
        channel_kind,
        provider,
        content,
    })
}

fn map_turn_start_result(
    target: &AgentHandoffTurnTarget,
    result: Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>,
) -> Result<AgentHandoffTurnResponse, AgentHandoffError> {
    match result {
        Ok(outcome) => Ok(AgentHandoffTurnResponse {
            channel_id_num: target.channel_id_num,
            to_agent_id: target.to_agent_id.clone(),
            channel_id: target.channel_id.clone(),
            channel_kind: target.channel_kind.as_str(),
            turn_id: outcome.turn_id,
            status: outcome.status.as_str(),
        }),
        Err(
            HeadlessTurnStartError::Conflict(error)
            | HeadlessTurnStartError::SetupFailed(error)
            | HeadlessTurnStartError::InvalidTarget(error),
        ) => Err(AgentHandoffError::conflict(error)),
        Err(HeadlessTurnStartError::Internal(error)) => {
            Err(AgentHandoffError::turn_unavailable(error))
        }
    }
}

struct HandoffInput {
    metadata: Option<Value>,
    expect_reply: Option<bool>,
}

impl HandoffInput {
    fn admit(
        source: Option<&str>,
        metadata: Option<Value>,
        expect_reply: Option<bool>,
        terms: &DelegationTerms,
    ) -> Result<Self, AgentHandoffError> {
        super::queue_io::decision_drain::reject_handoff_source(source, metadata.as_ref())
            .map_err(AgentHandoffError::bad_request)?;
        let expect_reply = terms
            .expect_reply(expect_reply)
            .map_err(AgentHandoffError::bad_request)?;
        let metadata = InterruptPolicy::next_turn_unless_set(metadata)
            .map(Some)
            .map_err(AgentHandoffError::bad_request)?;
        Ok(Self {
            metadata,
            expect_reply,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn start_agent_handoff_turn(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    from_agent_id: &str,
    to_agent_id: &str,
    prompt: &str,
    channel_kind: AgentHandoffChannelKind,
    header: Option<HandoffMessageKind>,
    expect_reply: Option<bool>,
    source: Option<String>,
    metadata: Option<Value>,
    terms: &DelegationTerms,
    delegation_route: Option<&mut Transaction<'_, Postgres>>,
) -> Result<AgentHandoffTurnResponse, AgentHandoffError> {
    let HandoffInput {
        metadata,
        expect_reply,
    } = HandoffInput::admit(source.as_deref(), metadata, expect_reply, terms)?;
    let to_agent_id_trimmed = to_agent_id.trim();
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pg_pool, to_agent_id_trimmed)
        .await
        .map_err(|error| AgentHandoffError::internal(format!("query agent channels: {error}")))?
        .ok_or_else(|| AgentHandoffError::agent_not_found(to_agent_id_trimmed))?;

    let reply_route = if expect_reply == Some(true) {
        resolve_reply_route(pg_pool, from_agent_id).await?
    } else {
        ReplyRoute::Mailbox
    };

    let target = resolve_agent_handoff_turn_target(
        &bindings,
        from_agent_id,
        to_agent_id,
        prompt,
        channel_kind,
        header,
        expect_reply,
        reply_route,
    )?;

    crate::services::agents::delegation::record_target(
        pg_pool,
        metadata.as_ref(),
        target.channel_id_num,
        terms,
        delegation_route,
    )
    .await
    .map_err(AgentHandoffError::internal)?;
    let result = health::start_headless_agent_turn(
        registry,
        poise::serenity_prelude::ChannelId::new(target.channel_id_num),
        target.provider.clone(),
        target.content.clone(),
        source,
        metadata,
        None,
    )
    .await;

    map_turn_start_result(&target, result)
}

pub(crate) struct AgentCommandRequest<'a> {
    pub(crate) from_agent_id: &'a str,
    pub(crate) to_agent_id: &'a str,
    pub(crate) message: &'a str,
    pub(crate) channel_kind: AgentHandoffChannelKind,
    pub(crate) prefix: bool,
    pub(crate) expect_reply: Option<bool>,
    pub(crate) delivery_id: Option<ManualOutboundDeliveryId<'a>>,
}

pub(crate) async fn send_agent_handoff(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    request: AgentCommandRequest<'_>,
    audit_actor: CommandActor,
) -> Result<AgentHandoffResponse, AgentHandoffError> {
    let AgentCommandRequest {
        from_agent_id,
        to_agent_id,
        message,
        channel_kind,
        prefix,
        expect_reply,
        delivery_id,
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
        prefix.then_some(HandoffMessageKind::Request),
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
        UtilityBotRole::Command.alias(),
        None,
        delivery_id,
        ManualOutboundOptions {
            command_audit_actor: Some(audit_actor),
            ..Default::default()
        },
    )
    .await;
    let status = crate::utils::http_status::parse_health_status_code(status);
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
        bot: UtilityBotRole::Command.alias(),
        prefixed: prefix,
    })
}

fn channel_for_kind(
    bindings: &AgentChannelBindings,
    channel_kind: AgentHandoffChannelKind,
) -> Option<String> {
    match channel_kind {
        AgentHandoffChannelKind::Cc => normalized_channel(bindings.discord_channel_cc.as_deref()),
        AgentHandoffChannelKind::Cdx => normalized_channel(bindings.discord_channel_cdx.as_deref()),
    }
}

fn available_channel_kinds(bindings: &AgentChannelBindings) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    if normalized_channel(bindings.discord_channel_cc.as_deref()).is_some() {
        kinds.push("cc");
    }
    if normalized_channel(bindings.discord_channel_cdx.as_deref()).is_some() {
        kinds.push("cdx");
    }
    kinds
}

fn normalized_channel(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn map_send_failure(status: StatusCode, mut body: Value) -> AgentHandoffError {
    let error = body
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let lowered = error.to_ascii_lowercase();

    let detail = error.strip_prefix("Discord send failed:").map(str::trim);
    if status == StatusCode::CONFLICT {
        if let Some(detail) = detail {
            body["error"] = json!(detail);
        }
    } else if lowered.contains("command bot not configured") {
        return AgentHandoffError::command_bot_not_configured();
    } else if (status.is_server_error() || status == StatusCode::UNPROCESSABLE_ENTITY)
        && lowered.contains("discord send failed")
    {
        return AgentHandoffError::discord_send_failed(
            detail
                .filter(|value| !value.is_empty())
                .unwrap_or(&error)
                .to_string(),
        );
    }

    AgentHandoffError::upstream(status, body)
}

fn extract_discord_status(detail: &str) -> Option<u16> {
    for marker in ["HTTP ", "status "] {
        if let Some((_, rest)) = detail.split_once(marker) {
            let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
            if let Ok(status) = digits.parse::<u16>() {
                return Some(status);
            }
        }
    }
    None
}

#[cfg(test)]
mod accepted_tests;
#[cfg(test)]
mod tests {
    use super::*;

    fn bindings(cc: Option<&str>, cdx: Option<&str>) -> AgentChannelBindings {
        AgentChannelBindings {
            discord_channel_cc: cc.map(str::to_string),
            discord_channel_cdx: cdx.map(str::to_string),
            ..AgentChannelBindings::default()
        }
    }

    #[test]
    fn channel_kind_defaults_to_cc() {
        for value in [None, Some(""), Some(" \t"), Some(" cc ")] {
            assert_eq!(
                AgentHandoffChannelKind::parse(value).unwrap(),
                AgentHandoffChannelKind::Cc
            );
        }
        assert_eq!(
            AgentHandoffChannelKind::parse(Some(" cdx ")).unwrap(),
            AgentHandoffChannelKind::Cdx
        );
    }

    #[test]
    fn channel_kind_rejects_unknown_value() {
        let error = AgentHandoffChannelKind::parse(Some("notify")).unwrap_err();
        let (status, body) = crate::utils::api::bad_request(error);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body.0, json!({"error": "channel_kind must be cc or cdx"}));
    }

    #[test]
    fn handoff_prefix_can_be_enabled_or_disabled() {
        assert_eq!(HandoffMessageKind::default(), HandoffMessageKind::Request);
        for (wire, label) in [
            ("request", "요청"),
            ("proposal", "제안"),
            ("user_decision", "사용자 결정"),
            ("reply", "회신"),
        ] {
            let kind: HandoffMessageKind = serde_json::from_value(json!(wire)).unwrap();
            assert_eq!(
                build_agent_handoff_content(
                    "sender",
                    "recipient",
                    "one\n\ntwo",
                    Some(kind),
                    None,
                    ReplyRoute::Mailbox
                ),
                format!("↪ sender → recipient · {label}\n\n> one\n> \n> two"),
            );
        }
        assert_eq!(
            build_agent_handoff_content(
                "sender",
                "recipient",
                "one\n\ntwo",
                None,
                None,
                ReplyRoute::Mailbox
            ),
            "one\n\ntwo"
        );
    }

    #[test]
    fn handoff_reply_expectation_appends_contract() {
        assert_eq!(
            build_agent_handoff_content("a", "b", "hi", None, None, ReplyRoute::Mailbox),
            "hi"
        );
        let required =
            build_agent_handoff_content("a", "b", "hi", None, Some(true), ReplyRoute::Mailbox);
        assert!(required.starts_with("hi\n\n"));
        assert!(required.contains("회신 필수 계약"));
        assert!(required.contains("`a`"));
        let not_required =
            build_agent_handoff_content("a", "b", "hi", None, Some(false), ReplyRoute::Mailbox);
        assert!(not_required.starts_with("hi\n\n"));
        assert!(not_required.contains("회신 불필요 계약"));
        let prefixed = build_agent_handoff_content(
            "a",
            "b",
            "hi",
            Some(HandoffMessageKind::Request),
            Some(true),
            ReplyRoute::Mailbox,
        );
        assert!(prefixed.starts_with("↪ a → b · 요청\n\n> hi\n\n"));
        assert!(prefixed.contains("회신 필수 계약"));
    }

    #[test]
    fn required_reply_to_unroutable_requester_avoids_send_to_agent() {
        let contract = build_agent_handoff_content(
            "system",
            "project-agentdesk",
            "check the relay",
            None,
            Some(true),
            ReplyRoute::ChannelOnly,
        );
        assert!(contract.contains("회신 필수 계약"));
        assert!(contract.contains("`system`"));
        assert!(!contract.contains("--to system"));
        assert!(!contract.contains("--expect-reply"));
        assert!(contract.contains("이 핸드오프가 도착한 채널"));
    }

    #[test]
    fn required_reply_to_routable_requester_keeps_send_to_agent() {
        let contract = build_agent_handoff_content(
            "project-agentdesk",
            "adk-dashboard",
            "review this",
            None,
            Some(true),
            ReplyRoute::Mailbox,
        );
        assert!(contract.contains("--to project-agentdesk"));
        assert!(contract.contains("--expect-reply false"));
    }

    #[test]
    fn reply_route_is_ignored_when_reply_not_expected() {
        let mailbox = reply_expectation_contract("system", false, ReplyRoute::Mailbox);
        let channel_only = reply_expectation_contract("system", false, ReplyRoute::ChannelOnly);
        assert_eq!(mailbox, channel_only);
        assert!(mailbox.contains("회신 불필요 계약"));
    }

    #[test]
    fn channel_selection_uses_explicit_kind_only() {
        let bindings = bindings(Some(" 111 "), Some("222"));
        assert_eq!(
            channel_for_kind(&bindings, AgentHandoffChannelKind::Cc).as_deref(),
            Some("111")
        );
        assert_eq!(
            channel_for_kind(&bindings, AgentHandoffChannelKind::Cdx).as_deref(),
            Some("222")
        );
    }

    #[test]
    fn channel_kind_unset_reports_available_kinds() {
        let error = AgentHandoffError::channel_kind_unset(
            "agent-a",
            AgentHandoffChannelKind::Cc,
            available_channel_kinds(&bindings(None, Some("222"))),
        );
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error.body()["available_kinds"], json!(["cdx"]));
        assert_eq!(
            error.one_line(),
            "channel_kind unset: cc; available_kinds=[cdx]"
        );
    }

    #[test]
    fn discord_failure_maps_to_bad_gateway_with_status_when_available() {
        let detail = r#"HTTP 403 {"message":"Missing Permissions"}"#;
        for status in [
            StatusCode::UNPROCESSABLE_ENTITY,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            let error = map_send_failure(
                status,
                json!({"ok": false, "error": format!("Discord send failed: {detail}")}),
            );
            assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
            assert_eq!(
                error.body(),
                json!({"error":"Discord send failed","detail":detail,"discord_status":403})
            );
            assert_eq!(error.one_line(), "Discord send failed: HTTP 403");
        }
        let reason = "delivery ID already bound to another plan";
        let error = map_send_failure(
            crate::utils::http_status::parse_health_status_code("409 Conflict"),
            json!({"ok":false,"error":format!("Discord send failed: {reason}")}),
        );
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert_eq!(error.body(), json!({"ok":false,"error":reason}));
        for (status, body) in [
            (
                StatusCode::FORBIDDEN,
                json!({"error":"source not allowed for this caller","ok":false}),
            ),
            (
                StatusCode::CONFLICT,
                json!({"error":"withheld","status":"conflict"}),
            ),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error":"channel_kind unset","available_kinds":["cc"]}),
            ),
        ] {
            let error = map_send_failure(status, body.clone());
            assert_eq!(error.status(), status);
            assert_eq!(error.body(), body);
        }
        let error = map_send_failure(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"ok":false,"error":"command bot not configured"}),
        );
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(error.body(), json!({"error":"command bot not configured"}));
    }

    #[test]
    fn handoff_turn_maps_channel_kind_to_owning_provider() {
        assert_eq!(
            provider_for_channel_kind(AgentHandoffChannelKind::Cc),
            ProviderKind::Claude
        );
        assert_eq!(
            provider_for_channel_kind(AgentHandoffChannelKind::Cdx),
            ProviderKind::Codex
        );
    }

    #[test]
    fn handoff_turn_target_resolves_channel_provider_and_envelope() {
        let target = resolve_agent_handoff_turn_target(
            &bindings(Some("111"), Some("222")),
            "project-agentdesk",
            "adk-dashboard",
            "리뷰 반영해줘",
            AgentHandoffChannelKind::Cdx,
            Some(HandoffMessageKind::Proposal),
            None,
            ReplyRoute::Mailbox,
        )
        .expect("cdx binding resolves");
        assert_eq!(target.to_agent_id, "adk-dashboard");
        assert_eq!(target.channel_id, "222");
        assert_eq!(target.channel_id_num, 222);
        assert_eq!(target.channel_kind, AgentHandoffChannelKind::Cdx);
        assert_eq!(target.provider, ProviderKind::Codex);
        assert_eq!(
            target.content,
            "↪ project-agentdesk → adk-dashboard · 제안\n\n> 리뷰 반영해줘"
        );
    }

    #[test]
    fn handoff_turn_target_honors_no_prefix() {
        let target = resolve_agent_handoff_turn_target(
            &bindings(Some("111"), None),
            "from",
            "to",
            "raw prompt",
            AgentHandoffChannelKind::Cc,
            None,
            None,
            ReplyRoute::Mailbox,
        )
        .expect("cc binding resolves");
        assert_eq!(target.content, "raw prompt");
    }

    #[test]
    fn handoff_turn_target_falls_back_to_primary_for_single_provider() {
        let target = resolve_agent_handoff_turn_target(
            &bindings(None, Some("222")),
            "from",
            "to",
            "prompt",
            AgentHandoffChannelKind::Cc,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .expect("falls back to the agent's primary channel");
        assert_eq!(target.channel_id, "222");
        assert_eq!(target.provider, ProviderKind::Codex);
    }

    #[test]
    fn handoff_turn_target_keeps_codex_for_primary_only_binding() {
        let codex = AgentChannelBindings {
            provider: Some("codex".to_string()),
            discord_channel_id: Some("1496250000080000001".to_string()),
            ..AgentChannelBindings::default()
        };
        let target = resolve_agent_handoff_turn_target(
            &codex,
            "from",
            "to",
            "prompt",
            AgentHandoffChannelKind::Cc,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .expect("codex primary-only binding resolves");
        assert_eq!(target.channel_id, "1496250000080000001");
        assert_eq!(target.provider, ProviderKind::Codex);
    }

    #[test]
    fn handoff_turn_target_keeps_codex_cc_only_binding_on_claude() {
        let codex_cc_only = AgentChannelBindings {
            provider: Some("codex".to_string()),
            discord_channel_id: Some("1496250000080000002".to_string()),
            discord_channel_cc: Some("1496250000080000002".to_string()),
            ..AgentChannelBindings::default()
        };
        let target = resolve_agent_handoff_turn_target(
            &codex_cc_only,
            "from",
            "to",
            "prompt",
            AgentHandoffChannelKind::Cdx,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .expect("explicit cc-only fallback resolves via Claude");
        assert_eq!(target.channel_id, "1496250000080000002");
        assert_eq!(target.provider, ProviderKind::Claude);
    }

    #[test]
    fn handoff_turn_target_reaches_antigravity_mailbox() {
        let antigravity = AgentChannelBindings {
            provider: Some("antigravity".to_string()),
            discord_channel_id: Some("1496250000080000000".to_string()),
            ..AgentChannelBindings::default()
        };
        let target = resolve_agent_handoff_turn_target(
            &antigravity,
            "from",
            "monitoring",
            "prompt",
            AgentHandoffChannelKind::Cdx,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .expect("antigravity mailbox resolves via primary channel");
        assert_eq!(target.channel_id, "1496250000080000000");
        assert_eq!(target.provider, ProviderKind::Antigravity);
    }

    #[test]
    fn handoff_turn_target_rejects_when_no_channel_at_all() {
        let error = resolve_agent_handoff_turn_target(
            &AgentChannelBindings::default(),
            "from",
            "to",
            "prompt",
            AgentHandoffChannelKind::Cc,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn handoff_turn_target_requires_prompt() {
        let error = resolve_agent_handoff_turn_target(
            &bindings(Some("111"), None),
            "from",
            "to",
            "   ",
            AgentHandoffChannelKind::Cc,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
        assert_eq!(error.body()["error"], "prompt is required");
    }

    #[test]
    fn handoff_turn_target_rejects_non_numeric_channel() {
        let error = resolve_agent_handoff_turn_target(
            &bindings(Some("not-a-channel"), None),
            "from",
            "to",
            "prompt",
            AgentHandoffChannelKind::Cc,
            Some(HandoffMessageKind::Request),
            None,
            ReplyRoute::Mailbox,
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    fn sample_target() -> AgentHandoffTurnTarget {
        AgentHandoffTurnTarget {
            to_agent_id: "adk-dashboard".to_string(),
            channel_id: "111".to_string(),
            channel_id_num: 111,
            channel_kind: AgentHandoffChannelKind::Cc,
            provider: ProviderKind::Claude,
            content: "envelope".to_string(),
        }
    }

    #[test]
    fn handoff_turn_success_maps_to_started_response() {
        let target = sample_target();
        let response = map_turn_start_result(
            &target,
            Ok(HeadlessTurnStartOutcome::started(
                "discord:111:222".into(),
                None,
            )),
        )
        .expect("started outcome maps to response");
        let value = response.to_value();
        assert_eq!(value["ok"], json!(true));
        assert_eq!(value["to_agent_id"], "adk-dashboard");
        assert_eq!(value["channel_id"], "111");
        assert_eq!(value["channel_kind"], "cc");
        assert_eq!(value["turn_id"], "discord:111:222");
        assert_eq!(value["status"], "started");
    }

    #[test]
    fn handoff_turn_conflict_maps_to_409() {
        let target = sample_target();
        let error = map_turn_start_result(
            &target,
            Err(HeadlessTurnStartError::Conflict(
                "turn already active for this agent mailbox".to_string(),
            )),
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert_eq!(error.body()["status"], "conflict");
        assert_eq!(
            error.body()["error"],
            "turn already active for this agent mailbox"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delegation_records_the_picked_channel_before_its_turn_starts_pg() {
        use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
        use crate::services::agents::delegation::{HandoffOrigin, handoff_origin};
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        seed_agent(&pool, "sec", Some("7100001"), None).await;
        seed_agent(&pool, "worker", Some("7100011"), Some("7100012")).await;
        let HandoffOrigin {
            metadata,
            delegation,
            ..
        } = handoff_origin(&pool, "sec", "worker", true, None, None, None)
            .await
            .unwrap();
        let origin = delegation.unwrap().origin.id();
        let registry = HealthRegistry::new();
        let cdx = AgentHandoffChannelKind::Cdx;
        let terms = DelegationTerms::default().with_parent(Some("discord:7100001:31"));
        let start = start_agent_handoff_turn(
            &registry,
            &pool,
            "sec",
            "worker",
            "prompt",
            cdx,
            Some(HandoffMessageKind::Request),
            None,
            None,
            metadata,
            &terms,
            None,
        );
        let _ = start.await;
        let recorded: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT entity_id, action, detail->>'parent_turn_id' FROM audit_logs WHERE entity_type = 'delegation_target'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!(
            recorded,
            [(
                origin,
                "channel=7100012".to_string(),
                "discord:7100001:31".to_string()
            )]
        );
    }

    #[test]
    fn handoff_turn_internal_maps_to_503() {
        let target = sample_target();
        let error = map_turn_start_result(
            &target,
            Err(HeadlessTurnStartError::Internal(
                "runtime unavailable".to_string(),
            )),
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.body()["error"], "runtime unavailable");
    }
}
