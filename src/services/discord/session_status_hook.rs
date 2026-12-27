use std::sync::Arc;

use poise::serenity_prelude as serenity;
use tracing::Instrument;

use super::session_canonical_identity::HookCanonicalIdentity;
use super::{RoleBinding, SharedData};
use crate::domain::provider::ProviderKind;

#[derive(Default)]
pub(super) struct StatusHookTarget<'a> {
    pub(super) canonical: Option<HookCanonicalIdentity<'a>>,
    pub(super) turn_nonce: Option<&'a str>,
}

pub struct TurnTerminalStatus<'a> {
    pub session_key: Option<&'a str>,
    pub name: Option<&'a str>,
    pub model: Option<&'a str>,
    pub status: &'a str,
    pub provider: &'a ProviderKind,
    pub session_info: Option<&'a str>,
    pub tokens: Option<u64>,
    pub cwd: Option<&'a str>,
    pub thread_channel_id: Option<u64>,
    pub channel_id: Option<serenity::ChannelId>,
    pub agent_id: Option<&'a str>,
    pub turn_nonce: Option<&'a str>,
}

pub(super) async fn post_status(
    session_key: &str,
    name: Option<&str>,
    model: Option<&str>,
    status: &str,
    provider: &ProviderKind,
    session_info: Option<&str>,
    tokens: Option<u64>,
    cwd: Option<&str>,
    thread_channel_id: Option<u64>,
    channel_id: Option<serenity::ChannelId>,
    agent_id: Option<&str>,
    target: StatusHookTarget<'_>,
) {
    let StatusHookTarget {
        canonical,
        turn_nonce,
    } = target;
    let status = crate::db::session_status::normalize_incoming_session_status(Some(status));
    let channel_id_string = channel_id.map(|id| id.get().to_string());
    let body = crate::services::dispatched_sessions::HookSessionBody {
        session_key: session_key.to_string(),
        instance_id: None,
        agent_id: agent_id.map(str::to_string),
        status: Some(status.to_string()),
        provider: Some(provider.as_str().to_string()),
        session_info: session_info.map(str::to_string),
        name: clean_nonempty(name).map(str::to_string),
        model: clean_nonempty(model)
            .filter(|value| !value.eq_ignore_ascii_case(provider.as_str()))
            .map(str::to_string),
        tokens,
        cwd: clean_nonempty(cwd).map(str::to_string),
        thread_channel_id: thread_channel_id.map(|id| id.to_string()),
        claude_session_id: None,
        session_id: None,
        channel_id: channel_id_string.clone(),
        parent_channel_id: channel_id
            .and_then(super::session_runtime::known_thread_parent)
            .map(|id| id.to_string()),
        identity_kind: canonical.map(|identity| identity.identity_kind.to_string()),
        discord_token_hash: canonical.map(|identity| identity.discord_token_hash.to_string()),
        turn_start_nonce: None,
        dispatched_origin: None,
    };

    let span = crate::logging::session_span(
        "session_status_hook_post",
        agent_id,
        channel_id_string.map(std::borrow::Cow::Owned),
        Some(session_key),
    );
    async {
        let result = match turn_nonce {
            Some(nonce) => super::internal_api::hook_session_terminal(body, nonce).await,
            None => super::internal_api::hook_session(body).await,
        };
        if let Err(err) = result {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!("  [{ts}] ⚠ ADK session POST failed: {err}");
        }
    }
    .instrument(span)
    .await;
}

fn clean_nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

pub async fn post_canonical(
    session_key: Option<&str>,
    name: Option<&str>,
    model: Option<&str>,
    status: &str,
    provider: &ProviderKind,
    session_info: Option<&str>,
    tokens: Option<u64>,
    cwd: Option<&str>,
    thread_channel_id: Option<u64>,
    channel_id: Option<serenity::ChannelId>,
    agent_id: Option<&str>,
    token_hash: &str,
    scheduled_snapshot: bool,
    _api_port: u16,
) {
    let Some(session_key) = session_key else {
        return;
    };
    let canonical = super::session_canonical_identity::identity_for_session_key(
        session_key,
        provider,
        token_hash,
        scheduled_snapshot,
    );
    post_status(
        session_key,
        name,
        model,
        status,
        provider,
        session_info,
        tokens,
        cwd,
        thread_channel_id,
        channel_id,
        agent_id,
        StatusHookTarget {
            canonical,
            ..Default::default()
        },
    )
    .await;
}

pub async fn post_channel_turn(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    session_key: Option<&str>,
    name: Option<&str>,
    model: Option<&str>,
    provider: &ProviderKind,
    session_info: &str,
    cwd: &str,
    status: &str,
    thread_channel_id: Option<u64>,
    role_binding: Option<&RoleBinding>,
) {
    post_canonical(
        session_key,
        name,
        model,
        status,
        provider,
        Some(session_info),
        None,
        Some(cwd),
        thread_channel_id,
        Some(channel_id),
        role_binding.map(|binding| binding.role_id.as_str()),
        &shared.token_hash,
        false,
        shared.api_port,
    )
    .await;
}

pub async fn post_turn_terminal(request: TurnTerminalStatus<'_>) {
    let Some(session_key) = request.session_key else {
        return;
    };
    post_status(
        session_key,
        request.name,
        request.model,
        request.status,
        request.provider,
        request.session_info,
        request.tokens,
        request.cwd,
        request.thread_channel_id,
        request.channel_id,
        request.agent_id,
        StatusHookTarget {
            turn_nonce: request.turn_nonce,
            ..Default::default()
        },
    )
    .await;
}
