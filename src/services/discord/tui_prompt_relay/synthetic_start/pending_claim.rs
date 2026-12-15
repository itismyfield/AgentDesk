use super::*;
use crate::services::discord::tui_direct_pending_start::{self, ClaimOutcome, PendingStartView};

pub(in crate::services::discord::tui_prompt_relay) fn prepare_pending_start_restore(
    shared: &SharedData,
    provider: &str,
) {
    tui_direct_pending_start::mark_present_on_restore(shared, provider, |shared, record| {
        tracing::info!(
            provider = %record.provider,
            channel_id = record.channel_id,
            tmux_session_name = %record.tmux_session_name,
            anchor_message_id = record.anchor_message_id,
            "restored durable TUI-direct pending-start record on relay startup; respawning detached worker (prompt NOT resubmitted)"
        );
        spawn_pending_worker(shared, record);
    });
}

/// Persist a durable pending-start record and spawn the detached per-channel
/// worker. Returns immediately (non-blocking for the observer loop).
pub(in crate::services::discord::tui_prompt_relay) fn defer_synthetic_turn_start(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    prompt: &ObservedTuiPrompt,
    anchor_message_id: MessageId,
    lease: &ExternalInputRelayLease,
) {
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let record = super::super::super::tui_direct_pending_start::TuiDirectPendingStart {
        provider: provider.as_str().to_string(),
        channel_id: channel_id.get(),
        tmux_session_name: prompt.tmux_session_name.clone(),
        prompt_text: prompt.prompt.clone(),
        anchor_message_id: anchor_message_id.get(),
        lease_relay_owner: lease.relay_owner.as_str().to_string(),
        lease_runtime_kind: lease.runtime_kind.map(|k| k.as_str().to_string()),
        lease_turn_id: lease.turn_id.clone(),
        lease_session_key: lease.session_key.clone(),
        generation: shared.restart.current_generation,
        created_at_ms: now_ms,
        observed_at_ms: prompt.observed_at.timestamp_millis().max(0) as u64,
        state: super::super::super::tui_direct_pending_start::PendingStartState::Waiting,
        attempt_count: 0,
        captured_source: None,
        native_turn_id: prompt.native_turn_id.clone(),
        hosted_source: lease.hosted_source.clone(),
        hosted_source_checked: true,
    };
    if let Err(error) = super::super::super::tui_direct_pending_start::persist(&record) {
        tracing::warn!(
            provider = %record.provider,
            channel_id = record.channel_id,
            anchor_message_id = record.anchor_message_id,
            error = %error,
            "failed to persist durable TUI-direct pending-start record; spawning worker anyway off the in-memory presence index"
        );
    }
    spawn_pending_worker(shared, record);
}

pub(super) fn spawn_pending_worker(
    shared: &Arc<SharedData>,
    record: crate::services::discord::tui_direct_pending_start::TuiDirectPendingStart,
) {
    super::super::super::tui_direct_pending_start::spawn_worker(
        shared.clone(),
        record,
        pending_start_view_fn(),
        pending_start_claim_fn(),
        pending_start_abort_cleanup_fn(),
        super::super::synthetic_orphan_reclaim::pending_start_reclaim_orphan_fn(),
    );
}

/// The worker's per-poll view builder (see [`synthetic_start_prior_turn_view`]).
pub(in crate::services::discord::tui_prompt_relay) fn pending_start_view_fn()
-> super::super::super::tui_direct_pending_start::ViewFn {
    Box::new(|shared, record| {
        Box::pin(async move {
            let provider = ProviderKind::from_str_or_unsupported(&record.provider);
            let channel_id = ChannelId::new(record.channel_id);
            if !claim::synthetic_relay_has_consumer(
                shared,
                provider.as_str(),
                channel_id,
                &record.tmux_session_name,
            ) {
                return PendingStartView::NoConsumer;
            }
            PendingStartView::PriorTurn(
                synthetic_start_prior_turn_view(
                    shared,
                    &provider,
                    channel_id,
                    &record.tmux_session_name,
                    record.anchor_message_id,
                )
                .await,
            )
        })
    })
}

/// Restore the original lease locally and run the common admission path.
/// The provider prompt is never resubmitted.
pub(in crate::services::discord::tui_prompt_relay) fn pending_start_claim_fn()
-> super::super::super::tui_direct_pending_start::ClaimFn {
    Box::new(|shared, record| {
        Box::pin(async move {
            let Some(provider) = ProviderKind::from_str(&record.provider) else {
                return ClaimOutcome::Retry;
            };
            let channel_id = ChannelId::new(record.channel_id);
            let anchor_message_id = MessageId::new(record.anchor_message_id);
            // Rehydrate the external-input lease from the durable record's
            // fields (a restart clears the in-memory lease map). NEVER resubmit
            // the provider prompt — only the relay lease is restored.
            let mut lease = ExternalInputRelayLease::unassigned(Some(record.channel_id));
            lease.hosted_source = record.hosted_source.clone();
            lease.turn_id = record.lease_turn_id.clone();
            lease.session_key = record.lease_session_key.clone();
            lease.relay_owner = parse_external_input_relay_owner(&record.lease_relay_owner);
            lease.runtime_kind = record
                .lease_runtime_kind
                .as_deref()
                .and_then(RuntimeHandoffKind::from_label);
            let claim = claim::claim_tui_direct_synthetic_turn_inner::<true>(
                shared,
                &provider,
                channel_id,
                &record.tmux_session_name,
                (&record.prompt_text, anchor_message_id),
                &lease,
                (
                    record.captured_source.as_ref(),
                    record.native_turn_id.as_deref(),
                ),
            )
            .await;
            if claim.claimed {
                ClaimOutcome::Claimed
            } else if claim.relay_owner == ExternalInputRelayOwner::BridgeAdapter {
                ClaimOutcome::NoConsumer
            } else {
                ClaimOutcome::Retry
            }
        })
    })
}
