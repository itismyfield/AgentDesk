use axum::{Json, http::StatusCode};
use serde_json::json;

use crate::domain::agent_handoff::InterruptPolicy;
use crate::services::agents::delegation::{HandoffOrigin, thread_worker::ThreadWorker};

pub use crate::services::agents::delegation::{RequesterWake, RequesterWaker, WakeOutcome};
#[path = "agents_turn_target/thread.rs"]
mod thread;

use binding::resolve_direct_bound_target;
pub use binding::{
    AgentTurnTarget, channel_identifier_matches, channel_override_is_allowed, target_error,
};
mod binding {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::status::ThreadTurnRuntime;
    use axum::{Json, http::StatusCode};
    use serde_json::json;
    pub fn target_error(
        status: StatusCode,
        error: impl AsRef<str>,
    ) -> (StatusCode, Json<serde_json::Value>) {
        (status, Json(json!({"ok": false, "error": error.as_ref()})))
    }

    fn resolve_channel_identifier(value: &str) -> Option<u64> {
        crate::config::resolve_channel_alias(value).or_else(|| value.trim().parse::<u64>().ok())
    }

    pub fn channel_identifier_matches(left: &str, right: &str) -> bool {
        let left_trimmed = left.trim();
        let right_trimmed = right.trim();
        if left_trimmed.eq_ignore_ascii_case(right_trimmed) {
            return true;
        }

        match (
            resolve_channel_identifier(left_trimmed),
            resolve_channel_identifier(right_trimmed),
        ) {
            (Some(left_id), Some(right_id)) => left_id == right_id,
            _ => false,
        }
    }

    pub fn channel_override_is_allowed(
        override_channel: &str,
        bindings: &crate::db::agents::AgentChannelBindings,
    ) -> bool {
        bindings
            .all_channels()
            .into_iter()
            .any(|channel| channel_identifier_matches(&channel, override_channel))
    }

    pub struct AgentTurnTarget {
        pub provider: ProviderKind,
        pub primary_channel: String,
        pub channel_id: u64,
        pub thread: Option<ThreadTurnRuntime>,
    }

    pub(super) fn resolve_direct_bound_target(
        bindings: &crate::db::agents::AgentChannelBindings,
        id: &str,
        provider_override: Option<&str>,
        channel_override: Option<&str>,
    ) -> Result<AgentTurnTarget, (StatusCode, Json<serde_json::Value>)> {
        if let Some(channel) = channel_override
            && !channel_override_is_allowed(channel, bindings)
        {
            return Err(target_error(
                StatusCode::FORBIDDEN,
                format!("channel override {channel} is not allowed for agent {id}"),
            ));
        }
        let requested = provider_override
            .map(|raw| {
                ProviderKind::from_str(raw).ok_or_else(|| {
                    target_error(
                        StatusCode::BAD_REQUEST,
                        format!("unsupported provider override: {raw}"),
                    )
                })
            })
            .transpose()?;
        if requested.is_none()
            && channel_override.is_none()
            && bindings.resolved_primary_provider_kind().is_none()
        {
            return Err(target_error(
                StatusCode::CONFLICT,
                "agent primary provider is not configured",
            ));
        }
        let primary_channel = channel_override
            .map(str::to_owned)
            .or_else(|| {
                if provider_override.is_some() {
                    bindings
                        .selected_channel(provider_override)
                        .or_else(|| bindings.channel_for_provider(provider_override))
                } else {
                    bindings.primary_channel()
                }
            })
            .ok_or_else(|| {
                target_error(
                    StatusCode::CONFLICT,
                    "agent channel is not configured for the requested provider",
                )
            })?;
        let provider = bindings
            .provider_for_request(requested.as_ref(), |channel| {
                channel_identifier_matches(channel, &primary_channel)
            })
            .ok_or_else(|| {
                target_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "channel provider is missing or ambiguous",
                )
            })?;
        if requested.is_some_and(|requested| requested != provider) {
            return Err(target_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "provider override does not match channel binding",
            ));
        }
        let channel_id = crate::config::resolve_channel_alias(&primary_channel)
            .or_else(|| primary_channel.parse::<u64>().ok())
            .filter(|channel| *channel != 0)
            .ok_or_else(|| {
                target_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("agent primary channel is invalid: {primary_channel}"),
                )
            })?;
        Ok(AgentTurnTarget {
            provider,
            primary_channel,
            channel_id,
            thread: None,
        })
    }
}
use crate::services::chat::status::{HealthRegistry, HttpStart, ThreadTurnRuntime};

