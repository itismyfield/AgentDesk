use poise::serenity_prelude::ChannelId;
use sqlx::{PgPool, Postgres, Transaction};

use super::{
    AgentHandoffError, AgentHandoffTurnResponse, HandoffInput, ReplyRoute, ThreadWorkerHandoff,
    build_agent_handoff_content,
};
use crate::services::agents::delegation::{DelegationTerms, forget_next_check, record_target};
use crate::services::discord::health::{HealthRegistry, HttpStart, ThreadTurnRuntime};
use crate::services::discord::router::HeadlessTurnStartError;
use crate::services::routines::discord_port::RoutineBotHttpPort;

impl ThreadWorkerHandoff<'_> {
    pub(crate) async fn start(
        self,
        registry: &HealthRegistry,
        pool: &PgPool,
        mut route: Option<Transaction<'static, Postgres>>,
    ) -> Result<AgentHandoffTurnResponse, AgentHandoffError> {
        let agent = self.agent_id.trim();
        if self.prompt.trim().is_empty() {
            return Err(AgentHandoffError::bad_request("prompt is required"));
        }
        let provider = &self.delegation.requester_provider;
        let origin = &self.delegation.origin;
        let fresh = self.reused.is_none();
        let (parent, terms, thread) = match self.reused {
            Some(worker) => (worker.parent, worker.terms, Some(worker.thread)),
            None => (
                self.parent,
                DelegationTerms {
                    thread_parent: Some(self.parent),
                    ..self.terms
                },
                None,
            ),
        };
        let input = HandoffInput::admit(
            self.source.as_deref(),
            self.metadata,
            self.expect_reply,
            &terms,
        )?;
        let content = build_agent_handoff_content(
            agent,
            agent,
            self.prompt,
            self.prefix,
            input.expect_reply,
            ReplyRoute::Requester(origin.requester_channel),
        );
        let thread = match thread {
            Some(id) => id,
            None => {
                let unavailable =
                    |error: anyhow::Error| AgentHandoffError::turn_unavailable(error.to_string());
                let target = registry
                    .input_target(provider.as_str(), parent, true)
                    .await
                    .map_err(unavailable)?;
                let title = format!("위임 · {}", uuid::Uuid::new_v4().simple());
                let id = target
                    .open_scoped_thread(parent, &title, self.private)
                    .await
                    .map_err(unavailable)?;
                record_target(pool, input.metadata.as_ref(), id, &terms, route.as_mut())
                    .await
                    .map_err(AgentHandoffError::internal)?;
                id
            }
        };
        if let Some(route) = route {
            route
                .commit()
                .await
                .map_err(|error| AgentHandoffError::turn_unavailable(error.to_string()))?;
        }
        let thread = ChannelId::new(thread);
        let prepared = async {
            let runtime =
                ThreadTurnRuntime::startable(registry, ChannelId::new(parent), provider, thread)
                    .await?;
            let start = HttpStart::prepare(
                registry,
                thread,
                provider,
                Some(runtime),
                None,
                self.source,
                input.metadata,
            )
            .await
            .map_err(|error| error.to_string())?;
            let previous = start.previous(pool, &origin.id()).await?;
            Ok::<_, String>((start, previous))
        }
        .await;
        let (start, previous) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if fresh && let Err(error) = forget_next_check(pool, origin).await {
                    tracing::warn!(%error, "unstarted thread worker keeps its next check");
                }
                return Err(AgentHandoffError::turn_unavailable(error));
            }
        };
        let (turn_id, status) = match previous {
            Some(previous) => previous,
            None => {
                let outcome = start.start(content).await.map_err(|error| match error {
                    HeadlessTurnStartError::Conflict(error)
                    | HeadlessTurnStartError::InvalidTarget(error) => {
                        AgentHandoffError::conflict(error)
                    }
                    HeadlessTurnStartError::Internal(error) => {
                        AgentHandoffError::turn_unavailable(error)
                    }
                })?;
                (outcome.turn_id, outcome.status.as_str())
            }
        };
        Ok(AgentHandoffTurnResponse {
            channel_id_num: thread.get(),
            to_agent_id: agent.to_owned(),
            channel_id: thread.to_string(),
            channel_kind: "thread",
            turn_id,
            status,
        })
    }
}
