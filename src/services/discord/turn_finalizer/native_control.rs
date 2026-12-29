use super::{Arc, CancelToken, SharedData};
use crate::domain::ids::ChannelId;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, ChannelStore, Command, Control, Disposition, EffectCapture, EffectClaim,
    EffectConfirmation, EffectReason, OriginalGroup,
};

impl super::native_effects::NativeEffectPorts<'_> {
    pub async fn settle_idle(&self, channel: ChannelId, token: &Arc<CancelToken>) {
        let (Some(nonce), Some(mailbox)) = (token.turn_nonce(), self.shared.mailbox_peek(channel))
        else {
            return;
        };
        let Ok(current) = mailbox.try_snapshot().await else {
            return;
        };
        let (Some(active), Some(message)) = (current.cancel_token, current.active_user_message_id)
        else {
            return;
        };
        if !Arc::ptr_eq(&active, token) || current.active_turn_nonce.as_deref() != Some(nonce) {
            return;
        }
        let Some(owners) = self.shared.restart.native_channel_owners.get() else {
            return;
        };
        let Ok(Some(owner)) = owners.existing(channel.get()).await else {
            return;
        };
        let active = super::active_supply::active_hosted(
            &*owner.lock().await,
            self.shared.provider.as_str(),
            true,
            true,
        );
        let mut matching = active.iter().filter(|(_, ticket)| {
            ticket.owning_episode.as_ref().is_some_and(|episode| {
                episode.turn_nonce == nonce && episode.user_message_id == message.get()
            })
        });
        if let (Some((id, _)), None) = (matching.next(), matching.next()) {
            self.settle_if_answered(&owner, id).await;
        }
    }
}

impl crate::services::discord::native_owners::ChannelOwner {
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
