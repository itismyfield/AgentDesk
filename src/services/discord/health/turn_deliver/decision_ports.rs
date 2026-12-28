use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude as discord;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::ThreadTurnRuntime;
use super::decision_target::{FirstAttempt, first_attempt, request_of};
use super::{HealthRegistry, ProviderKind, SharedData};
use crate::db::decisions::DecisionProvenance;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::Error;
use crate::services::discord::decisions::runtime::{DecisionRuntime, Post};

impl DecisionRuntime for HealthRegistry {
    fn bound<'a>(
        &'a self,
        logical: discord::ChannelId,
        provider: &'a ProviderKind,
    ) -> BoxFuture<'a, Result<Arc<SharedData>, Error>> {
        Box::pin(async move {
            let shared = self.shared_for_provider_on_channel(provider, logical).await;
            shared.ok_or_else(|| "decision bot unavailable".into())
        })
    }

    fn command(&self) -> BoxFuture<'_, Result<Arc<discord::Http>, Error>> {
        Box::pin(async move {
            self.bots
                .resolve_utility_bot_http(UtilityBotRole::Command)
                .map_err(|(_, error)| error.into())
        })
    }

    fn notice_target(
        &self,
        http: Arc<discord::Http>,
    ) -> crate::services::routines::discord_port::RoutineInputTarget {
        super::super::routine_delivery::thread_target(http, false)
    }

    fn remind(
        &self,
        request: crate::services::routines::discord_port::RoutineTurnStartRequest,
    ) -> BoxFuture<'_, Result<String, Post>> {
        use crate::services::routines::discord_port::RoutineBotHttpPort;
        Box::pin(async move {
            let parent = request.parent_channel_id;
            let target = self
                .input_target(&request.provider, parent, request.channel_id != parent)
                .await?;
            let mut started = false;
            let turn =
                super::super::routine_delivery::start_routine_turn(self, &target, request, || {
                    started = true
                })
                .await;
            match turn {
                Ok(turn) => Ok(turn.turn_id),
                Err(error) if started => Err(Post::Unconfirmed(error.into())),
                Err(error) => Err(Post::NotSent(error.into())),
            }
        })
    }

    fn deliver<'a>(
        &'a self,
        pool: &'a PgPool,
        (logical, target): (discord::ChannelId, discord::ChannelId),
        provider: &'a ProviderKind,
        pending: Vec<(Uuid, String)>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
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
                let input = (*id, text.as_str());
                let attempt = deliver_once(self, pool, input, provider, thread.as_ref()).await?;
                if let FirstAttempt::Unready(reason) = attempt {
                    return Err(reason.into());
                }
            }
            Ok(())
        })
    }
}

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