pub async fn delegation_requester(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    requester: &str,
    delegates: bool,
    channel: Option<&str>,
) -> Result<Option<AgentTurnTarget>, (StatusCode, Json<serde_json::Value>)> {
    let Some(raw) = channel.map(str::trim) else {
        return Ok(None);
    };
    if !delegates {
        return Err(target_error(StatusCode::BAD_REQUEST, "delegation_required"));
    }
    let agent = requester.trim();
    resolve_agent_turn_target(pool, Some(registry), agent, None, Some(raw))
        .await
        .map(Some)
}

async fn turn_running(channel: u64) -> Result<bool, (u16, &'static str)> {
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    let channel = crate::domain::ids::ChannelId::new(channel);
    let Some(handle) = ChannelMailboxRegistry::global_handle(channel) else {
        return Ok(false);
    };
    let state = handle
        .try_snapshot()
        .await
        .map_err(|_| (503, "delegation_state_unavailable"))?;
    Ok(state.active_user_message_id.is_some()
        || state.cancel_token.is_some()
        || state.holds_input())
}

pub async fn delegation_worker(
    pool: &sqlx::PgPool,
    agent: &str,
    prepared: &mut HandoffOrigin,
    own_thread: bool,
    requester_key: Option<&str>,
) -> Result<(Option<ThreadWorker>, Option<String>), (u16, &'static str)> {
    use crate::services::agents::delegation::thread_worker::reuse_thread_worker;
    let Some(request) = &prepared.delegation else {
        return Ok((None, None));
    };
    if own_thread
        && let Some(tx) = &mut prepared.route
        && let Some(worker) = reuse_thread_worker(tx, prepared.metadata.as_ref()).await?
    {
        return Ok((Some(worker), None));
    }
    let key =
        authorize_delegation(pool, agent, request.origin.requester_channel, requester_key).await?;
    Ok((None, key))
}

pub async fn authorize_delegation(
    pool: &sqlx::PgPool,
    agent: &str,
    requester: u64,
    requester_key: Option<&str>,
) -> Result<Option<String>, (u16, &'static str)> {
    use crate::services::agents::delegation::thread_worker::{is_thread_worker, worker_channels};
    let denied = (403, "delegation_worker_cannot_delegate");
    if is_thread_worker(pool, requester)
        .await
        .map_err(|_| (503, "delegation_state_unavailable"))?
    {
        return Err(denied);
    }
    if turn_running(requester).await? {
        return Ok(None);
    }
    for channel in worker_channels(pool, agent, requester_key).await? {
        if turn_running(channel).await? {
            return Err(denied);
        }
    }
    Ok(requester_key.map(str::to_owned))
}

pub async fn handoff_parent_turn_id(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    bindings: Option<&crate::db::agents::AgentChannelBindings>,
    requester: &str,
    requested: Option<&str>,
) -> Option<String> {
    let bindings = bindings?;
    let Some(id) = requested.map(str::trim).filter(|id| !id.is_empty()) else {
        return registry.active_turn_id_for_agent_channels(bindings).await;
    };
    if id.starts_with("discord:") {
        let channel = discord_parent_channel(id)?;
        return channel_override_is_allowed(&channel.to_string(), bindings).then(|| id.to_owned());
    }
    recorded_parent(pool, requester, id, None, false).await
}

