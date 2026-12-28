use super::id_bridge::{self, sdk_channel, sdk_message};
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::discord::outbound::rest::{channel, discord_request};
use poise::serenity_prelude as serenity;
use serenity::http::{LightMethod, Request, Route};

use crate::logging::intake_stage::{Reaction, defer_reaction};
use std::time::Instant;

use crate::domain::human_input::is_real_discord_message_id_value;
use crate::domain::outbound::result::DeliveryResult;

pub fn own_reactions(message: &serenity::Message) -> Vec<String> {
    let own = message.reactions.iter().filter(|reaction| reaction.me);
    own.filter_map(|reaction| match &reaction.reaction_type {
        serenity::ReactionType::Unicode(name) => Some(name.clone()),
        _ => None,
    })
    .collect()
}

pub(in crate::services::discord) fn reaction_failure(
    status: Option<u16>,
    reason: String,
) -> DeliveryResult {
    let unsent = false;
    if status.is_some_and(super::placeholder_sweeper::is_permanent_message_gone_status) {
        DeliveryResult::PermanentFailure { reason, unsent }
    } else {
        DeliveryResult::TransientFailure { reason, unsent }
    }
}

#[derive(Clone, Copy)]
pub(in crate::services::discord) struct ReactionRequest<'a> {
    pub emoji: char,
    pub add: bool,
    pub source: &'a str,
    pub observe: bool,
}

fn parent_retry_failure_status(
    _initial_status: Option<u16>,
    final_status: Option<u16>,
) -> Option<u16> {
    final_status
}

#[cfg(test)]
pub(in crate::services::discord) fn test_parent_retry_failure_status(
    initial_status: Option<u16>,
    final_status: Option<u16>,
) -> Option<u16> {
    parent_retry_failure_status(initial_status, final_status)
}

#[derive(Clone, Debug)]
pub(in crate::services::discord) struct ReactionLifecycleError {
    message: String,
    status: Option<u16>,
}

impl ReactionLifecycleError {
    pub(in crate::services::discord) fn status(&self) -> Option<u16> {
        self.status
    }

    pub(in crate::services::discord) fn from_serenity(error: serenity::Error) -> Self {
        let status = match &error {
            serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
                Some(response.status_code.as_u16())
            }
            _ => None,
        };
        Self {
            message: error.to_string(),
            status,
        }
    }

    fn with_parent_retry_error(self, parent_channel_id: ChannelId, second: Self) -> Self {
        let status = parent_retry_failure_status(self.status, second.status);
        Self {
            message: format!(
                "{}; parent-channel retry in {} failed: {}",
                self, parent_channel_id, second
            ),
            status,
        }
    }
}

impl std::fmt::Display for ReactionLifecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl ReactionRequest<'_> {
    fn label(self) -> &'static str {
        if self.add { "add" } else { "remove" }
    }

    fn record(
        self,
        at: (ChannelId, ChannelId, MessageId),
        stage: &'static str,
        result: &'static str,
        started: Option<Instant>,
    ) {
        if self.observe && self.add {
            let (channel, target_channel, message) = at;
            defer_reaction(
                message.get(),
                stage,
                started.map(|time| time.elapsed().as_millis() as u64),
                Reaction {
                    channel: channel.get(),
                    target_channel: target_channel.get(),
                    emoji: self.emoji,
                    result,
                },
            );
        }
    }
}

fn failure_class(error: &ReactionLifecycleError) -> &'static str {
    match error.status() {
        Some(403) => "forbidden",
        Some(404) => "not_found",
        Some(429) => "rate_limited",
        Some(_) => "http_error",
        None => "transport_error",
    }
}

pub(in crate::services::discord) async fn try_reaction_raw_once_on_channel_detailed(
    http: &serenity::Http,
    at: (ChannelId, ChannelId, MessageId),
    request: ReactionRequest<'_>,
) -> Result<(), ReactionLifecycleError> {
    let (_, channel_id, message_id) = at;
    if !is_real_discord_message_id_value(message_id.get()) {
        tracing::debug!(
            channel_id = channel_id.get(),
            message = message_id.get(),
            emoji = %request.emoji,
            action = request.label(),
            "discord reaction skipped for non-Discord/synthetic message id"
        );
        return Ok(());
    }
    let reaction = serenity::ReactionType::Unicode(request.emoji.to_string());
    request.record(at, "reaction_attempt", "started", None);
    let started = request.observe.then(Instant::now);
    let route = Route::ChannelMessageReactionMe {
        channel_id: sdk_channel(channel_id),
        message_id: sdk_message(message_id),
        reaction: &reaction.as_data(),
    };
    let method = if request.add {
        LightMethod::Put
    } else {
        LightMethod::Delete
    };
    let result = discord_request(http, Request::new(route, method), "reaction")
        .await
        .map(drop)
        .map_err(ReactionLifecycleError::from_serenity);
    match &result {
        Ok(()) => {
            request.record(at, "reaction_ack", "success", started);
            if request.emoji == '⏳' {
                request.record(at, "hourglass", "success", started);
            }
        }
        Err(error) => request.record(at, "reaction_result", failure_class(error), started),
    }
    tracing::info!(
        channel_id = channel_id.get(),
        message_id = message_id.get(),
        source = request.source,
        emoji = %request.emoji,
        action = request.label(),
        success = result.is_ok(),
        status = result.as_ref().err().and_then(ReactionLifecycleError::status),
        "discord reaction request"
    );
    result
}

