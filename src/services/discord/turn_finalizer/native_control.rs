use super::SharedData;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, Disposition, EffectClaim, EffectConfirmation, NativeControlResult,
};
use crate::services::turn_orchestrator::queued_head::{QueueIdentity, v2_types::AttemptRef};
use poise::serenity_prelude::{ChannelId, MessageId};

pub(super) async fn recover_terminated(
    owner: &crate::services::discord::native_owners::ChannelOwner,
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
        &crate::domain::provider::ProviderKind::Claude,
        channel,
    )?
    .ok_or("native terminated projection missing")?;
    for id in attempts {
        cancel_owned(owner, &id, &row).await?;
    }
    Ok(())
}

pub async fn cancel_owned(
    store: &crate::services::discord::native_owners::ChannelOwner,
    id: &AttemptId,
    row: &crate::services::discord::inflight::InflightTurnState,
) -> Result<(), String> {
    settle_owned(store, id, row, None).await
}

pub(super) async fn operator_release(
    shared: &std::sync::Arc<SharedData>,
    target: super::super::native_owners::Release<'_>,
    row: Option<&crate::services::discord::inflight::InflightTurnState>,
    hold_bound_notice: Option<uuid::Uuid>,
) -> Result<Option<bool>, String> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(None);
    };
    let Some(owner) = owners.existing(target.channel.get()).await? else {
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
                    episode.user_message_id == target.message
                        && episode.generation == target.generation
                        && episode.turn_nonce.as_str() == target.nonce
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
            == Some(target.channel.get())
    {
        return Err("hold-bound commit interrupted after control admission".into());
    }
    (owners.effects().drive)(shared, &owner, &id)
        .await
        .map(Some)
}

async fn settle_owned(
    store: &crate::services::discord::native_owners::ChannelOwner,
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
    let row_json = Some(
        super::native_effects::capture_effect_row(row.clone())
            .map_err(|error| error.to_string())?,
    );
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

pub(super) type OriginalGroup = (AttemptRef, Vec<QueueIdentity>);

pub(super) async fn release_lease(
    shared: &std::sync::Arc<SharedData>,
    claim: &EffectClaim,
    row: &InflightTurnState,
    original: &OriginalGroup,
) -> Result<EffectConfirmation, String> {
    let episode = claim.episode().ok_or("native release without a primary")?;
    use EffectConfirmation::{LeaseReleased, LeaseSuperseded};
    let channel = ChannelId::new(claim.channel());
    let previous = row.born_generation < shared.restart.current_generation;
    let provider = row.provider_kind().ok_or("native lease provider missing")?;
    let persistence = shared.queue_persistence_context(&provider, channel);
    let mailbox = shared.mailbox_peek(channel);
    let current = match mailbox.as_ref() {
        Some(mailbox) => mailbox
            .try_snapshot()
            .await
            .map_err(|error| format!("native lease mailbox unavailable: {error:?}"))?,
        None => Default::default(),
    };
    let idle = current.active_turn_nonce.is_none() && current.active_user_message_id.is_none();
    let active = match current.cancel_token {
        None if idle && claim.superseded() => return Ok(LeaseSuperseded),
        None if idle && previous => return Ok(LeaseReleased),
        None if idle => {
            let mailbox = mailbox.unwrap_or_else(|| shared.mailbox(channel));
            mailbox.v2_ensure_channel(&persistence, channel).await?;
            let (key, originals) = original.clone();
            let namespace = claim.attempt().namespace.clone();
            return mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native lease release queue not adopted")?
                        .confirms_native_release(&namespace, &key, &originals)?
                        .then_some(LeaseReleased)
                        .ok_or_else(|| "native lease release unconfirmed".into())
                })
                .await;
        }
        Some(active)
            if current.active_user_message_id.is_some()
                && current.active_turn_nonce.is_some()
                && current.active_turn_nonce.as_deref() == active.turn_nonce() =>
        {
            active
        }
        _ => return Err("native lease release unconfirmed".into()),
    };
    if active.turn_nonce() != Some(episode.turn_nonce.as_str()) {
        return Ok(LeaseSuperseded);
    }
    if current.active_user_message_id.map(|id| id.get()) != Some(episode.user_message_id) {
        return Err("native lease authority changed".into());
    }
    let mailbox = mailbox.ok_or("native lease mailbox unavailable")?;
    let result = mailbox
        .finish_native_primary(
            claim.clone(),
            original.clone(),
            active,
            std::time::Instant::now(),
            persistence,
        )
        .await
        .ok_or("native lease release claim missing episode")?;
    if let Some(error) = result.persistence_error {
        return Err(error);
    }
    let removed = result
        .removed_token
        .ok_or("native lease release rejected")?;
    mailbox.recovery_done().mark_done();
    if claim.outcome().disposition != Disposition::OperatorReleased {
        removed.mark_completion_cleanup();
    }
    crate::services::discord::saturating_decrement_global_active(shared);
    Ok(LeaseReleased)
}
