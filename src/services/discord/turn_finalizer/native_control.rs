use super::{Arc, CancelToken, SharedData};
use crate::domain::human_input::native_source::{Execution, Ticket};
use crate::domain::ids::ChannelId;
use crate::services::discord::native_owners::ChannelOwner;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, AttemptPhase, ChannelStore, Command, Control, Disposition, EffectCapture,
    EffectClaim, EffectConfirmation, EffectReason, OriginalGroup,
};

pub(super) fn active_hosted(
    state: &ChannelStore,
    provider: &str,
    keyed: bool,
    receipted: bool,
) -> Vec<(AttemptId, Ticket)> {
    let settlement = state.settlement();
    settlement
        .attempts()
        .filter_map(|(id, input)| {
            let running = match input.phase {
                AttemptPhase::Keyed { .. } => keyed,
                AttemptPhase::Receipted { .. } => receipted,
                _ => false,
            };
            (running && !settlement.native_control_ends(id)).then_some(())?;
            let attr = input.attribution.as_ref()?;
            attr.owning_episode.as_ref()?;
            let attempt = &attr.key.attempt;
            (attempt.provider == provider
                && matches!(attempt.target.execution(), Some(Execution::Hosted(_))))
            .then_some(())?;
            Some((id.clone(), state.native_ticket(id)?))
        })
        .collect()
}

pub(super) async fn idle_attempt(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    token: &Arc<CancelToken>,
) -> Option<(Arc<ChannelOwner>, AttemptId)> {
    let nonce = token.turn_nonce()?;
    let current = shared.mailbox_peek(channel)?.try_snapshot().await.ok()?;
    let message = current.active_user_message_id?.get();
    if !Arc::ptr_eq(current.cancel_token.as_ref()?, token)
        || current.active_turn_nonce.as_deref() != Some(nonce)
    {
        return None;
    }
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(channel.get()).await.ok()??;
    let active = active_hosted(&*owner.lock().await, shared.provider.as_str(), true, true);
    let mut matching = active.into_iter().filter(|(_, ticket)| {
        ticket.owning_episode.as_ref().is_some_and(|episode| {
            episode.turn_nonce == nonce && episode.user_message_id == message
        })
    });
    let (id, _) = matching.next()?;
    matching.next().is_none().then_some((owner, id))
}

impl ChannelOwner {
    pub async fn cancel_owned(&self, id: &AttemptId) -> Result<(), String> {
        cancel_attempt(&mut *self.lock().await, id).await
    }
}

pub(super) async fn cancel_attempt(state: &mut ChannelStore, id: &AttemptId) -> Result<(), String> {
    let input = state
        .settlement()
        .attempt(id)
        .ok_or("native control attempt missing")?;
    if !input.phase.unresolved() {
        return Ok(());
    }
    let origins = input
        .attribution
        .as_ref()
        .and_then(|attribution| attribution.owning_episode.as_ref())
        .and_then(|episode| episode.extra.get("execution"))
        .map(|context| serde_json::from_value(context["input_origin_ids"].clone()))
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let capture = EffectCapture {
        joined: Vec::new(),
        row: None,
        proof: None,
        origins,
        confirmed_at: chrono::Utc::now(),
        reason: EffectReason::Outcome,
    };
    let command = Command::CommitControl(Control::Cancelled { row: None });
    state
        .publish_effect(id.clone(), command, capture)
        .await
        .map_err(|error| format!("{error:?}"))
}

pub(super) async fn release_lease(
    shared: &std::sync::Arc<SharedData>,
    claim: &EffectClaim,
    original: &OriginalGroup,
    ended: bool,
) -> Result<EffectConfirmation, String> {
    let episode = claim.episode().ok_or("native release without a primary")?;
    use EffectConfirmation::{LeaseReleased, LeaseSuperseded};
    let channel = ChannelId::new(claim.channel());
    let previous = episode.generation < shared.restart.current_generation;
    let persistence = shared.queue_persistence_context(&shared.provider);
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
        None if idle && (ended || claim.superseded()) => return Ok(LeaseSuperseded),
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
