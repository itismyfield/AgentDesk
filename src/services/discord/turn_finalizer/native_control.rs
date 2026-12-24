use super::SharedData;
use super::execution_context::ExecutionContext;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, ChannelStore, Command, Control, Disposition, EffectCapture, EffectClaim,
    EffectConfirmation, EffectReason, OriginalGroup,
};
use poise::serenity_prelude::ChannelId;

pub async fn cancel_owned(
    store: &crate::services::discord::native_owners::ChannelOwner,
    id: &AttemptId,
) -> Result<(), String> {
    cancel_attempt(&mut *store.lock().await, id).await
}

pub(super) async fn cancel_attempt(state: &mut ChannelStore, id: &AttemptId) -> Result<(), String> {
    let input = state
        .settlement()
        .attempt(id)
        .ok_or("native control attempt missing")?;
    if !input.phase.unresolved() {
        return Ok(());
    }
    let origins = match input
        .attribution
        .as_ref()
        .and_then(|attribution| attribution.owning_episode.as_ref())
    {
        None => Vec::new(),
        Some(episode) => serde_json::from_value(
            episode
                .extra
                .get("execution")
                .ok_or("native control context missing")?["input_origin_ids"]
                .clone(),
        )
        .map_err(|error| error.to_string())?,
    };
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
    turn: &ExecutionContext,
    original: &OriginalGroup,
    ended: bool,
) -> Result<EffectConfirmation, String> {
    let episode = claim.episode().ok_or("native release without a primary")?;
    use EffectConfirmation::{LeaseReleased, LeaseSuperseded};
    let channel = ChannelId::new(claim.channel());
    let previous = turn.born_generation < shared.restart.current_generation;
    let persistence = shared.queue_persistence_context(&turn.provider, channel);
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
