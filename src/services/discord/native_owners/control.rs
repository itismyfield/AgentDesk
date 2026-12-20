use std::sync::Arc;

use super::{ChannelOwner, ChannelOwners};
use crate::services::turn_orchestrator::ChannelMailboxHandle;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, ControlFence, NativeControlKind, NativeControlPermit,
    NativeControlResult,
};
use adk_runtime::services::provider::CancelToken;

pub(in crate::services::discord) enum Authority {
    Ordinary,
    AlreadyRequested,
    Claimed(Box<Claim>),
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

pub(in crate::services::discord) async fn begin_end<C, R>(
    owners: Option<&ChannelOwners<C, R>>,
    channel: u64,
    token: &Arc<CancelToken>,
    mailbox: impl Fn() -> Option<ChannelMailboxHandle>,
) -> Result<Authority, String> {
    begin(
        owners,
        channel,
        token,
        NativeControlKind::Terminate,
        mailbox,
    )
    .await
}

pub(in crate::services::discord) async fn begin<C, R>(
    owners: Option<&ChannelOwners<C, R>>,
    channel: u64,
    token: &Arc<CancelToken>,
    kind: NativeControlKind,
    mailbox: impl Fn() -> Option<ChannelMailboxHandle>,
) -> Result<Authority, String> {
    let Some(owners) = owners else {
        return Ok(Authority::Ordinary);
    };
    let Some(nonce) = token.turn_nonce() else {
        return Ok(Authority::Ordinary);
    };
    let Some(store) = owners.existing(channel).await? else {
        return Ok(Authority::Ordinary);
    };
    let current_actor = mailbox().ok_or("native control mailbox unavailable")?;
    let snapshot = current_actor
        .try_snapshot()
        .await
        .map_err(|e| format!("{e:?}"))?;
    if !snapshot
        .cancel_token
        .as_ref()
        .is_some_and(|active| Arc::ptr_eq(active, token))
    {
        return Err("native control actor superseded".into());
    }
    let mut state = store.lock().await;
    let matches: Vec<_> = state
        .settlement()
        .attempts()
        .filter_map(|(id, candidate)| {
            let episode = candidate.attribution.as_ref()?.owning_episode.as_ref()?;
            (episode.turn_nonce == nonce
                && snapshot.active_user_message_id.map(|id| id.get())
                    == Some(episode.user_message_id)
                && !matches!(
                    candidate.phase,
                    AttemptPhase::Retired { .. }
                        | AttemptPhase::NotSent { .. }
                        | AttemptPhase::Abandoned { .. }
                ))
            .then_some((id.clone(), candidate.phase.unresolved()))
        })
        .collect();
    let id = match matches.as_slice() {
        [] => return Ok(Authority::Ordinary),
        [(_, false)] => return Ok(Authority::AlreadyRequested),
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
