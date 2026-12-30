use std::sync::Arc;

use super::{ChannelOwner, ChannelOwners};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId,
    AttemptPhase::{Abandoned, NotSent, Retired},
    ControlFence, NativeControlKind, NativeControlPermit, NativeControlResult, Receipt,
};
use adk_runtime::services::provider::CancelToken;
use serde_json::json;

pub(in crate::services::chat) enum Authority {
    Ordinary,
    AlreadyRequested,
    Settled(Arc<ChannelOwner>, AttemptId),
    Claimed(Box<Claim>),
}

#[derive(Clone, Copy)]
pub(in crate::services::chat) enum ControlTurn<'a> {
    Live(&'a Arc<CancelToken>),
    Restarted {
        execution: &'a HostedExecution,
        turn_nonce: Option<&'a str>,
        codex_opener: Option<&'a str>,
    },
}

pub(in crate::services::chat) struct Claim {
    store: Arc<ChannelOwner>,
    authority: ControlFence,
    permit: NativeControlPermit,
    id: AttemptId,
}

impl Claim {
    pub async fn user_receipt(&self) -> Option<(String, Receipt)> {
        let state = self.store.lock().await;
        state.settlement().user_receipt(&self.id).cloned()
    }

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

#[derive(Debug, thiserror::Error)]
pub(in crate::services::chat) enum BeginError {
    #[error("native control actor superseded")]
    Superseded,
    #[error("native control current attempt ambiguous")]
    Ambiguous,
    #[error("native control has no committed key authority")]
    Uncommitted,
    #[error("{0}")]
    Unavailable(String),
}

impl From<String> for BeginError {
    fn from(detail: String) -> Self {
        Self::Unavailable(detail)
    }
}

pub(in crate::services::chat) async fn begin_end(
    owners: Option<&ChannelOwners>,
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
    .map_err(|e| e.to_string())
}

pub(in crate::services::chat) async fn begin(
    owners: Option<&ChannelOwners>,
    channel: u64,
    turn: ControlTurn<'_>,
    kind: NativeControlKind,
    mailbox: impl Fn() -> Option<ChannelMailboxHandle>,
) -> Result<Authority, BeginError> {
    let Some(owners) = owners else {
        return Ok(Authority::Ordinary);
    };
    if matches!(turn, ControlTurn::Live(token) if token.turn_nonce().is_none()) {
        return Ok(Authority::Ordinary);
    }
    let Some(store) = owners.existing(channel).await? else {
        return Ok(Authority::Ordinary);
    };
    let current_actor = mailbox()
        .ok_or_else(|| BeginError::Unavailable("native control mailbox unavailable".into()))?;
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
        return Err(BeginError::Superseded);
    }
    let mut state = store.lock().await;
    let settlement = state.settlement();
    let active = snapshot.active_user_message_id.map(|id| id.get());
    let opener = match turn {
        ControlTurn::Restarted {
            codex_opener: Some(row),
            ..
        } => settlement
            .attempts()
            .find_map(|(id, _)| (settlement.user_receipt(id)?.0 == row).then_some(id)),
        _ => None,
    };
    let matches = settlement.attempts().filter_map(|(id, candidate)| {
        let attr = candidate.attribution.as_ref()?;
        let phase = &candidate.phase;
        let held = match turn {
            ControlTurn::Live(token) => {
                let episode = attr.owning_episode.as_ref()?;
                token.turn_nonce() == Some(episode.turn_nonce.as_str())
                    && active == Some(episode.user_message_id)
                    && !matches!(phase, Retired { .. } | NotSent { .. } | Abandoned { .. })
            }
            ControlTurn::Restarted {
                execution,
                turn_nonce,
                ..
            } => {
                let owned = match &attr.owning_episode {
                    Some(e) => turn_nonce == Some(e.turn_nonce.as_str()),
                    None => opener.is_some(),
                };
                owned
                    && opener.is_none_or(|opener| opener == id)
                    && phase.may_have_sent()
                    && phase.unresolved()
                    && execution.holds_target(&json!(attr.key.attempt.target))
            }
        };
        held.then(|| (id.clone(), phase.unresolved()))
    });
    let id = match matches.take(2).collect::<Vec<_>>().as_slice() {
        [] => return Ok(Authority::Ordinary),
        [(id, false)] => return Ok(Authority::Settled(store.clone(), id.clone())),
        [(id, true)] => id.clone(),
        _ => return Err(BeginError::Ambiguous),
    };
    if kind == NativeControlKind::Stop
        && settlement.native_control_result(&id) == Some(NativeControlResult::InterruptAccepted)
    {
        return Ok(Authority::AlreadyRequested);
    }
    let authority = settlement.stop_fence(&id).ok_or(BeginError::Uncommitted)?;
    let event = settlement
        .request_native_control(authority.clone(), &snapshot, kind)
        .map_err(|_| BeginError::Superseded)?;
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
            return Err(BeginError::Superseded);
        }
        claim
            .permit
            .authorize(
                claim.store.lock().await.settlement(),
                &claim.authority,
                &current,
            )
            .map_err(|error| BeginError::Unavailable(format!("{error:?}")))
    }
    .await;
    if let Err(error) = authorized {
        claim.record(NativeControlResult::Unconfirmed).await?;
        return Err(error);
    }
    Ok(Authority::Claimed(Box::new(claim)))
}
