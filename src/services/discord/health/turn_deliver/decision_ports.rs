use std::sync::Arc;

use crate::domain::ids::ChannelId;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::ThreadTurnRuntime;
use super::decision_target::{FirstAttempt, first_attempt, request_of};
use super::{HealthRegistry, ProviderKind, SharedData};
use crate::db::decisions::DecisionProvenance;
use crate::services::discord::Error;
use crate::services::discord::decisions::runtime::Post;

impl HealthRegistry {
    pub(in crate::services::discord) async fn bound(
        &self,
        logical: ChannelId,
        provider: &ProviderKind,
    ) -> Result<Arc<SharedData>, Error> {
        let shared = self.shared_for_provider_on_channel(provider, logical).await;
        shared.ok_or_else(|| "decision bot unavailable".into())
    }

    pub(in crate::services::discord) async fn remind(
        &self,
        request: crate::services::routines::discord_port::RoutineTurnStartRequest,
    ) -> Result<String, Post> {
        use crate::services::routines::discord_port::RoutineBotHttpPort;
        #[cfg(any(test, feature = "test-support"))]
        if let Some(delivered) = self.decision_deliveries.get() {
            request.admission.check().await?;
            delivered
                .lock()
                .unwrap()
                .push(format!("{} {}", request.channel_id, request.prompt));
            return Ok(request.origin_id);
        }
        let parent = request.parent_channel_id;
        let target = self
            .input_target(&request.provider, parent, request.channel_id != parent)
            .await?;
        let mut started = false;
        let turn = super::super::routine_ports::start_routine_turn(self, &target, request, || {
            started = true
        })
        .await;
        match turn {
            Ok(turn) => Ok(turn.turn_id),
            Err(error) if started => Err(Post::Unconfirmed(error.into())),
            Err(error) => Err(Post::NotSent(error.into())),
        }
    }

    pub(in crate::services::discord) async fn deliver(
        &self,
        pool: &PgPool,
        (logical, target): (ChannelId, ChannelId),
        provider: &ProviderKind,
        pending: Vec<(Uuid, String)>,
    ) -> Result<(), Error> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(delivered) = self.decision_deliveries.get() {
            for (event, text) in pending {
                assert!(crate::db::decisions::reserve_first_attempt(pool, event, "taken").await?);
                delivered.lock().unwrap().push(text);
            }
            return Ok(());
        }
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
