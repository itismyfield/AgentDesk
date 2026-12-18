use poise::serenity_prelude as serenity;
use serenity::ChannelId;

use super::SharedData;
use crate::logging::intake_stage::{Reaction, defer_reaction};
use std::time::Instant;

const MIN_REAL_DISCORD_MESSAGE_ID: u64 = 100_000_000_000_000;

/// Synthetic ids, including external input keys, have no Discord message to react on.
pub fn is_real_discord_message_id_value(id: u64) -> bool {
    id >= MIN_REAL_DISCORD_MESSAGE_ID && crate::services::tui_input::input_key::is_discord_key(id)
}

pub fn is_real_discord_message_id(message_id: serenity::MessageId) -> bool {
    is_real_discord_message_id_value(message_id.get())
}

pub(in crate::services::discord) fn reaction_target_channel_from_thread_parents<I>(
    channel_id: ChannelId,
    thread_parents: I,
) -> ChannelId
where
    I: IntoIterator<Item = (ChannelId, ChannelId)>,
{
    thread_parents
        .into_iter()
        .find_map(|(parent, thread)| (thread == channel_id).then_some(parent))
        .unwrap_or(channel_id)
}

pub(in crate::services::discord) fn reaction_target_channel_for_shared(
    shared: &SharedData,
    channel_id: ChannelId,
) -> ChannelId {
    reaction_target_channel_from_thread_parents(
        channel_id,
        shared
            .dispatch
            .thread_parents
            .iter()
            .map(|entry| (*entry.key(), *entry.value())),
    )
}

#[derive(Clone, Copy)]
pub(in crate::services::discord) struct ReactionRequest {
    pub emoji: char,
    pub add: bool,
    pub source: &'static str,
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
    discord_code: Option<isize>,
}

impl ReactionLifecycleError {
    pub(in crate::services::discord) fn status(&self) -> Option<u16> {
        self.status
    }

    pub(in crate::services::discord) fn is_unknown_channel(&self) -> bool {
        self.status == Some(404) && self.discord_code == Some(10_003)
    }

    pub(in crate::services::discord) fn from_serenity(error: serenity::Error) -> Self {
        let (status, discord_code) = match &error {
            serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => (
                Some(response.status_code.as_u16()),
                Some(response.error.code),
            ),
            _ => (None, None),
        };
        Self {
            message: error.to_string(),
            status,
            discord_code,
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
            discord_code: second.discord_code,
        }
    }

    fn with_dispatch_parent_retry_error(self, target_channel_id: ChannelId, second: Self) -> Self {
        let status = parent_retry_failure_status(self.status, second.status);
        Self {
            message: format!(
                "{}; dispatch-parent retry in {} failed: {}",
                self, target_channel_id, second
            ),
            status,
            discord_code: second.discord_code,
        }
    }
}