fn discord_parent_channel(id: &str) -> Option<u64> {
    let (channel, message) = id.strip_prefix("discord:")?.split_once(':')?;
    let channel = channel.parse::<u64>().ok().filter(|n| *n != 0)?;
    let message = message.parse::<u64>().ok().filter(|n| *n != 0)?;
    (id == crate::db::turns::discord_turn_id(channel, message)).then_some(channel)
}

async fn recorded_parent(
    pool: &sqlx::PgPool,
    requester: &str,
    id: &str,
    channel: Option<u64>,
    channel_proven: bool,
) -> Option<String> {
    if id.chars().any(char::is_control) {
        return None;
    }
    let owned = sqlx::query_scalar::<_, bool>(
        "WITH evidence AS (
            SELECT agent_id, COALESCE(thread_id, channel_id) AS channel_id
              FROM turns WHERE turn_id = $1
            UNION ALL SELECT agent_id, channel_id FROM transcript_records WHERE turn_id = $1
         )
         SELECT ($4 OR EXISTS (SELECT FROM evidence WHERE agent_id = $2
                               AND ($3::text IS NULL OR channel_id = $3)))
            AND ($3 IS NULL OR NOT EXISTS (SELECT FROM evidence WHERE agent_id <> $2))",
    )
    .bind(id)
    .bind(requester.trim())
    .bind(channel.map(|c| c.to_string()))
    .bind(channel_proven)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "could not verify delegation parent");
        false
    });
    owned.then(|| id.to_owned())
}

impl AgentTurnTarget {
    pub async fn handoff_parent_turn_id(
        &self,
        pool: &sqlx::PgPool,
        registry: &HealthRegistry,
        requester: &str,
        requested: Option<&str>,
    ) -> Option<String> {
        let Some(id) = requested.map(str::trim).filter(|id| !id.is_empty()) else {
            return match &self.thread {
                Some(thread) => thread.active_turn_id().await,
                None => {
                    registry
                        .active_turn_id_for_channel(self.channel_id, &self.provider)
                        .await
                }
            };
        };
        let discord = id.starts_with("discord:");
        if discord && discord_parent_channel(id)? != self.channel_id {
            return None;
        }
        recorded_parent(pool, requester, id, Some(self.channel_id), discord).await
    }

    pub fn private(&self) -> bool {
        self.thread.as_ref().is_some_and(|thread| thread.private)
    }

    pub fn logical_channel(&self) -> u64 {
        self.thread
            .as_ref()
            .map_or(self.channel_id, ThreadTurnRuntime::parent_id)
    }

    pub async fn prepare_http_start(
        self,
        registry: &HealthRegistry,
        source: Option<String>,
        metadata: Option<serde_json::Value>,
    ) -> Result<HttpStart, crate::services::chat::HeadlessTurnStartError> {
        let channel_name_hint = (self.thread.is_none()
            && !self.primary_channel.chars().all(|ch| ch.is_ascii_digit()))
        .then_some(self.primary_channel);
        HttpStart::prepare(
            registry,
            crate::domain::ids::ChannelId::new(self.channel_id),
            &self.provider,
            self.thread,
            channel_name_hint,
            source,
            metadata,
        )
        .await
    }
}

pub async fn prepare_start(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    (agent, provider, channel): (&str, Option<&str>, Option<&str>),
    input: (Option<String>, Option<serde_json::Value>),
) -> Result<HttpStart, (StatusCode, String)> {
    let target = resolve_agent_turn_target(pool, Some(registry), agent, provider, channel)
        .await
        .map_err(|(status, body)| (status, body.0.to_string()))?;
    prepare_resolved(registry, target, agent, channel, input).await
}

