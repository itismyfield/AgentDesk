use std::sync::Arc;

use super::{ChannelOwner, ChannelOwners};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, ControlFence, NativeControlKind, NativeControlPermit,
    NativeControlResult,
};
use adk_runtime::services::provider::CancelToken;
use serde_json::json;

pub(in crate::services::discord) enum Authority {
    Ordinary,
    AlreadyRequested,
    Settled,
    Claimed(Box<Claim>),
}

#[derive(Clone, Copy)]
pub(in crate::services::discord) enum ControlTurn<'a> {
    Live(&'a Arc<CancelToken>),
    Restarted {
        execution: &'a HostedExecution,
        turn_nonce: Option<&'a str>,
    },
}

impl ControlTurn<'_> {
    fn unrecorded(self, another_runs: bool) -> Result<Authority, String> {
        match self {
            Self::Restarted { .. } if another_runs => {
                Err("restarted turn is not the recorded attempt".into())
            }
            _ => Ok(Authority::Ordinary),
        }
    }
}

pub(in crate::services::discord) struct Claim {
    store: Arc<ChannelOwner>,
    authority: ControlFence,
    permit: NativeControlPermit,
    id: AttemptId,
}

impl Claim {
    pub async fn record(self, result: NativeControlResult) -> Result<(), String> {
        self.store
            .lock()
            .await
            .commit_native_control(self.permit.confirm(result))
            .await
            .map_err(|error| format!("{error:?}"))
    }

    pub fn attempt(&self) -> &AttemptId {
        &self.id
    }

    pub async fn record_ended(self) -> Result<(), String> {
        self.record(NativeControlResult::Ended).await
    }

    pub async fn record_failed_end(self, alive: bool) -> Result<(), String> {
        self.record(if alive {
            NativeControlResult::ProviderAlive
        } else {
            NativeControlResult::Unconfirmed
        })
        .await
    }

    pub fn fence(&self) -> &ControlFence {
        &self.authority
    }
}

pub(in crate::services::discord) async fn begin_end<C>(
    owners: Option<&ChannelOwners<C>>,
    channel: u64,
    token: &Arc<CancelToken>,
    mailbox: impl Fn() -> Option<ChannelMailboxHandle>,
) -> Result<Authority, String> {
    begin(
        owners,
        channel,
        ControlTurn::Live(token),
        NativeControlKind::Terminate,
        mailbox,
    )
    .await
}

pub(in crate::services::discord) async fn begin<C>(
    owners: Option<&ChannelOwners<C>>,
    channel: u64,
    turn: ControlTurn<'_>,
    kind: NativeControlKind,
    mailbox: impl Fn() -> Option<ChannelMailboxHandle>,
) -> Result<Authority, String> {
    let Some(owners) = owners else {
        return turn.unrecorded(false);
    };
    if matches!(turn, ControlTurn::Live(token) if token.turn_nonce().is_none()) {
        return Ok(Authority::Ordinary);
    }
    let Some(store) = owners.existing(channel).await? else {
        return turn.unrecorded(false);
    };
    let current_actor = mailbox().ok_or("native control mailbox unavailable")?;
    let snapshot = current_actor
        .try_snapshot()
        .await
        .map_err(|e| format!("{e:?}"))?;
    let current = match (turn, &snapshot.cancel_token) {
        (ControlTurn::Live(token), Some(active)) => Arc::ptr_eq(active, token),
        (ControlTurn::Restarted { .. }, None) => true,
        _ => false,
    };
    if !current {
        return Err("native control actor superseded".into());
    }
    let mut state = store.lock().await;
    let runs = |phase: &AttemptPhase| phase.may_have_sent() && phase.unresolved();
    let matches: Vec<_> = state
        .settlement()
        .attempts()
        .filter_map(|(id, candidate)| {
            let attribution = candidate.attribution.as_ref()?;
            let episode = attribution.owning_episode.as_ref()?;
            let held = match turn {
                ControlTurn::Live(token) => {
                    token.turn_nonce() == Some(episode.turn_nonce.as_str())
                        && snapshot.active_user_message_id.map(|id| id.get())
                            == Some(episode.user_message_id)
                        && !matches!(
                            candidate.phase,
                            AttemptPhase::Retired { .. }
                                | AttemptPhase::NotSent { .. }
                                | AttemptPhase::Abandoned { .. }
                        )
                }
                ControlTurn::Restarted {
                    execution,
                    turn_nonce,
                } => {
                    turn_nonce == Some(episode.turn_nonce.as_str())
                        && execution.holds_target(&json!(attribution.key.attempt.target))
                        && runs(&candidate.phase)
                }
            };
            held.then_some((id.clone(), candidate.phase.unresolved()))
        })
        .collect();
    let id = match matches.as_slice() {
        [] => {
            let mut attempts = state.settlement().attempts();
            return turn.unrecorded(attempts.any(|(_, attempt)| runs(&attempt.phase)));
        }
        [(_, false)] => return Ok(Authority::Settled),
        [(id, true)] => id.clone(),
        _ => return Err("native control current attempt ambiguous".into()),
    };
    if kind == NativeControlKind::Stop
        && state.settlement().native_control_result(&id)
            == Some(NativeControlResult::InterruptAccepted)
    {
        return Ok(Authority::AlreadyRequested);
    }
    let authority = state
        .settlement()
        .control_fence(&id)
        .ok_or("native control has no committed key authority")?;
    let event = state
        .settlement()
        .request_native_control(authority.clone(), &snapshot, kind)
        .map_err(|error| format!("{error:?}"))?;
    state
        .commit_native_control(event)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let permit = state
        .claim_native_control(&authority, &snapshot)
        .await
        .map_err(|error| format!("{error:?}"))?;
    drop(state);
    let claim = Claim {
        store,
        authority,
        permit,
        id,
    };
    let authorized = async {
        let current = current_actor
            .try_snapshot()
            .await
            .map_err(|e| format!("{e:?}"))?;
        if !mailbox().is_some_and(|current| current.same_actor(&current_actor)) {
            return Err("native control mailbox changed".into());
        }
        claim
            .permit
            .authorize(
                claim.store.lock().await.settlement(),
                &claim.authority,
                &current,
            )
            .map_err(|error| format!("{error:?}"))
    }
    .await;
    if let Err(error) = authorized {
        claim.record(NativeControlResult::Unconfirmed).await?;
        return Err(error);
    }
    Ok(Authority::Claimed(Box::new(claim)))
}
