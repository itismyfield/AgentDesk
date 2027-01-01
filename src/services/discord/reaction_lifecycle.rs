use super::ids::{self, sdk_channel, sdk_message};
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::outbound::rest::{channel, discord_request};
use poise::serenity_prelude as serenity;
use serenity::http::{LightMethod, Request, Route};

use crate::logging::intake_stage::{Reaction, defer_reaction};
use std::time::Instant;

use super::placeholder_sweeper::is_permanent_message_gone_status;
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

pub(in crate::services::chat) fn reaction_failure(
    status: ReactionStatus,
    reason: String,
) -> DeliveryResult {
    let unsent = false;
    if status.thread_archived || status.http.is_some_and(is_permanent_message_gone_status) {
        DeliveryResult::PermanentFailure { reason, unsent }
    } else {
        DeliveryResult::TransientFailure { reason, unsent }
    }
}

#[derive(Clone, Copy)]
pub(in crate::services::chat) struct ReactionRequest<'a> {
    pub emoji: char,
    pub add: bool,
    pub source: &'a str,
    pub observe: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(in crate::services::chat) struct ReactionStatus {
    http: Option<u16>,
    thread_archived: bool,
}

#[derive(Clone, Debug)]
pub(in crate::services::chat) struct ReactionLifecycleError {
    message: String,
    status: ReactionStatus,
}

impl ReactionLifecycleError {
    pub(in crate::services::chat) fn status(&self) -> ReactionStatus {
        self.status
    }

    pub(in crate::services::chat) fn from_serenity(error: serenity::Error) -> Self {
        let status = match &error {
            serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
                ReactionStatus {
                    http: Some(response.status_code.as_u16()),
                    thread_archived: super::http::is_archived_thread(&error),
                }
            }
            _ => ReactionStatus::default(),
        };
        Self {
            message: error.to_string(),
            status,
        }
    }

    fn with_parent_retry_error(self, parent_channel_id: ChannelId, second: Self) -> Self {
        Self {
            message: format!(
                "{}; parent-channel retry in {} failed: {}",
                self, parent_channel_id, second
            ),
            status: second.status,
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
    match error.status.http {
        Some(403) => "forbidden",
        Some(404) => "not_found",
        Some(429) => "rate_limited",
        Some(_) => "http_error",
        None => "transport_error",
    }
}

pub(in crate::services::chat) async fn try_reaction_raw_once_on_channel_detailed(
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
        status = result.as_ref().err().and_then(|error| error.status.http),
        "discord reaction request"
    );
    result
}

async fn thread_parent_channel_from_http(
    http: &serenity::Http,
    channel_id: ChannelId,
) -> Option<ChannelId> {
    let channel = channel(http, channel_id, "read").await.ok()?.guild()?;
    let is_thread = crate::services::chat::ids::is_actual_thread_kind(channel.kind);
    (ids::channel_id(channel.id) == channel_id && is_thread)
        .then_some(channel.parent_id)
        .flatten()
        .map(ids::channel_id)
        .filter(|parent| *parent != channel_id)
}

pub(in crate::services::chat) async fn try_reaction_raw_on_channel_detailed(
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
        Err(error) if error.status.thread_archived => Err(error),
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
pub(in crate::services::chat) async fn try_add_reaction_raw_detailed(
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
#[path = "reaction_lifecycle/tests"]
pub(super) mod tests {
    use super::{ReactionLifecycleError, ReactionStatus};
    use crate::domain::ids::{ChannelId, MessageId};

    pub(in crate::services::chat) fn parent_transport_failure() -> super::DeliveryResult {
        let denied = ReactionLifecycleError {
            message: "Missing Permissions".into(),
            status: ReactionStatus {
                http: Some(403),
                thread_archived: false,
            },
        };
        let offline =
            ReactionLifecycleError::from_serenity(super::serenity::Error::Other("offline"));
        let error = denied.with_parent_retry_error(ChannelId::new(1), offline);
        super::reaction_failure(error.status(), error.to_string())
    }

    #[tokio::test]
    async fn intake_start_retries_the_verified_discord_thread_parent() {
        use crate::services::chat::discord_fixture::make_shared_data_for_tests;
        use crate::services::chat::{
            marks::{TurnViewIdentity, TurnViewOwner, TurnViewTarget},
            test_fixtures::discord_http::MockDiscord,
        };
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use std::sync::Arc;

        let shared = make_shared_data_for_tests();
        let parent = ChannelId::new(940_000_000_009_106);
        let thread = ChannelId::new(parent.get() + 1);
        let message = MessageId::new(parent.get() + 2);
        let archived = message.get() + 1;
        let (seen, mut calls) = tokio::sync::mpsc::unbounded_channel();
        let discord = await_within(
            MockDiscord::start_with(Arc::new(move |method, path| {
                seen.send(format!("{method} {path}")).unwrap();
                Some(if method == "GET" && path.ends_with(&format!("/channels/{thread}")) {
                    (
                        200,
                        serde_json::json!({"id":thread.to_string(),"guild_id":"1","type":11,"name":"test-thread","parent_id":parent.to_string()}),
                    )
                } else if path.contains(&format!("/channels/{thread}/messages/{message}/")) {
                    (
                        403,
                        serde_json::json!({"code": 50013, "message": "Missing Permissions"}),
                    )
                } else if path.contains(&format!("/messages/{archived}/")) {
                    (400, serde_json::json!({"code": 50083, "message": "Thread is archived"}))
                } else {
                    (204, serde_json::Value::Null)
                })
            })),
            WAIT_CAP,
        )
        .await;
        let reconciler = &shared.turn_view_reconciler;
        reconciler.use_test_reaction_http(
            crate::services::chat::outbound::bot_http::test_outbound(discord.http.clone()),
        );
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
            std::iter::from_fn(|| calls.try_recv().ok()).collect::<Vec<_>>(),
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

        #[cfg(unix)]
        {
            use crate::services::chat::finish::test_support::native_turn;
            use crate::services::turn_orchestrator::native_settlement::Delivery;
            let runtime = crate::config::TestRuntimeRootGuard::new();
            let root = runtime.path().canonicalize().unwrap();
            let authority =
                adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
            let shared = native_turn::r3_shared(&root, &authority, None, 1);
            let view = &shared.turn_view_reconciler;
            view.use_test_reaction_http(crate::services::chat::outbound::bot_http::test_outbound(
                discord.http.clone(),
            ));
            let channel = thread.get();
            let base = format!("PUT /api/v10/channels/{thread}/messages");
            let completed = |id| format!("{base}/{id}/reactions/%E2%9C%85/@me");
            let owners = native_turn::r3_owners(&shared);
            let reopened = archived + 1;
            for primary in [archived, reopened] {
                let delivery = Delivery {
                    channel,
                    primary,
                    execution: "claude".into(),
                    evidence: format!("answer-{primary}"),
                    messages: [primary].into(),
                    stopped: false,
                };
                let (owner, _) = owners.import_delivery(&shared, &delivery).await.unwrap();
                let committed = owner.clone().receipt_committed(&shared, Some(delivery));
                committed.await.unwrap();
                let attempt = await_within(calls.recv(), WAIT_CAP).await.unwrap();
                assert_eq!(attempt, completed(primary));
                let _done = await_within(owner.reactions.lock(), WAIT_CAP).await;
                let pending = owner.lock().await.has_pending_reactions();
                assert!(!pending, "{attempt} still pending");
            }
            let accepted = discord.successful_requests_for(channel);
            assert!(accepted.iter().any(|s| s.starts_with(&completed(reopened))));
        }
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
