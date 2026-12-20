use super::SharedData;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, ChannelStore, Disposition, EffectClaim, EffectConfirmation, NativeControlResult,
    OriginalGroup,
};
use poise::serenity_prelude::ChannelId;
use serde_json::Value;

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
    for id in attempts {
        cancel_captured(
            owner,
            &crate::domain::provider::ProviderKind::Claude,
            channel,
            &id,
        )
        .await?;
    }
    Ok(())
}

pub async fn cancel_captured(
    store: &crate::services::discord::native_owners::ChannelOwner,
    provider: &crate::domain::provider::ProviderKind,
    channel: u64,
    id: &AttemptId,
) -> Result<(), String> {
    let ticket = store
        .lock()
        .await
        .native_ticket(id)
        .ok_or("native control ticket missing")?;
    let row = super::active_supply::capture_row(provider, channel, &ticket)?;
    settle_owned(
        &mut *store.lock().await,
        id,
        row.as_ref(),
        Settle::Cancelled,
    )
    .await
}

pub async fn cancel_owned(
    store: &crate::services::discord::native_owners::ChannelOwner,
    id: &AttemptId,
    row: &crate::services::discord::inflight::InflightTurnState,
) -> Result<(), String> {
    settle_owned(&mut *store.lock().await, id, Some(row), Settle::Cancelled).await
}

enum Settle {
    Cancelled,
    Operator(Option<uuid::Uuid>),
    Closed([u64; 2]),
}

impl crate::services::discord::native_owners::ChannelOwner {
    pub async fn release_closed<P: Send>(
        &self,
        shared: &std::sync::Arc<SharedData>,
        (id, revision): (&AttemptId, u64),
        row: &InflightTurnState,
        range: [u64; 2],
        pin: impl FnOnce() -> Result<P, String> + Send,
    ) -> Result<bool, String> {
        let owners = (shared.restart.native_channel_owners.get()).ok_or("native owners missing")?;
        {
            let mut state = self.lock().await;
            if state.settlement().revision() != revision {
                return Err("closed episode registrations changed".into());
            }
            let _pin = pin()?;
            settle_owned(&mut state, id, Some(row), Settle::Closed(range)).await?;
        }
        (owners.effects().drive)(shared, self, id).await
    }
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
    settle_owned(
        &mut *owner.lock().await,
        &id,
        Some(row),
        Settle::Operator(hold_bound_notice),
    )
    .await?;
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

pub(super) fn capture_effect_row(mut row: InflightTurnState) -> serde_json::Result<Value> {
    row.full_response = String::new();
    serde_json::to_value(row)
}

async fn settle_owned(
    state: &mut ChannelStore,
    id: &AttemptId,
    row: Option<&InflightTurnState>,
    settle: Settle,
) -> Result<(), String> {
    use crate::services::turn_orchestrator::native_settlement::{
        Command, Control, EffectCapture, EffectReason,
    };
    let input = state
        .settlement()
        .attempt(id)
        .ok_or("native control attempt missing")?;
    if !input.phase.unresolved() {
        return Ok(());
    }
    let attribution = input.attribution.as_ref();
    let episode = attribution.and_then(|attribution| attribution.owning_episode.as_ref());
    let exact = attribution
        .zip(episode)
        .is_some_and(|(attribution, episode)| {
            row.is_none_or(|row| {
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
    let row_json = row
        .map(|row| capture_effect_row(row.clone()))
        .transpose()
        .map_err(|error| error.to_string())?;
    let confirmed_at = match (&settle, row.and_then(|row| row.terminal_receipt)) {
        (Settle::Closed(_), Some(stamp)) => stamp.confirmed_at,
        _ => chrono::Utc::now(),
    };
    let (control, reason, terminal) = match settle {
        Settle::Operator(hold_bound_notice) => (
            Control::OperatorReleased {
                row: row_json.clone(),
                hold_bound_notice,
            },
            EffectReason::OperatorReleased { hold_bound_notice },
            crate::db::turns::TerminalOutcome::Failed,
        ),
        Settle::Closed(range) => (
            Control::ClosedEpisode {
                row: row_json.clone(),
                range,
            },
            EffectReason::Outcome,
            crate::db::turns::TerminalOutcome::Completed,
        ),
        Settle::Cancelled => (
            Control::Cancelled {
                row: row_json.clone(),
            },
            EffectReason::Outcome,
            crate::db::turns::TerminalOutcome::Cancelled,
        ),
    };
    let capture = EffectCapture {
        joined: Vec::new(),
        row: row_json,
        proof: None,
        origins: match row {
            Some(row) => crate::services::discord::receipt_settle::receipt_origins(
                row,
                &row.provider_kind()
                    .ok_or("native control provider unavailable")?,
                terminal,
            ),
            None => serde_json::from_value(
                episode
                    .and_then(|episode| episode.extra.get("execution"))
                    .ok_or("native control row missing")?["input_origin_ids"]
                    .clone(),
            )
            .map_err(|error| error.to_string())?,
        },
        confirmed_at,
        reason,
    };
    state
        .publish_effect(id.clone(), Command::CommitControl(control), capture)
        .await
        .map_err(|error| format!("{error:?}"))
}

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
