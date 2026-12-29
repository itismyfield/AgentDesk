use adk_runtime::services::discord_http::admitted;
use std::sync::Arc;

use crate::domain::ids::ChannelId;
use crate::services::chat::http::{notice_title, raw_history};
use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;

use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::{ClaimObservation, Intervention};

use super::super::{
    MailboxEnqueueOutcome, RuntimeChannelBindingStatus, SharedData, queue, reaction_cleanup,
    resolve_runtime_channel_binding_status, status,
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

pub(super) trait CatchUpDiscordApi: Sync {
    fn notice(&self, _message: &serenity::Message) -> Option<bool> {
        None
    }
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
                && let Err(error) =
                    super::super::http::send_channel_message_reply(http, original, notice).await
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
    pub(super) notices: dashmap::DashMap<(u64, u64, u64), bool>,
}

impl CatchUpDiscordApi for SerenityCatchUpDiscordApi<'_> {
    fn notice(&self, message: &serenity::Message) -> Option<bool> {
        self.notices
            .get(&(
                message.channel_id.get(),
                message.id.get(),
                message.author.id.get(),
            ))
            .map(|v| *v)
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
            resolve_runtime_channel_binding_status(&self.http.into(), provider, channel_id).await
        })
    }

    fn fetch_messages(
        &self,
        channel_id: ChannelId,
        request: CatchUpFetchRequest,
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, FetchError>> {
        Box::pin(async move {
            let cursor = request.cursor.map(|c| match c {
                CatchUpFetchCursor::After(id) => ("after", id),
                CatchUpFetchCursor::Before(id) => ("before", id),
            });
            let page = raw_history(
                self.http,
                channel_id.get(),
                cursor,
                usize::from(request.limit),
            )
            .await?;
            page.into_iter()
                .map(|raw| {
                    let notice = notice_title(&raw)
                        .map(|title| matches!(title, "전달 대기" | "전달 지연" | "전달 완료"));
                    let msg: serenity::Message =
                        serde_json::from_value(raw).map_err(|e| FetchError::from(e.to_string()))?;
                    if msg.author.bot
                        && msg.content.is_empty()
                        && let Some(held) = notice
                    {
                        self.notices
                            .insert((channel_id.get(), msg.id.get(), msg.author.id.get()), held);
                    }
                    Ok(msg)
                })
                .collect()
        })
    }
}
