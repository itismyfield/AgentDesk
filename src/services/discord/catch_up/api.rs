use crate::services::chat::outbound::channel::turn_io;
use adk_runtime::services::discord_http::admitted;
use std::sync::Arc;

use crate::domain::ids::ChannelId;
use crate::services::chat::ids;
use crate::services::chat::shared_state::ReceivedMessage;
use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::{ClaimObservation, Intervention};

use super::super::{
    RuntimeChannelBindingStatus, SharedData, queue, queue_dispatch::MailboxEnqueueOutcome,
    reaction_cleanup, resolve_runtime_channel_binding_status, status,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CatchUpFetchRequest {
    pub(super) limit: u8,
    pub(super) cursor: Option<CatchUpFetchCursor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CatchUpFetchCursor {
    After(u64),
    Before(u64),
}

impl CatchUpFetchRequest {
    pub(super) fn new(limit: u8) -> Self {
        Self {
            limit,
            cursor: None,
        }
    }

    pub(super) fn after(self, message_id: u64) -> Self {
        Self {
            cursor: Some(CatchUpFetchCursor::After(message_id)),
            ..self
        }
    }

    pub(super) fn before(self, message_id: u64) -> Self {
        Self {
            cursor: Some(CatchUpFetchCursor::Before(message_id)),
            ..self
        }
    }

    fn into_get_messages(self) -> serenity::builder::GetMessages {
        let request = serenity::builder::GetMessages::new().limit(self.limit);
        match self.cursor {
            Some(CatchUpFetchCursor::After(id)) => request.after(serenity::MessageId::new(id)),
            Some(CatchUpFetchCursor::Before(id)) => request.before(serenity::MessageId::new(id)),
            None => request,
        }
    }
}

#[derive(Clone, Debug, thiserror::Error)]
#[error("{detail}")]
pub(super) struct FetchError {
    pub(super) deleted: bool,
    detail: String,
}

impl From<serenity::Error> for FetchError {
    fn from(error: serenity::Error) -> Self {
        let deleted = matches!(&error,
            serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
                if response.status_code.as_u16() == 404 && response.error.code == 10003);
        Self {
            deleted,
            detail: error.to_string(),
        }
    }
}

impl From<String> for FetchError {
    fn from(detail: String) -> Self {
        Self {
            deleted: false,
            detail,
        }
    }
}

#[derive(Clone, Copy)]
pub struct MessageReader {
    pub receive: fn(&serenity::Message) -> ReceivedMessage<'_>,
    pub reply_context: for<'a> fn(
        &'a serenity::Http,
        ChannelId,
        &'a serenity::Message,
    ) -> BoxFuture<'a, Option<String>>,
}

pub(super) trait CatchUpDiscordApi: Sync {
    #[cfg(any(test, feature = "test-support"))]
    fn reader(&self) -> MessageReader {
        crate::services::chat::messenger::READER
    }
    #[cfg(not(any(test, feature = "test-support")))]
    fn reader(&self) -> MessageReader;

    fn discord_http(&self) -> Option<&Arc<serenity::Http>> {
        None
    }

    fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>>;

    fn resolve_runtime_channel_binding_status<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, RuntimeChannelBindingStatus>;

    fn fetch_messages(
        &self,
        channel_id: ChannelId,
        request: CatchUpFetchRequest,
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, FetchError>>;

    fn cleanup_recovered_catch_up_hourglass(
        &self,
        shared: &Arc<SharedData>,
        msg: &serenity::Message,
    ) {
        if self.discord_http().is_some() {
            drop(reaction_cleanup::cleanup_recovered_catch_up_hourglass(
                shared, msg,
            ));
        }
    }

    fn enqueue_intervention<'a>(
        &'a self,
        shared: &'a Arc<SharedData>,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        intervention: Intervention,
        observed: ClaimObservation,
    ) -> BoxFuture<'a, MailboxEnqueueOutcome> {
        Box::pin(queue::mailbox_enqueue_observed_intervention(
            shared,
            provider,
            channel_id,
            intervention,
            Some(observed),
        ))
    }

    fn reply_to_expired<'a>(
        &'a self,
        original: &'a serenity::Message,
        notice: String,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(http) = self.discord_http()
                && let Err(error) = super::super::http::send_notice(
                    http,
                    crate::domain::ids::ChannelId::new(original.channel_id.get()),
                    &notice,
                    "입력 만료",
                    Some(original),
                )
                .await
            {
                tracing::warn!(%error, channel_id = %original.channel_id, message = %original.id, "catch-up expiry reply failed");
            }
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    fn record_too_old_dead_letter<'a>(
        &'a self,
        pool: Option<&'a sqlx::PgPool>,
        record: crate::db::relay_dead_letter::RelayDeadLetterRecord,
    ) -> BoxFuture<'a, Option<crate::db::relay_dead_letter::TooOldRecordOutcome>> {
        Box::pin(crate::db::relay_dead_letter::record_too_old(pool, record))
    }

    fn utility_bot_user_ids<'a>(
        &'a self,
        shared: &'a SharedData,
    ) -> BoxFuture<
        'a,
        (
            status::UtilityBotUserIdResolution,
            status::UtilityBotUserIdResolution,
        ),
    > {
        Box::pin(async move {
            let Some(registry) = shared.health_registry() else {
                return (
                    status::UtilityBotUserIdResolution::Unconfigured,
                    status::UtilityBotUserIdResolution::Unconfigured,
                );
            };
            (
                crate::services::chat::outbound::bot_http::clients(&registry)
                    .utility_bot_user_id_resolution(
                        crate::domain::bot_role::UtilityBotRole::Command,
                    )
                    .await,
                crate::services::chat::outbound::bot_http::clients(&registry)
                    .utility_bot_user_id_resolution(crate::domain::bot_role::UtilityBotRole::Notify)
                    .await,
            )
        })
    }
}

pub(super) struct SerenityCatchUpDiscordApi<'a> {
    pub(super) http: &'a Arc<serenity::Http>,
    pub(super) reader: MessageReader,
}

impl CatchUpDiscordApi for SerenityCatchUpDiscordApi<'_> {
    fn reader(&self) -> MessageReader {
        self.reader
    }

    fn discord_http(&self) -> Option<&Arc<serenity::Http>> {
        Some(self.http)
    }

    fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>> {
        Box::pin(async move {
            admitted(self.http.get_current_user())
                .await
                .map(|user| Some(user.id.get()))
                .map_err(|err| err.to_string())
        })
    }

    fn resolve_runtime_channel_binding_status<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, RuntimeChannelBindingStatus> {
        Box::pin(async move {
            resolve_runtime_channel_binding_status(&turn_io(self.http), provider, channel_id).await
        })
    }

    fn fetch_messages(
        &self,
        channel_id: ChannelId,
        request: CatchUpFetchRequest,
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, FetchError>> {
        Box::pin(async move {
            admitted(ids::sdk_channel(channel_id).messages(self.http, request.into_get_messages()))
                .await
                .map_err(FetchError::from)
        })
    }
}
