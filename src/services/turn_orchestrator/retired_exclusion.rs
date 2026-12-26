use std::sync::Arc;

use sqlx::PgPool;

use poise::serenity_prelude::ChannelId;

use super::ChannelMailboxHandle;
use crate::db::dispatched_sessions::hosted_execution::http_force::disconnect_retired_pg;
use crate::db::dispatched_sessions::hosted_execution::{HostedObservation, HostedRecord};
use crate::services::provider::CancelToken;
use crate::services::provider::ProviderKind;
use crate::services::session_host::TerminationFence;

pub struct RetiredExclusion {
    _transition: tokio::sync::OwnedMutexGuard<()>,
    _fence: Arc<TerminationFence>,
    actor: Option<ChannelMailboxHandle>,
    token: Option<Arc<CancelToken>>,
    row: HostedObservation,
    dispatch: Option<String>,
    provider: ProviderKind,
    channel: ChannelId,
}

pub(crate) type Held = (
    tokio::sync::OwnedMutexGuard<()>,
    Arc<TerminationFence>,
    Option<ChannelMailboxHandle>,
    Option<Arc<CancelToken>>,
);

impl RetiredExclusion {
    pub fn new(
        (transition, fence, actor, token): Held,
        row: HostedObservation,
        dispatch: Option<String>,
        provider: ProviderKind,
        channel: ChannelId,
    ) -> Self {
        Self {
            _transition: transition,
            _fence: fence,
            actor,
            token,
            row,
            dispatch,
            provider,
            channel,
        }
    }

    pub(crate) fn actor(&self) -> Option<&ChannelMailboxHandle> {
        self.actor.as_ref()
    }

    pub(crate) fn settled_turn(&self) -> Option<&Arc<CancelToken>> {
        self.token.as_ref()
    }

    pub(crate) fn dispatch(&self) -> Option<&str> {
        self.dispatch.as_deref()
    }

    pub(crate) fn owner_token(&self) -> Option<&str> {
        match &self.row.record {
            HostedRecord::Known(record) => Some(&record.owner.discord_token_hash),
            _ => None,
        }
    }

    pub fn provider(&self) -> &ProviderKind {
        &self.provider
    }

    pub fn channel(&self) -> ChannelId {
        self.channel
    }

    pub fn execution(
        &self,
    ) -> Option<&crate::db::dispatched_sessions::hosted_execution::HostedExecution> {
        match &self.row.record {
            HostedRecord::Known(record) => Some(record),
            _ => None,
        }
    }

    pub(crate) async fn disconnect_session(&self, pool: &PgPool) -> Result<bool, String> {
        self.disconnect(pool, false).await
    }

    pub async fn disconnect_session_keeping_provider(&self, pool: &PgPool) -> Result<bool, String> {
        self.disconnect(pool, true).await
    }

    async fn disconnect(&self, pool: &PgPool, keep_provider_session: bool) -> Result<bool, String> {
        let HostedRecord::Known(record) = &self.row.record else {
            return Err("retired row has no known record".into());
        };
        let id = self.row.session_id();
        let keep = keep_provider_session;
        disconnect_retired_pg(pool, id, record, self.dispatch(), keep).await
    }
}
