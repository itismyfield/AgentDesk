use super::{Arc, CancelToken, ChannelId, SharedData};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, ControlFence, NativeControlKind, NativeControlPermit,
    NativeControlResult,
};

pub(in crate::services::discord) enum Authority {
    Ordinary,
    AlreadyRequested,
    Claimed(Claim),
}

pub(in crate::services::discord) struct Claim {
    store: Arc<super::native_effects::ChannelOwner>,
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

    pub fn fence(&self) -> &ControlFence {
        &self.authority
    }
}

pub(in crate::services::discord) async fn begin(
    shared: &SharedData,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    kind: NativeControlKind,
) -> Result<Authority, String> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(Authority::Ordinary);
    };
    let Some(nonce) = token.turn_nonce() else {
        return Ok(Authority::Ordinary);
    };
    let Some(store) = owners.existing(channel.get()).await? else {
        return Ok(Authority::Ordinary);
    };
    let mailbox = shared
        .mailbox_peek(channel)
        .ok_or("native control mailbox unavailable")?;
    let snapshot = mailbox.try_snapshot().await.map_err(|e| format!("{e:?}"))?;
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
        let current = mailbox.try_snapshot().await.map_err(|e| format!("{e:?}"))?;
        if !shared
            .mailbox_peek(channel)
            .is_some_and(|current| current.same_actor(&mailbox))
        {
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
    Ok(Authority::Claimed(claim))
}

pub(super) async fn recover_terminated(
    owner: &super::native_effects::ChannelOwner,
    channel: u64,
) -> Result<(), String> {
    let attempts = {
        let state = owner.lock().await;
        state
            .settlement()
            .attempts()
            .filter(|(id, attempt)| {
                attempt.phase.unresolved()
                    && state.settlement().native_control_result(id)
                        == Some(NativeControlResult::Ended)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>()
    };
    if attempts.is_empty() {
        return Ok(());
    }
    let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
        &crate::services::provider::ProviderKind::Claude,
        channel,
    )?
    .ok_or("native terminated projection missing")?;
    for id in attempts {
        cancel_owned(owner, &id, &row).await?;
    }
    Ok(())
}

pub(in crate::services::discord) async fn cancel_owned(
    store: &super::native_effects::ChannelOwner,
    id: &AttemptId,
    row: &crate::services::discord::inflight::InflightTurnState,
) -> Result<(), String> {
    settle_owned(store, id, row, None).await
}

pub(super) async fn operator_release(
    shared: &std::sync::Arc<SharedData>,
    key: super::TurnKey,
    row: Option<&crate::services::discord::inflight::InflightTurnState>,
    hold_bound_notice: Option<uuid::Uuid>,
) -> Result<Option<bool>, String> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(None);
    };
    let Some(owner) = owners.existing(key.channel_id.get()).await? else {
        return Ok(None);
    };
    let id = {
        let state = owner.lock().await;
        let mut matching = state.settlement().attempts().filter(|(_, input)| {
            input
                .attribution
                .as_ref()
                .and_then(|attr| attr.owning_episode.as_ref())
                .is_some_and(|episode| {
                    episode.user_message_id == key.user_msg_id
                        && episode.generation == key.generation
                        && key.matches_episode_nonce(Some(&episode.turn_nonce))
                })
        });
        let Some((id, input)) = matching.next() else {
            return Ok(None);
        };
        if matching.next().is_some() {
            return Err("native operator release authority ambiguous".into());
        }
        if input.phase.outcome().is_some_and(|outcome| {
            outcome.disposition
            != crate::services::turn_orchestrator::native_settlement::Disposition::OperatorReleased
        }) {
            return Err("native operator release outcome fixed".into());
        }
        id.clone()
    };
    let row = row.ok_or("native operator release needs its captured projection")?;
    settle_owned(&owner, &id, row, Some(hold_bound_notice)).await?;
    #[cfg(any(test, feature = "test-support"))]
    if hold_bound_notice.is_some()
        && super::operator_release::HOLD_BOUND_COMMIT_INTERRUPT.with(|slot| slot.take())
            == Some(key.channel_id.get())
    {
        return Err("hold-bound commit interrupted after control admission".into());
    }
    super::native_effects::NativeEffectPorts::new(shared)
        .drive(&owner, &id)
        .await
        .map(Some)
}

async fn settle_owned(
    store: &super::native_effects::ChannelOwner,
    id: &AttemptId,
    row: &crate::services::discord::inflight::InflightTurnState,
    operator: Option<Option<uuid::Uuid>>,
) -> Result<(), String> {
    use crate::services::turn_orchestrator::native_settlement::{
        Command, Control, EffectCapture, EffectReason,
    };
    let mut state = store.lock().await;
    let input = state
        .settlement()
        .attempt(id)
        .ok_or("native control attempt missing")?;
    if !input.phase.unresolved() {
        return Ok(());
    }
    let exact = input.attribution.as_ref().is_some_and(|attribution| {
        attribution.owning_episode.as_ref().is_some_and(|episode| {
            row.channel_id == state.settlement().channel()
                && row.user_msg_id == episode.user_message_id
                && row.born_generation == episode.generation
                && row.turn_nonce.as_deref() == Some(episode.turn_nonce.as_str())
                && row.hosted_execution_nonce.as_deref()
                    == Some(attribution.key.attempt.target.execution_nonce.as_str())
        })
    });
    if !exact {
        return Err("native control row changed".into());
    }
    let provider = row
        .provider_kind()
        .ok_or("native control provider unavailable")?;
    let row_json = Some(serde_json::to_value(row).map_err(|error| error.to_string())?);
    let (control, reason, terminal) = match operator {
        Some(hold_bound_notice) => (
            Control::OperatorReleased {
                row: row_json.clone(),
                hold_bound_notice,
            },
            EffectReason::OperatorReleased { hold_bound_notice },
            crate::db::turns::TerminalOutcome::Failed,
        ),
        None => (
            Control::Cancelled {
                row: row_json.clone(),
            },
            EffectReason::Outcome,
            crate::db::turns::TerminalOutcome::Cancelled,
        ),
    };
    let capture = EffectCapture {
        row: row_json,
        proof: None,
        origins: crate::services::discord::receipt_settle::receipt_origins(
            row, &provider, terminal,
        ),
        confirmed_at: chrono::Utc::now(),
        reason,
    };
    state
        .publish_effect(id.clone(), Command::CommitControl(control), capture)
        .await
        .map_err(|error| format!("{error:?}"))
}
