use super::SharedData;
use crate::domain::provider::ProviderKind;
use crate::domain::human_input::native_source::Execution;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, ChannelStore, Disposition, EffectClaim, EffectConfirmation, OriginalGroup,
};
use poise::serenity_prelude::ChannelId;
use serde_json::Value;

impl InflightTurnState {
    pub(in crate::services::discord) fn native_execution(&self) -> Option<Execution<'_>> {
        Execution::projection(
            self.hosted_execution_nonce.as_deref(),
            self.tmux_execution_nonce.as_deref(),
            self.tmux_session_name.as_deref(),
            self.hosted_record_id.is_some() || self.host_locator.is_some(),
        )
    }

    pub(in crate::services::discord) fn same_native_execution(&self, other: &Self) -> bool {
        self.native_execution()
            .is_some_and(|execution| other.native_execution() == Some(execution))
    }
}

pub async fn cancel_owned<'a>(
    store: &crate::services::discord::native_owners::ChannelOwner,
    id: &AttemptId,
    row: impl Into<Option<&'a InflightTurnState>>,
) -> Result<(), String> {
    settle_owned(&mut *store.lock().await, id, row.into(), Settle::Cancelled).await
}

pub(super) async fn cancel_ended(
    store: &mut ChannelStore,
    provider: &ProviderKind,
    channel: u64,
    id: &AttemptId,
) -> Result<(), String> {
    let ticket = store
        .native_ticket(id)
        .ok_or("native control ticket missing")?;
    let row = if let Some(episode) = ticket
            .owning_episode
            .as_ref()
            .filter(|e| !e.extra.contains_key("execution"))
    {
        let source = ticket.source.as_ref();
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            0,
            episode.user_message_id,
            0,
            String::new(),
            source.map(|s| s.session_id.clone()),
            ticket.key.owner().map(str::to_owned),
            source.map(|s| s.transcript.display().to_string()),
            None,
            0,
        );
        row.born_generation = episode.generation;
        row.turn_nonce = Some(episode.turn_nonce.clone());
        let nonce = ticket
            .key
            .execution_nonce()
            .ok_or("native execution missing")?
            .to_owned();
        match ticket.key.host() {
            Some("herdr") => row.hosted_execution_nonce = Some(nonce),
            Some("tmux") => row.tmux_execution_nonce = Some(nonce),
            _ => return Err("native execution unknown".into()),
        }
        Some(row)
    } else {
        None
    };
    settle_owned(store, id, row.as_ref(), Settle::Cancelled).await
}

enum Settle {
    Cancelled,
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
    let episode = input
        .attribution
        .as_ref()
        .and_then(|attribution| attribution.owning_episode.as_ref());
    let row_json = row
        .map(|row| capture_effect_row(row.clone()))
        .transpose()
        .map_err(|error| error.to_string())?;
    let confirmed_at = match (&settle, row.and_then(|row| row.terminal_receipt)) {
        (Settle::Closed(_), Some(stamp)) => stamp.confirmed_at,
        _ => chrono::Utc::now(),
    };
    let (control, reason, terminal) = match settle {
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
            None if episode.is_none() => Vec::new(),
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
    ended: bool,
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