async fn thread_parent_channel_from_http(
    http: &serenity::Http,
    channel_id: ChannelId,
) -> Option<ChannelId> {
    let channel = channel(http, channel_id, "read").await.ok()?.guild()?;
    let is_thread = super::session_runtime::is_actual_thread_kind(channel.kind);
    (id_bridge::channel_id(channel.id) == channel_id && is_thread)
        .then_some(channel.parent_id)
        .flatten()
        .map(id_bridge::channel_id)
        .filter(|parent| *parent != channel_id)
}

pub(in crate::services::discord) async fn try_reaction_raw_on_channel_detailed(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    request: ReactionRequest<'_>,
) -> Result<(), ReactionLifecycleError> {
    match try_reaction_raw_once_on_channel_detailed(
        http,
        (channel_id, channel_id, message_id),
        request,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(first_error) => {
            let started = request.observe.then(Instant::now);
            let parent = thread_parent_channel_from_http(http, channel_id).await;
            request.record(
                (channel_id, parent.unwrap_or(channel_id), message_id),
                "reaction_parent_lookup",
                if parent.is_some() {
                    "found"
                } else {
                    "unavailable"
                },
                started,
            );
            if let Some(parent_channel_id) = parent {
                tracing::debug!(
                    channel_id = channel_id.get(),
                    parent_channel = parent_channel_id.get(),
                    message = message_id.get(),
                    emoji = %request.emoji,
                    action = request.label(),
                    error = %first_error,
                    "discord reaction retrying against thread parent channel"
                );
                try_reaction_raw_once_on_channel_detailed(
                    http,
                    (channel_id, parent_channel_id, message_id),
                    request,
                )
                .await
                .map_err(|second_error| {
                    first_error.with_parent_retry_error(parent_channel_id, second_error)
                })
            } else {
                Err(first_error)
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) async fn try_add_reaction_raw_detailed(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    source: &'static str,
) -> Result<(), ReactionLifecycleError> {
    let request = ReactionRequest {
        emoji,
        add: true,
        source,
        observe: emoji == '➕',
    };
    crate::logging::intake_stage::after(try_reaction_raw_on_channel_detailed(
        http, channel_id, message_id, request,
    ))
    .await
}

#[cfg(test)]
mod tests {
    use crate::domain::ids::{ChannelId, MessageId};

    #[tokio::test]
    async fn intake_start_retries_the_verified_discord_thread_parent() {
        use crate::services::discord::{
            make_shared_data_for_tests,
            test_fixtures::discord_http::MockDiscord,
            turn_view_reconciler::{TurnViewIdentity, TurnViewOwner, TurnViewTarget},
        };
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use std::sync::{Arc, Mutex};

        let shared = make_shared_data_for_tests();
        let parent = ChannelId::new(940_000_000_009_106);
        let thread = ChannelId::new(parent.get() + 1);
        let message = MessageId::new(parent.get() + 2);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let discord = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                seen.lock().unwrap().push(format!("{method} {path}"));
                Some(if method == "GET" && path.ends_with(&format!("/channels/{thread}")) {
                    (
                        200,
                        serde_json::json!({"id":thread.to_string(),"guild_id":"1","type":11,"name":"test-thread","parent_id":parent.to_string()}),
                    )
                } else if path.contains(&format!("/channels/{thread}/")) {
                    (
                        403,
                        serde_json::json!({"code": 50013, "message": "Missing Permissions"}),
                    )
                } else {
                    (204, serde_json::Value::Null)
                })
            })),
            WAIT_CAP,
        )
        .await;
        let reconciler = &shared.turn_view_reconciler;
        reconciler.use_test_reaction_http(discord.http.clone());
        let delivered = await_within(
            reconciler.note_turn_started(
                &shared,
                TurnViewTarget::intake_user_message(thread, message),
                TurnViewOwner::for_message(thread, message, 1),
                TurnViewIdentity::IntakeShared,
                "test_dispatch_retry",
            ),
            WAIT_CAP,
        )
        .await;
        assert_eq!(
            *calls.lock().unwrap(),
            [
                format!(
                    "PUT /api/v10/channels/{thread}/messages/{message}/reactions/%E2%8F%B3/@me"
                ),
                format!("GET /api/v10/channels/{thread}"),
                format!(
                    "PUT /api/v10/channels/{parent}/messages/{message}/reactions/%E2%8F%B3/@me"
                ),
            ]
        );
        assert!(delivered);
    }

    #[test]
    fn real_discord_message_id_guard_rejects_synthetic_ranges() {
        assert!(!super::is_real_discord_message_id_value(0));
        assert!(!super::is_real_discord_message_id_value(99));
        assert!(!super::is_real_discord_message_id_value(99_999_999_999_999));
        assert!(!super::is_real_discord_message_id_value(
            super::super::INTERNAL_MESSAGE_ID_START
        ));
        assert!(super::is_real_discord_message_id_value(100_000_000_000_000));
        assert!(super::is_real_discord_message_id_value(940_000_000_000_108));
    }
}
