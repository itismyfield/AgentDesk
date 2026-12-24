use poise::serenity_prelude::ChannelId;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

use super::{
    AgentHandoffError, AgentHandoffTurnResponse, HandoffInput, ReplyRoute, ThreadWorkerHandoff,
    build_agent_handoff_content, resolve_reply_route,
};
use crate::services::agents::delegation::thread_worker::{ThreadWorker, reuse_thread_worker};
use crate::services::agents::delegation::{
    Delegation, DelegationTerms, forget_next_check, record_target,
};
use crate::services::discord::health::{HealthRegistry, HttpStart, ThreadTurnRuntime};
use crate::services::discord::router::HeadlessTurnStartError;
use crate::services::routines::discord_port::RoutineBotHttpPort;

const THREAD_TITLE_CHARS: usize = 60;

impl ThreadWorkerHandoff<'_> {
    pub(crate) async fn start(
        self,
        registry: &HealthRegistry,
        pool: &PgPool,
        route: Option<Transaction<'static, Postgres>>,
    ) -> Result<AgentHandoffTurnResponse, AgentHandoffError> {
        let agent = self.agent_id.trim();
        if self.prompt.trim().is_empty() {
            return Err(AgentHandoffError::bad_request("prompt is required"));
        }
        let input = HandoffInput::admit(
            self.source.as_deref(),
            self.metadata,
            self.expect_reply,
            &self.terms,
        )?;
        let reply_route = match input.expect_reply {
            Some(true) => resolve_reply_route(pool, agent).await?,
            _ => ReplyRoute::Mailbox,
        };
        let content = build_agent_handoff_content(
            agent,
            agent,
            self.prompt,
            self.prefix,
            input.expect_reply,
            reply_route,
        );
        let terms = DelegationTerms {
            thread_parent: Some(self.parent),
            ..self.terms
        };
        let worker = place(
            registry,
            pool,
            &Placement {
                metadata: input.metadata.as_ref(),
                terms: &terms,
                delegation: self.delegation,
                prompt: self.prompt,
            },
            route,
        )
        .await?;
        let thread = ChannelId::new(worker.thread);
        let provider = &self.delegation.requester_provider;
        let origin = &self.delegation.origin;
        let prepared = async {
            let runtime = ThreadTurnRuntime::startable(
                registry,
                ChannelId::new(worker.parent),
                provider,
                thread,
            )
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
                if let Err(error) = forget_next_check(pool, origin).await {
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
            channel_id_num: worker.thread,
            to_agent_id: agent.to_owned(),
            channel_id: worker.thread.to_string(),
            channel_kind: "thread",
            turn_id,
            status,
        })
    }
}

struct Placement<'a> {
    metadata: Option<&'a Value>,
    terms: &'a DelegationTerms,
    delegation: &'a Delegation,
    prompt: &'a str,
}

async fn place(
    registry: &HealthRegistry,
    pool: &PgPool,
    placement: &Placement<'_>,
    mut route: Option<Transaction<'static, Postgres>>,
) -> Result<ThreadWorker, AgentHandoffError> {
    let &Placement {
        metadata,
        terms,
        delegation,
        prompt,
    } = placement;
    let reused = match route.as_mut() {
        Some(route) => reuse_thread_worker(route, metadata, terms)
            .await
            .map_err(AgentHandoffError::internal)?,
        None => None,
    };
    let worker = match reused {
        Some(worker) => worker,
        None => {
            let parent = terms
                .thread_parent
                .ok_or_else(|| AgentHandoffError::internal("thread parent is missing"))?;
            let provider = delegation.requester_provider.as_str();
            let unavailable =
                |error: anyhow::Error| AgentHandoffError::turn_unavailable(error.to_string());
            let target = registry
                .input_target(provider, parent, true)
                .await
                .map_err(unavailable)?;
            let thread = target
                .open_thread(parent, &thread_title(prompt))
                .await
                .map_err(unavailable)?;
            record_target(pool, metadata, thread, terms, route.as_mut())
                .await
                .map_err(AgentHandoffError::internal)?;
            ThreadWorker { thread, parent }
        }
    };
    if let Some(route) = route {
        route.commit().await.map_err(|error| {
            AgentHandoffError::turn_unavailable(format!("record delegation route: {error}"))
        })?;
    }
    Ok(worker)
}

fn thread_title(prompt: &str) -> String {
    let line = prompt.lines().map(str::trim).find(|line| !line.is_empty());
    let line = crate::utils::redact::redact_known_secrets(line.unwrap_or_default());
    let clipped: String = line.chars().take(THREAD_TITLE_CHARS).collect();
    format!("위임 · {clipped}")
}