pub async fn prepare_automatic_http_start(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    agent: &str,
    channel_id: u64,
    prompt: &str,
    mut input: (Option<String>, Option<serde_json::Value>),
) -> Result<HttpStart, (StatusCode, String)> {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::models::auto::{
        ConversationInput, ConversationRoute, resolve_conversation,
    };
    let channel = channel_id.to_string();
    let mut target = resolve_agent_turn_target(pool, Some(registry), agent, None, Some(&channel))
        .await
        .map_err(|(status, body)| (status, body.0.to_string()))?;
    if let Some((status, body)) =
        check_http_start_permission(&mut target, input.1.as_ref(), agent, Some(&channel)).await
    {
        return Err((status, body.0.to_string()));
    }
    let text_allowed = input
        .1
        .as_ref()
        .is_some_and(|metadata| metadata["auto_conversation_text"] == true);
    let route = resolve_conversation(
        pool,
        registry,
        ConversationInput {
            channel: ChannelId::new(channel_id),
            parent: ChannelId::new(target.logical_channel()),
            usual: &target.provider,
            agent,
            text: if text_allowed { prompt } else { "" },
            actor: None,
            message_id: None,
            same_provider_only: false,
            receiver_epoch: None,
        },
    )
    .await
    .map_err(|error| (StatusCode::SERVICE_UNAVAILABLE, error.to_string()))?;
    if matches!(route, ConversationRoute::Stale) {
        return Err((
            StatusCode::CONFLICT,
            "자동 배정 중 대화가 바뀌었어요. 같은 요청을 다시 확인해 주세요.".into(),
        ));
    }
    let target = resolve_agent_turn_target(pool, Some(registry), agent, None, Some(&channel))
        .await
        .map_err(|(status, body)| (status, body.0.to_string()))?;
    if let ConversationRoute::Assigned(assignment) = route {
        if target.provider != assignment.provider {
            return Err((
                StatusCode::CONFLICT,
                "채널 담당이 바뀌었어요. 같은 요청을 다시 확인해 주세요.".into(),
            ));
        }
        input.1.get_or_insert_with(|| serde_json::json!({}))["auto_conversation"] = true.into();
    }
    prepare_resolved(registry, target, agent, Some(&channel), input).await
}

async fn prepare_resolved(
    registry: &HealthRegistry,
    mut target: AgentTurnTarget,
    agent: &str,
    channel: Option<&str>,
    (source, metadata): (Option<String>, Option<serde_json::Value>),
) -> Result<HttpStart, (StatusCode, String)> {
    if let Some((status, body)) =
        check_http_start(&mut target, metadata.as_ref(), agent, channel).await
    {
        return Err((status, body.0.to_string()));
    }
    target
        .prepare_http_start(registry, source, metadata)
        .await
        .map_err(|error| {
            use crate::services::chat::HeadlessTurnStartError::InvalidTarget;
            let status = match error {
                InvalidTarget(_) => StatusCode::UNPROCESSABLE_ENTITY,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            };
            (status, error.to_string())
        })
}

#[async_trait::async_trait]
impl RequesterWaker for HealthRegistry {
    async fn refresh_routine_cards(&self, pool: &sqlx::PgPool) -> Result<bool, String> {
        crate::services::chat::delegation_card::refresh_routine_cards(self, pool)
            .await
            .map_err(|error| error.to_string())
    }

    async fn edit(
        &self,
        origin: &crate::services::agents::delegation::DelegationOrigin,
        worker: u64,
        details: &serde_json::Value,
    ) -> Result<(), String> {
        (self.bots.edit_delegation)(self, origin, worker, details).await
    }
    async fn wake(&self, pool: &sqlx::PgPool, wake: RequesterWake) -> Result<WakeOutcome, String> {
        let refused = |(status, error): (StatusCode, String)| format!("{status}: {error}");
        let metadata = start_metadata(None, Some(wake.origin_id.clone()), None)
            .map_err(|(status, body)| refused((status, body.0.to_string())))?;
        let metadata = Some(InterruptPolicy::NextTurn.place(metadata)?);
        let channel = wake.channel.to_string();
        let channel = Some(channel.as_str());
        let agent = wake.requester_agent.as_str();
        let target = match resolve_agent_turn_target(pool, Some(self), agent, None, channel).await {
            Ok(target) => target,
            Err((StatusCode::NOT_FOUND | StatusCode::FORBIDDEN, _)) => {
                return Ok(WakeOutcome::TargetUnavailable);
            }
            Err((status, body)) => return Err(refused((status, body.0.to_string()))),
        };
        let input = (Some("delegation-wake".to_owned()), metadata);
        let start = prepare_resolved(self, target, agent, channel, input)
            .await
            .map_err(refused)?;
        if start.previous(pool, &wake.origin_id).await?.is_none() {
            start
                .start(wake.prompt)
                .await
                .map_err(|error| error.to_string())?;
        }
        Ok(WakeOutcome::Submitted)
    }
}

