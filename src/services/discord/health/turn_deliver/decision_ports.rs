use std::sync::Arc;

use async_trait::async_trait;
use poise::serenity_prelude as discord;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::ThreadTurnRuntime;
use super::decision_target::{FirstAttempt, first_attempt, request_of};
use super::{HealthRegistry, ProviderKind, SharedData};
use crate::db::decisions::DecisionProvenance;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::Error;
use crate::services::discord::decisions::runtime::DecisionRuntime;

#[async_trait]
impl DecisionRuntime for HealthRegistry {
    async fn bound(
        &self,
        logical: discord::ChannelId,
        provider: &ProviderKind,
    ) -> Result<Arc<SharedData>, Error> {
        let shared = self.shared_for_provider_on_channel(provider, logical).await;
        shared.ok_or_else(|| "decision bot unavailable".into())
    }

    async fn announce(&self) -> Result<Arc<discord::Http>, Error> {
        super::super::resolve_utility_bot_http(self, UtilityBotRole::Announce)
            .await
            .map_err(|(_, error)| error.into())
    }

    async fn deliver(
        &self,
        pool: &PgPool,
        (logical, target): (discord::ChannelId, discord::ChannelId),
        provider: &ProviderKind,
        pending: Vec<(Uuid, String)>,
    ) -> Result<(), Error> {
        let thread = match logical == target || pending.is_empty() {
            true => None,
            false => {
                let read = ThreadTurnRuntime::read(self, logical, provider, target);
                let (parent, thread) = read.await?;
                if parent != Some(logical.get()) || !thread.parent_consistent() {
                    return Err("decision target parent changed".into());
                }
                Some(thread)
            }
        };
        for (id, text) in &pending {
            deliver_once(self, pool, (*id, text), provider, thread.as_ref()).await?;
        }
        Ok(())
    }
}

/// Delivers an approved event once on the runtime that owns its channel now. `provider` is the
/// channel's current binding as the caller just resolved it.
pub(super) async fn deliver_once(
    registry: &HealthRegistry,
    pool: &PgPool,
    (event_id, text): (Uuid, &str),
    provider: &ProviderKind,
    thread: Option<&ThreadTurnRuntime>,
) -> Result<FirstAttempt, sqlx::Error> {
    let resolve = |event: &DecisionProvenance| {
        registry.live_ports(
            request_of(event, provider.clone(), text),
            None,
            thread,
            None,
        )
    };
    first_attempt(pool, (event_id, text), resolve).await
}
