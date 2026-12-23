//! Discord and mailbox I/O performed by one catch-up sweep. Sweep tests swap
//! the whole trait to script fetch pages and enqueue outcomes.

use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{ClaimObservation, Intervention};

use super::super::{
    MailboxEnqueueOutcome, RuntimeChannelBindingStatus, SharedData, health, queue_io,
    reaction_cleanup, resolve_runtime_channel_binding_status,
};

pub(super) const CATCH_UP_TOO_OLD_NOTICE_PREFIX: &str = "⚠️ 재시작 공백으로";

/// Page request as the sweep builds it; the adapter turns it into the REST
/// builder, which has no public accessors for tests to read back.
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
            Some(CatchUpFetchCursor::After(id)) => request.after(MessageId::new(id)),
            Some(CatchUpFetchCursor::Before(id)) => request.before(MessageId::new(id)),
            None => request,
        }
    }
}

pub(super) trait CatchUpDiscordApi: Sync {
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
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, String>>;

    fn cleanup_recovered_catch_up_hourglass<'a>(
        &'a self,
        shared: &'a Arc<SharedData>,
        channel_id: ChannelId,
        message_id: MessageId,
    ) -> BoxFuture<'a, ()>;

    /// Both phases commit recoveries through this one call.
    fn enqueue_intervention<'a>(
        &'a self,
        shared: &'a Arc<SharedData>,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        intervention: Intervention,
        observed: ClaimObservation,
    ) -> BoxFuture<'a, MailboxEnqueueOutcome> {
        Box::pin(async move {
            let observed = Some(observed);
            queue_io::mailbox_enqueue_observed_intervention(
                shared,
                provider,
                channel_id,
                intervention,
                observed,
            )
            .await
        })
    }

    fn agy_expired(&self, channel: ChannelId, count: usize) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let text = format!(
                "{CATCH_UP_TOO_OLD_NOTICE_PREFIX} 24시간이 지난 agy 요청 {count}건을 실행하지 않았습니다. 필요하면 다시 보내주세요."
            );
            if let Some(http) = self.discord_http()
                && let Err(error) =
                    super::super::http::send_channel_message(http, channel, &text).await
            {
                tracing::warn!(%error, %channel, count, "agy expiry notice failed");
            }
        })
    }

    fn record_too_old_dead_letter<'a>(
        &'a self,
        pool: Option<&'a sqlx::PgPool>,
        record: crate::db::relay_dead_letter::RelayDeadLetterRecord,
    ) -> BoxFuture<'a, Option<crate::db::relay_dead_letter::TooOldRecordOutcome>> {
        Box::pin(async move { crate::db::relay_dead_letter::record_too_old(pool, record).await })
    }

    fn utility_bot_user_ids<'a>(
        &'a self,
        shared: &'a SharedData,
    ) -> BoxFuture<
        'a,
        (
            health::UtilityBotUserIdResolution,
            health::UtilityBotUserIdResolution,
        ),
    > {
        Box::pin(async move {
            let Some(registry) = health::registry_for(shared) else {
                return (
                    health::UtilityBotUserIdResolution::Unconfigured,
                    health::UtilityBotUserIdResolution::Unconfigured,
                );
            };
            (
                registry
                    .utility_bot_user_id_resolution(
                        crate::domain::bot_role::UtilityBotRole::Command,
                    )
                    .await,
                registry
                    .utility_bot_user_id_resolution(crate::domain::bot_role::UtilityBotRole::Notify)
                    .await,
            )
        })
    }
}

pub(super) struct SerenityCatchUpDiscordApi<'a> {
    pub(super) http: &'a Arc<serenity::Http>,
}

impl CatchUpDiscordApi for SerenityCatchUpDiscordApi<'_> {
    fn discord_http(&self) -> Option<&Arc<serenity::Http>> {
        Some(self.http)
    }

    fn current_user_id(&self) -> BoxFuture<'_, Result<Option<u64>, String>> {
        Box::pin(async move {
            self.http
                .get_current_user()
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
            resolve_runtime_channel_binding_status(self.http, provider, channel_id).await
        })
    }

    fn fetch_messages(
        &self,
        channel_id: ChannelId,
        request: CatchUpFetchRequest,
    ) -> BoxFuture<'_, Result<Vec<serenity::Message>, String>> {
        Box::pin(async move {
            channel_id
                .messages(self.http, request.into_get_messages())
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn cleanup_recovered_catch_up_hourglass<'a>(
        &'a self,
        shared: &'a Arc<SharedData>,
        channel_id: ChannelId,
        message_id: MessageId,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            reaction_cleanup::cleanup_recovered_catch_up_hourglass(
                self.http, shared, channel_id, message_id,
            )
            .await;
        })
    }
}