pub async fn resolve_agent_turn_target(
    pool: &sqlx::PgPool,
    registry: Option<&HealthRegistry>,
    id: &str,
    provider_override: Option<&str>,
    channel_override: Option<&str>,
) -> Result<AgentTurnTarget, (StatusCode, Json<serde_json::Value>)> {
    match crate::services::agents::query::agent_exists_pg(pool, id).await {
        Ok(true) => {}
        Ok(false) => return Err(target_error(StatusCode::NOT_FOUND, "agent not found")),
        Err(error) => {
            return Err(target_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("query: {error}"),
            ));
        }
    }

    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, id).await;
    let Some(mut bindings) = bindings.map_err(|_| {
        target_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "channel bindings unavailable",
        )
    })?
    else {
        let error = "agent channel binding not found";
        return Err(target_error(StatusCode::NOT_FOUND, error));
    };

    let thread = channel_override.filter(|raw| !channel_override_is_allowed(raw, &bindings));
    if bindings.sole_channel().is_some()
        && let Some(channel) = thread
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|id| *id != 0)
    {
        let choice = crate::db::agents::channel_selection(pool, channel)
            .await
            .map_err(|_| {
                target_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "thread selection unavailable",
                )
            })?;
        bindings.previous = choice.as_ref().and_then(|(_, previous)| previous.clone());
        if let Some((selected, _)) = choice {
            bindings.selected = Some(selected);
        }
    }
    if let Some(raw) = thread {
        return thread::resolve(registry, &bindings, id, provider_override, raw).await;
    }
    resolve_direct_bound_target(&bindings, id, provider_override, channel_override)
}

pub fn start_metadata(
    metadata: Option<serde_json::Value>,
    origin_id: Option<String>,
    dm_user_id: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    use crate::services::agents::input_result::start_metadata_with_origin;
    if dm_user_id.is_some() {
        return Err(target_error(
            StatusCode::BAD_REQUEST,
            "unsupported dm_user_id",
        ));
    }
    if metadata.as_ref().is_some_and(|value| {
        !value.is_object()
            || value.get("human_input").is_some_and(|human| {
                !human.is_object() || human.get("origin_id").is_some_and(|id| !id.is_string())
            })
    }) {
        return Err(target_error(StatusCode::BAD_REQUEST, "invalid metadata"));
    }
    let nested = metadata
        .as_ref()
        .and_then(|value| value.pointer("/human_input/origin_id"))
        .and_then(serde_json::Value::as_str);
    let origin = origin_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .or(nested)
        .map(str::to_owned);
    start_metadata_with_origin(metadata, origin.as_deref())
        .map_err(|error| target_error(StatusCode::BAD_REQUEST, error))
}

pub async fn check_http_start_permission(
    target: &mut AgentTurnTarget,
    metadata: Option<&serde_json::Value>,
    agent: &str,
    raw: Option<&str>,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    check_http_start_permission_until(target, metadata, agent, raw, deadline).await
}

async fn check_http_start_permission_until(
    target: &mut AgentTurnTarget,
    metadata: Option<&serde_json::Value>,
    agent: &str,
    raw: Option<&str>,
    deadline: tokio::time::Instant,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let thread = target.thread.as_mut()?;
    let raw = raw.unwrap_or_default();
    if thread.archived_or_locked {
        return Some(target_error(
            StatusCode::FORBIDDEN,
            format!("thread {raw} is archived or locked"),
        ));
    }
    match tokio::time::timeout_at(deadline, thread.start_allowed()).await {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => {
            return Some(target_error(
                StatusCode::FORBIDDEN,
                format!("channel override {raw} is not allowed for agent {agent}"),
            ));
        }
        _ => return Some(thread::parent_unverified()),
    }
    if ["routine_id", "routine_run_id", "routine_run_mode"]
        .iter()
        .any(|key| metadata.is_some_and(|value| value.get(*key).is_some()))
    {
        return Some(target_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "thread input cannot select a separate execution",
        ));
    }
    None
}

