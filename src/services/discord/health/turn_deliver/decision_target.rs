use std::future::Future;

use sqlx::PgPool;
use uuid::Uuid;

use super::{DeliveryPorts, HumanInputRequest, ProviderKind, StartAttempt};
use crate::db::decisions::{self, AttemptState, DecisionProvenance};
use crate::domain::human_input::HumanInputError;
use crate::services::discord::decision_drain;
use crate::services::discord::queue_io::input_owner::origin::InputOrigin;

#[derive(Debug, PartialEq, Eq)]
pub enum FirstAttempt {
    NotApproved,
    AlreadyReserved,
    NormalWait { turn_id: String },
    Started { turn_id: String },
    Failed(String),
    Unready(String),
}

pub fn request_of(
    event: &DecisionProvenance,
    provider: ProviderKind,
    text: &str,
) -> HumanInputRequest {
    HumanInputRequest {
        channel_id: crate::domain::ids::ChannelId::new(event.channel_id()),
        provider,
        text: text.to_string(),
        author_id: event.actor_id(),
        source: decisions::SOURCE.to_string(),
        metadata: Some(metadata_of(event)),
        channel_name_hint: None,
    }
}

fn metadata_of(event: &DecisionProvenance) -> serde_json::Value {
    if event.external_work() {
        return serde_json::json!({
            "interrupt_policy": crate::domain::agent_handoff::InterruptPolicy::NextTurn,
            "human_input": {"source": decisions::SOURCE, "origin_id": event.origin(), "external_author": "Gemini"}
        });
    }
    serde_json::json!({"human_input": {
        "source": decisions::SOURCE,
        "origin_id": event.origin(),
        "author_discord_user_id": event.actor_id().to_string(),
    }})
}

enum Tried {
    Done(FirstAttempt),
    NotSent(String),
}

struct Workflow<'a> {
    pool: &'a PgPool,
    event: Uuid,
    approved: &'a DecisionProvenance,
}

impl Workflow<'_> {
    async fn step(
        &self,
        states: (AttemptState, AttemptState),
        turn_id: Option<&str>,
        detail: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        decisions::advance(self.pool, self.event, states, turn_id, detail).await
    }

    async fn fail(&self, from: AttemptState, reason: String) -> Result<FirstAttempt, sqlx::Error> {
        self.step((from, AttemptState::Failed), None, Some(&reason))
            .await?;
        Ok(FirstAttempt::Failed(reason))
    }

    async fn close_admitted(&self, reason: String) -> FirstAttempt {
        let event = (
            self.event,
            self.approved.origin(),
            self.approved.channel_id(),
        );
        let closed = decision_drain::close_admitted;
        if let Err(error) = closed(self.pool, event, &reason).await {
            tracing::warn!(event_id = %self.event, %error, "decision close left for settlement");
        }
        FirstAttempt::Failed(reason)
    }

    async fn try_once<P: DeliveryPorts>(&self, ports: &P) -> Result<Tried, sqlx::Error> {
        use AttemptState::{MayHaveSent, NormalWait, Resolving};
        if ports.owner_takes().await {
            return Ok(Tried::Done(match ports.try_start().await {
                StartAttempt::Accepted(turn_id) => {
                    self.step((Resolving, NormalWait), Some(&turn_id), None)
                        .await?;
                    FirstAttempt::NormalWait { turn_id }
                }
                StartAttempt::Started(turn_id) => {
                    self.step((Resolving, MayHaveSent), Some(&turn_id), None)
                        .await?;
                    FirstAttempt::Started { turn_id }
                }
                StartAttempt::Busy => self.close_admitted("owner_admission_pending".into()).await,
                StartAttempt::Unavailable(error) | StartAttempt::InvalidTarget(error) => {
                    self.close_admitted(format!("owner_start_refused: {error}"))
                        .await
                }
            }));
        }
        if ports.external_hold().await.is_none() {
            if !self.step((Resolving, MayHaveSent), None, None).await? {
                return Ok(Tried::Done(FirstAttempt::AlreadyReserved));
            }
            let not_sent = match ports.try_start().await {
                StartAttempt::Started(turn_id) | StartAttempt::Accepted(turn_id) => {
                    self.step((MayHaveSent, MayHaveSent), Some(&turn_id), None)
                        .await?;
                    return Ok(Tried::Done(FirstAttempt::Started { turn_id }));
                }
                StartAttempt::Busy => None,
                StartAttempt::Unavailable(error) => Some(Tried::NotSent(error)),
                StartAttempt::InvalidTarget(error) => Some(Tried::Done(FirstAttempt::Failed(
                    format!("invalid_target: {error}"),
                ))),
            };
            if !self.step((MayHaveSent, Resolving), None, None).await? {
                return Ok(Tried::Done(FirstAttempt::AlreadyReserved));
            }
            match not_sent {
                Some(Tried::Done(FirstAttempt::Failed(reason))) => {
                    return Ok(Tried::Done(self.fail(Resolving, reason).await?));
                }
                Some(tried) => return Ok(tried),
                None => {}
            }
        }
        Ok(match ports.enqueue().await {
            Ok(turn_id) => {
                self.step((Resolving, NormalWait), Some(&turn_id), None)
                    .await?;
                Tried::Done(FirstAttempt::NormalWait { turn_id })
            }
            Err(refusal) => Tried::NotSent(format!("queue_refused: {refusal}")),
        })
    }
}

pub(super) async fn first_attempt<P, R, RF>(
    pool: &PgPool,
    (event_id, text): (Uuid, &str),
    resolve: R,
) -> Result<FirstAttempt, sqlx::Error>
where
    P: DeliveryPorts,
    R: Fn(&DecisionProvenance) -> RF,
    RF: Future<Output = Result<P, HumanInputError>>,
{
    use AttemptState::{Normalizing, Resolving};
    let Some(event) = decisions::load_event(pool, event_id).await? else {
        return Ok(FirstAttempt::NotApproved);
    };
    let ticket = InputOrigin::decision_identity(
        event.channel_id(),
        Some(decisions::SOURCE),
        Some(&metadata_of(&event)),
    );
    let Some((_, ticket)) = ticket.filter(|_| event.approves(text)) else {
        return Ok(FirstAttempt::NotApproved);
    };
    let mut ports = match resolve(&event).await {
        Err(HumanInputError::RuntimeUnavailable(reason)) => {
            return Ok(FirstAttempt::Unready(reason));
        }
        resolved => resolved,
    };
    decision_drain::run(pool).await?;
    if !decisions::reserve_first_attempt(pool, event_id, &ticket).await? {
        return Ok(FirstAttempt::AlreadyReserved);
    }
    decision_drain::note_open();
    let workflow = Workflow {
        pool,
        event: event_id,
        approved: &event,
    };
    loop {
        let refusal = match ports {
            Ok(ports) => {
                let tried = workflow.try_once(&ports);
                match decision_drain::carrying(Some(event.clone()), tried).await? {
                    Tried::Done(outcome) => return Ok(outcome),
                    Tried::NotSent(reason) => reason,
                }
            }
            Err(error) => return workflow.fail(Resolving, error.kind().to_string()).await,
        };
        if !workflow.step((Resolving, Normalizing), None, None).await? {
            return workflow.fail(Resolving, refusal).await;
        }
        ports = resolve(&event).await;
        if !workflow.step((Normalizing, Resolving), None, None).await? {
            return Ok(FirstAttempt::AlreadyReserved);
        }
    }
}

#[cfg(test)]
#[path = "decision_target_tests.rs"]
mod tests;
