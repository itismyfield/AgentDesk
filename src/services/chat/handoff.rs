use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};

use super::input::{HeadlessTurnStartError, HeadlessTurnStartOutcome};
pub use super::shared_state::{ManualDeliveryAttempt, ManualSend};
use super::status::{self, HealthRegistry};
use crate::db::agents::AgentChannelBindings;
use crate::domain::agent_handoff::{AgentHandoffChannelKind, HandoffMessageKind, InterruptPolicy};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::channel::ChannelInfo;
use crate::domain::ids::ChannelId;
use crate::domain::outbound::key::ManualOutboundDeliveryId;
use crate::domain::provider::ProviderKind;
use crate::services::agents::delegation::{DelegationTerms, RequestStage};
use crate::services::chat::command_audit::CommandActor;
use crate::services::session_host::surface_policy::VerifiedSurface;

mod thread_worker;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentHandoffResponse {
    pub to_agent_id: String,
    pub channel_id: String,
    pub channel_kind: &'static str,
    pub message_id: String,
    pub bot: &'static str,
    pub prefixed: bool,
}

impl AgentHandoffResponse {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentHandoffError {
    status: StatusCode,
    body: Value,
}

impl AgentHandoffError {
    pub fn bad_request(message: impl Into<String>) -> Self {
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

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn body(&self) -> Value {
        self.body.clone()
    }

    pub fn one_line(&self) -> String {
        crate::domain::agent_handoff::one_line(&self.body).unwrap_or_else(|| {
            self.body["error"]
                .as_str()
                .unwrap_or("send-to-agent failed")
                .to_owned()
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyRoute {
    Mailbox,
    Bound(AgentHandoffChannelKind),
    ChannelOnly,
    Requester(u64),
}

fn bound_route(bindings: &AgentChannelBindings, id: u64) -> Option<ReplyRoute> {
    channels(bindings)
        .find(|(_, value)| crate::config::channel_snowflake(value) == Some(id))
        .map(|(kind, _)| ReplyRoute::Bound(kind))
}

async fn origin_channel(registry: &HealthRegistry, from: Option<u64>) -> Option<ChannelInfo> {
    use super::shared_state::channel::{ChannelRead, ReadMode};
    let channel = std::num::NonZeroU64::new(from?)?.into();
    let io =
        ((registry.bots.messenger)(channel).channel)(registry, UtilityBotRole::Command.alias())
            .await
            .ok()?;
    match (io.read)(channel, ReadMode::Timed("handoff_origin"))
        .await
        .ok()?
    {
        ChannelRead::Guild(info, _) if info.id == channel => Some(info),
        _ => None,
    }
}

async fn resolve_reply_route(
    pool: &PgPool,
    agent: &str,
    from: Option<u64>,
    origin: Option<&ChannelInfo>,
) -> Result<ReplyRoute, AgentHandoffError> {
    let b = crate::db::agents::load_agent_channel_bindings_pg(pool, agent.trim())
        .await
        .map_err(|e| AgentHandoffError::internal(format!("query reply-target channels: {e}")))?
        .unwrap_or_default();
    let channels = b.all_channels();
    if channels.is_empty() {
        return Ok(ReplyRoute::ChannelOnly);
    }
    let Some(id) = from else {
        return Ok(ReplyRoute::Mailbox);
    };
    if let Some(route) = bound_route(&b, id) {
        return Ok(route);
    }
    let parent = origin.and_then(VerifiedSurface::checked_parent);
    let mut ids = channels
        .iter()
        .filter_map(|c| crate::config::channel_snowflake(c));
    Ok(if ids.any(|bound| bound == id || Some(bound) == parent) {
        ReplyRoute::Requester(id)
    } else {
        ReplyRoute::ChannelOnly
    })
}

fn reply_expectation_contract(
    from_agent_id: &str,
    expect_reply: bool,
    reply_route: ReplyRoute,
) -> String {
    let (note, selector) = match reply_route {
        ReplyRoute::Bound(kind) => ("", format!(" --channel-kind {}", kind.as_str())),
        _ => ("(요청 채널 미상) ", String::new()),
    };
    match (expect_reply, reply_route) {
        (true, ReplyRoute::Requester(channel)) => format!(
            "──────────\n📨 **회신 필수 계약**: 작업 결과와 상세 결론을 원 요청 채널 <#{channel}>에 `agentdesk send --target channel:{channel} --content \"...\"`로 직접 게시하세요."
        ),
        (true, ReplyRoute::Mailbox | ReplyRoute::Bound(_)) => format!(
            "──────────\n📨 **회신 필수 계약**: 이 핸드오프는 회신을 요구합니다. 작업/검토를 마치면 결과·결론을 요청자 `{from_agent_id}`에게 반드시 회신하세요. {note}회신은 `agentdesk send-to-agent --from <self> --to {from_agent_id}{selector} --message \"...\" --expect-reply false` 로 보냅니다(현재 요청의 callback 정보·채널 규칙 우선)."
        ),
        (true, ReplyRoute::ChannelOnly) => format!(
            "──────────\n📨 **회신 필수 계약**: 이 핸드오프는 회신을 요구합니다. 작업/검토를 마치면 결과·결론을 반드시 보고하세요. {note}요청자 `{from_agent_id}`의 회신 채널을 확인할 수 없어 `send-to-agent`로 회신할 수 없습니다 — 이 핸드오프가 도착한 채널에 결과를 보고하세요."
        ),
        (false, _) => "──────────\n📭 **회신 불필요 계약**: 이 핸드오프는 회신을 요구하지 않습니다. 별도 보고 없이 처리하세요(중대한 이슈를 발견한 경우에만 자율적으로 회신).".to_string(),
    }
}

pub fn build_agent_handoff_content(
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

pub struct ThreadWorkerHandoff<'a> {
    pub agent_id: &'a str,
    pub prompt: &'a str,
    pub header: Option<HandoffMessageKind>,
    pub expect_reply: Option<bool>,
    pub source: Option<String>,
    pub metadata: Option<Value>,
    pub terms: DelegationTerms,
    pub delegation: &'a crate::services::agents::delegation::Delegation,
    pub parent: u64,
    pub private: bool,
    pub reused: Option<crate::services::agents::delegation::thread_worker::ThreadWorker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentHandoffTurnResponse {
    #[serde(skip)]
    pub channel_id_num: u64,
    pub to_agent_id: String,
    pub channel_id: String,
    pub channel_kind: &'static str,
    pub turn_id: String,
    pub status: &'static str,
}

impl AgentHandoffTurnResponse {
    pub fn to_value(&self) -> Value {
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
pub struct AgentHandoffTurnTarget {
    pub to_agent_id: String,
    pub channel_id: String,
    pub channel_id_num: u64,
    pub channel_kind: AgentHandoffChannelKind,
    pub provider: ProviderKind,
    pub content: String,
}

pub fn handoff_channel(
    bindings: &AgentChannelBindings,
    to_agent_id: &str,
    channel_kind: AgentHandoffChannelKind,
) -> Result<(String, ProviderKind, u64), AgentHandoffError> {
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

    let Some(channel_id_num) = crate::config::channel_snowflake(&channel_id) else {
        return Err(AgentHandoffError::internal(format!(
            "agent {to_agent_id} {} channel is invalid: {channel_id}",
            channel_kind.as_str()
        )));
    };

    Ok((channel_id, provider, channel_id_num))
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

    let (channel_id, provider, channel_id_num) =
        handoff_channel(bindings, to_agent_id, channel_kind)?;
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

pub fn map_turn_start_result(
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

pub async fn delegation_stage(channel: u64, origin: String) -> RequestStage {
    use crate::domain::ids::ChannelId;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    if let Some(mailbox) = ChannelMailboxRegistry::global_handle(ChannelId::new(channel))
        && mailbox.origin_waits_behind(origin).await.unwrap_or(false)
    {
        RequestStage::Queued
    } else {
        RequestStage::Posted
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
        super::queue::decision_drain::reject_handoff_source(source, metadata.as_ref())
            .map_err(AgentHandoffError::bad_request)?;
        let expect_reply = if terms.requester_agent.is_some() {
            Some(false)
        } else {
            expect_reply
        };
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
pub async fn start_agent_handoff_turn(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    from_channel_id: Option<u64>,
    from_agent_id: &str,
    to_agent_id: &str,
    bindings: Option<AgentChannelBindings>,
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
    let bindings = match bindings {
        Some(bindings) => bindings,
        None => crate::db::agents::load_agent_channel_bindings_pg(pg_pool, to_agent_id_trimmed)
            .await
            .map_err(|error| AgentHandoffError::internal(format!("query agent channels: {error}")))?
            .ok_or_else(|| AgentHandoffError::agent_not_found(to_agent_id_trimmed))?,
    };

    let reply_route = if expect_reply == Some(true) {
        let origin = origin_channel(registry, from_channel_id).await;
        resolve_reply_route(pg_pool, from_agent_id, from_channel_id, origin.as_ref()).await?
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
    let result = status::start_headless_agent_turn(
        registry,
        crate::domain::ids::ChannelId::new(target.channel_id_num),
        target.provider.clone(),
        target.content.clone(),
        source,
        metadata,
        None,
    )
    .await;

    map_turn_start_result(&target, result)
}

pub(super) fn public_handoff(
    from_agent_id: &str,
    to_agent_id: &str,
    origin: Option<&str>,
    message: &str,
) -> String {
    let short = |s: &str| {
        super::prompt::text_trim::truncate_chars(
            &s.split_whitespace().collect::<Vec<_>>().join(" "),
            40,
        )
    };
    let source = origin.map(|name| format!(" · {name}")).unwrap_or_default();
    format!(
        "**{} → {}**{source}\n{}",
        short(from_agent_id),
        short(to_agent_id),
        super::session_notice::public_input(message)
    )
}

pub struct AgentCommandRequest<'a> {
    pub from_channel_id: Option<u64>,
    pub from_agent_id: &'a str,
    pub to_agent_id: &'a str,
    pub message: &'a str,
    pub channel_kind: AgentHandoffChannelKind,
    pub prefix: bool,
    pub expect_reply: Option<bool>,
    pub delivery_id: Option<ManualOutboundDeliveryId<'a>>,
}

pub async fn send_agent_handoff(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    request: AgentCommandRequest<'_>,
    audit_actor: CommandActor,
) -> Result<AgentHandoffResponse, AgentHandoffError> {
    let AgentCommandRequest {
        from_channel_id,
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

    let origin = origin_channel(registry, from_channel_id).await;
    let reply_route = if expect_reply == Some(true) {
        resolve_reply_route(pg_pool, from_agent_id, from_channel_id, origin.as_ref()).await?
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
    let command = UtilityBotRole::Command.alias();
    let origin = origin
        .filter(|info| !info.name.trim().is_empty())
        .map(|info| format!("#{}", info.name));
    let visible = public_handoff(from_agent_id, to_agent_id, origin.as_deref(), message);
    let destination = crate::config::channel_snowflake(&channel_id)
        .map(ChannelId::new)
        .ok_or_else(|| AgentHandoffError::bad_request("invalid handoff destination"))?;
    let sent = ((registry.bots.messenger)(destination).handoff)(
        registry,
        pg_pool,
        (&target, &content, from_agent_id, command),
        delivery_id,
        audit_actor,
        visible,
    )
    .await;
    let response_json = sent_response(sent)?;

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

fn channels(
    b: &AgentChannelBindings,
) -> impl Iterator<Item = (AgentHandoffChannelKind, String)> + '_ {
    use AgentHandoffChannelKind::{Cc, Cdx};
    [Cc, Cdx]
        .into_iter()
        .filter_map(|kind| Some((kind, channel_for_kind(b, kind)?)))
}

fn channel_for_kind(b: &AgentChannelBindings, kind: AgentHandoffChannelKind) -> Option<String> {
    let provider = provider_for_channel_kind(kind);
    let id = b.provider_specific_channel(&provider)?;
    let owner = b.provider_for_channel(|c| c == id.as_str());
    owner.is_none_or(|owner| owner == provider).then_some(id)
}

fn available_channel_kinds(b: &AgentChannelBindings) -> Vec<&'static str> {
    channels(b).map(|(kind, _)| kind.as_str()).collect()
}

fn sent_response(sent: ManualSend) -> Result<Value, AgentHandoffError> {
    use crate::utils::http_status::parse_health_status_code;
    let (status, body) = match sent {
        ManualSend::BotUnavailable(..) => {
            return Err(AgentHandoffError::command_bot_not_configured());
        }
        ManualSend::DiscordFailed(status, detail) => {
            let (status, detail) = (parse_health_status_code(status), detail.trim());
            return Err(if status == StatusCode::CONFLICT {
                AgentHandoffError::upstream(status, json!({"ok": false, "error": detail}))
            } else {
                AgentHandoffError::discord_send_failed(detail.to_string())
            });
        }
        ManualSend::BeforePost(status, body) | ManualSend::Answered(status, body) => {
            (parse_health_status_code(status), body)
        }
    };
    let body = serde_json::from_str(&body).unwrap_or_else(|_| json!({"error": body}));
    if status.is_success() {
        Ok(body)
    } else {
        Err(AgentHandoffError::upstream(status, body))
    }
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
        let channels = bindings(Some("11"), Some("12"));
        for (id, kind) in [(12, "cdx"), (11, "cc")] {
            let request = build_agent_handoff_content(
                "alice",
                "bob",
                "확인",
                Some(HandoffMessageKind::Request),
                Some(true),
                bound_route(&channels, id).unwrap(),
            );
            assert!(
                request.contains(&format!("--to alice --channel-kind {kind} ")),
                "{request}"
            );
            assert!(request.contains("--expect-reply false"));
        }
        assert!(contract.contains("요청 채널 미상") && !contract.contains("--channel-kind"));
        assert!(
            reply_expectation_contract("alice", true, ReplyRoute::Requester(13))
                .contains("--target channel:13 ")
        );
    }

    #[test]
    fn discord_failure_maps_to_bad_gateway_with_status_when_available() {
        let detail = r#"HTTP 403 {"message":"Missing Permissions"}"#;
        for status in ["422 Unprocessable Entity", "500 Internal Server Error"] {
            let error =
                sent_response(ManualSend::DiscordFailed(status, detail.into())).unwrap_err();
            assert_eq!(error.status(), StatusCode::BAD_GATEWAY);
            assert_eq!(
                error.body(),
                json!({"error":"Discord send failed","detail":detail,"discord_status":403})
            );
            assert_eq!(error.one_line(), "Discord send failed: HTTP 403");
        }
        let reason = "delivery ID already bound to another plan";
        let conflict = ManualSend::DiscordFailed("409 Conflict", reason.into());
        let error = sent_response(conflict).unwrap_err();
        assert_eq!(error.status(), StatusCode::CONFLICT);
        assert_eq!(error.body(), json!({"ok":false,"error":reason}));
        for (sent, status, body) in [
            (
                ManualSend::BeforePost(
                    "403 Forbidden",
                    r#"{"error":"source not allowed for this caller","ok":false}"#.into(),
                ),
                StatusCode::FORBIDDEN,
                json!({"error":"source not allowed for this caller","ok":false}),
            ),
            (
                ManualSend::Answered("409 Conflict", "withheld".into()),
                StatusCode::CONFLICT,
                json!({"error":"withheld"}),
            ),
            (
                ManualSend::BeforePost(
                    "422 Unprocessable Entity",
                    r#"{"error":"channel_kind unset","available_kinds":["cc"]}"#.into(),
                ),
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error":"channel_kind unset","available_kinds":["cc"]}),
            ),
        ] {
            let error = sent_response(sent).unwrap_err();
            assert_eq!(error.status(), status);
            assert_eq!(error.body(), body);
        }
        let missing = ManualSend::BotUnavailable("503 Service Unavailable", "{}".into());
        let error = sent_response(missing).unwrap_err();
        assert_eq!(error.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(error.body(), json!({"error":"command bot not configured"}));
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
    fn handoff_turn_target_keeps_codex_for_primary_only_binding() {
        let codex = AgentChannelBindings {
            provider: Some("codex".to_string()),
            discord_channel_id: Some("1496250000080000001".to_string()),
            ..AgentChannelBindings::default()
        };
        assert_eq!(
            bound_route(&codex, 1496250000080000001),
            Some(ReplyRoute::Bound(AgentHandoffChannelKind::Cdx))
        );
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

    #[tokio::test(flavor = "current_thread")]
    async fn delegation_records_the_picked_channel_before_its_turn_starts_pg() {
        use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
        use crate::services::agents::delegation::{HandoffOrigin, handoff_origin};
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        seed_agent(&pool, "sec", Some("7100001"), None).await;
        seed_agent(&pool, "worker", Some("7100011"), Some("7100012")).await;
        let thread = ChannelInfo::thread_for_test(7100100, 7100001);
        for (sender, route) in [
            ("sec", ReplyRoute::Requester(7100100)),
            ("unregistered", ReplyRoute::ChannelOnly),
            ("worker", ReplyRoute::ChannelOnly),
        ] {
            assert_eq!(
                resolve_reply_route(&pool, sender, Some(7100100), Some(&thread))
                    .await
                    .unwrap(),
                route
            );
        }
        let HandoffOrigin {
            metadata,
            delegation,
            ..
        } = handoff_origin(&pool, "sec", "worker", true, None, None, None)
            .await
            .unwrap();
        let origin = delegation.unwrap().origin.id();
        let registry = crate::services::chat::outbound::registry::new_registry();
        let cdx = AgentHandoffChannelKind::Cdx;
        let terms = DelegationTerms::default().with_parent(Some("discord:7100001:31"));
        let start = start_agent_handoff_turn(
            &registry,
            &pool,
            None,
            "sec",
            "worker",
            None,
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
}