impl std::fmt::Display for ReactionLifecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl ReactionRequest {
    fn label(self) -> &'static str {
        if self.add { "add" } else { "remove" }
    }

    fn record(
        self,
        at: (ChannelId, ChannelId, serenity::MessageId),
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

async fn apply_reaction_action_detailed(
    http: &serenity::Http,
    at: (ChannelId, ChannelId, serenity::MessageId),
    request: ReactionRequest,
) -> Result<(), ReactionLifecycleError> {
    let (_, channel_id, message_id) = at;
    let reaction = serenity::ReactionType::Unicode(request.emoji.to_string());
    request.record(at, "reaction_attempt", "started", None);
    let started = request.observe.then(Instant::now);
    let result = if request.add {
        channel_id.create_reaction(http, message_id, reaction).await
    } else {
        channel_id
            .delete_reaction(http, message_id, None, reaction)
            .await
    }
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
    let channel = channel_id.to_channel(http).await.ok()?.guild()?;
    let is_thread = matches!(
        channel.kind,
        serenity::ChannelType::NewsThread
            | serenity::ChannelType::PublicThread
            | serenity::ChannelType::PrivateThread
    );
    is_thread.then_some(channel.parent_id).flatten()
}

pub(in crate::services::discord) async fn try_reaction_raw_once_on_channel_detailed(
    http: &serenity::Http,
    at: (ChannelId, ChannelId, serenity::MessageId),
    request: ReactionRequest,
) -> Result<(), ReactionLifecycleError> {
    let (_, channel_id, message_id) = at;
    if !is_real_discord_message_id(message_id) {
        tracing::debug!(
            channel_id = channel_id.get(),
            message = message_id.get(),
            emoji = %request.emoji,
            action = request.label(),
            "discord reaction skipped for non-Discord/synthetic message id"
        );
        return Ok(());
    }
    apply_reaction_action_detailed(http, at, request).await
}

async fn try_reaction_raw_on_channel_detailed(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: serenity::MessageId,
    request: ReactionRequest,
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
            let parent = thread_parent_channel_from_http(http, channel_id)
                .await
                .filter(|parent| *parent != channel_id);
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

pub(in crate::services::discord) async fn try_reaction_raw_with_shared_detailed(
    http: &serenity::Http,
    shared: &SharedData,
    channel_id: ChannelId,
    message_id: serenity::MessageId,
    request: ReactionRequest,
) -> Result<(), ReactionLifecycleError> {
    let target_channel_id = reaction_target_channel_for_shared(shared, channel_id);
    if target_channel_id == channel_id {
        return try_reaction_raw_on_channel_detailed(http, channel_id, message_id, request).await;
    }

    match try_reaction_raw_once_on_channel_detailed(
        http,
        (channel_id, channel_id, message_id),
        request,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(first_error) => {
            request.record(
                (channel_id, target_channel_id, message_id),
                "reaction_parent_lookup",
                "recorded_parent",
                None,
            );
            tracing::debug!(
                channel_id = channel_id.get(),
                target_channel = target_channel_id.get(),
                message = message_id.get(),
                emoji = %request.emoji,
                action = request.label(),
                error = %first_error,
                "discord reaction retrying against dispatch thread parent channel"
            );
            try_reaction_raw_once_on_channel_detailed(
                http,
                (channel_id, target_channel_id, message_id),
                request,
            )
            .await
            .map_err(|second_error| {
                first_error.with_dispatch_parent_retry_error(target_channel_id, second_error)
            })
        }
    }
}

pub(in crate::services::discord) async fn try_add_reaction_raw_detailed(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: serenity::MessageId,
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
    use poise::serenity_prelude::{ChannelId, MessageId};

    #[test]
    fn dispatch_thread_reaction_targets_parent_channel() {
        let parent = ChannelId::new(123_450_000_000_000_001);
        let thread = ChannelId::new(123_450_000_000_000_002);
        let other_parent = ChannelId::new(123_450_000_000_000_003);
        let other_thread = ChannelId::new(123_450_000_000_000_004);

        let target = super::reaction_target_channel_from_thread_parents(
            thread,
            [(other_parent, other_thread), (parent, thread)],
        );

        assert_eq!(target, parent);
        assert_eq!(
            super::reaction_target_channel_from_thread_parents(parent, [(parent, thread)]),
            parent,
            "non-thread parent channels must stay unchanged"
        );
    }

    #[tokio::test]
    async fn intake_start_retries_the_dispatch_parent_without_channel_lookup() {
        use crate::services::discord::{
            make_shared_data_for_tests,
            test_fixtures::discord_http::MockDiscord,
            turn_view_reconciler::{TurnViewIdentity, TurnViewOwner, TurnViewTarget},
        };
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use std::sync::{Arc, Mutex};

        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = make_shared_data_for_tests();
        let parent = ChannelId::new(940_000_000_009_106);
        let thread = ChannelId::new(parent.get() + 1);
        let message = MessageId::new(parent.get() + 2);
        shared.dispatch.thread_parents.insert(parent, thread);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let discord = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                seen.lock().unwrap().push(format!("{method} {path}"));
                Some(if path.contains(&format!("/channels/{thread}/")) {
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
            [thread, parent].map(|channel| {
                format!(
                    "PUT /api/v10/channels/{channel}/messages/{message}/reactions/%E2%8F%B3/@me"
                )
            })
        );
        assert!(delivered);
    }

    #[test]
    fn real_discord_message_id_guard_rejects_synthetic_ranges() {
        assert!(!super::is_real_discord_message_id_value(0));
        assert!(!super::is_real_discord_message_id(MessageId::new(99)));
        assert!(!super::is_real_discord_message_id(MessageId::new(
            99_999_999_999_999
        )));
        assert!(!super::is_real_discord_message_id(MessageId::new(
            super::super::INTERNAL_MESSAGE_ID_START
        )));
        assert!(super::is_real_discord_message_id(MessageId::new(
            100_000_000_000_000
        )));
        assert!(super::is_real_discord_message_id(MessageId::new(
            940_000_000_000_108
        )));
    }
}