pub async fn check_http_start(
    target: &mut AgentTurnTarget,
    metadata: Option<&serde_json::Value>,
    agent: &str,
    raw: Option<&str>,
) -> Option<(StatusCode, Json<serde_json::Value>)> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    if let Some(refused) =
        check_http_start_permission_until(target, metadata, agent, raw, deadline).await
    {
        return Some(refused);
    }
    let thread = target.thread.as_mut()?;
    let ready = tokio::time::timeout_at(deadline, thread.wait_start_ready())
        .await
        .unwrap_or(Err("thread_output_unready"));
    if let Err(error) = ready {
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(
                json!({"ok":false,"status":"thread_execution_unavailable", "error":error,"retryable":true}),
            ),
        ));
    }
    None
}

pub fn turn_presence(
    bindings: &crate::db::agents::AgentChannelBindings,
    id: &str,
) -> (Option<u64>, serde_json::Value) {
    let channel = resolve_direct_bound_target(bindings, id, None, None)
        .ok()
        .map(|target| target.channel_id);
    let presence = channel.and_then(crate::services::chat::status::turn_presence_status);
    (channel, presence.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::provider::ProviderKind;

    #[test]
    fn agent_turn_channel_override_selects_its_provider_and_rejects_mismatch() {
        let bindings = crate::db::agents::AgentChannelBindings {
            provider: Some("codex".into()),
            discord_channel_id: Some("101".into()),
            discord_channel_cc: Some("101".into()),
            discord_channel_cdx: Some("102".into()),
            discord_channel_alt: Some("103".into()),
            ..Default::default()
        };
        for (channel, explicit, expected) in [
            (None, None, ProviderKind::Codex),
            (Some("101"), None, ProviderKind::Claude),
            (Some("00101"), None, ProviderKind::Claude),
            (Some("102"), None, ProviderKind::Codex),
            (Some("103"), None, ProviderKind::Codex),
            (Some("101"), Some("claude"), ProviderKind::Claude),
            (None, Some("claude"), ProviderKind::Claude),
        ] {
            let target = resolve_direct_bound_target(&bindings, "dual", explicit, channel)
                .ok()
                .unwrap();
            assert_eq!(
                target.provider, expected,
                "channel={channel:?} explicit={explicit:?}"
            );
            if let Some(channel) = channel {
                assert_eq!(target.channel_id, channel.parse::<u64>().unwrap());
            }
        }
        let err = resolve_direct_bound_target(&bindings, "dual", Some("codex"), Some("101"))
            .err()
            .unwrap();
        assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
        let err = resolve_direct_bound_target(&bindings, "dual", None, Some("999"))
            .err()
            .unwrap();
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        let empty = crate::db::agents::AgentChannelBindings::default();
        let err = resolve_direct_bound_target(&empty, "unbound", None, None)
            .err()
            .unwrap();
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert_eq!(err.1.0["error"], "agent primary provider is not configured");
        let mut ambiguous = bindings.clone();
        ambiguous.discord_channel_cdx = Some("101".into());
        assert_eq!(
            resolve_direct_bound_target(&ambiguous, "dual", None, Some("101"))
                .err()
                .unwrap()
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        for provider in ["claude", "codex", "antigravity"] {
            let single = crate::db::agents::AgentChannelBindings {
                provider: Some(provider.into()),
                discord_channel_id: Some("201".into()),
                ..Default::default()
            };
            let target = resolve_direct_bound_target(&single, "single", None, Some("201"))
                .ok()
                .unwrap();
            assert_eq!(target.provider.as_str(), provider);
        }
    }
}
