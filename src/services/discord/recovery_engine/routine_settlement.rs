use super::completion_delivery::commit_captured_ready_delivery;
use super::*;
use crate::services::agent_protocol::NativeTerminalKind;
use crate::services::discord::turn_bridge::NoVisibleResultLease;

pub(super) async fn settle_routine_no_visible(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    saved: &inflight::InflightTurnState,
) -> bool {
    if saved.terminal_receipt.is_some()
        || saved.tui_terminal_kind == Some(NativeTerminalKind::Aborted)
        || !saved.routine_presentation.quiet(&saved.full_response)
        || (!saved.routine_presentation.holds_body() && saved.tmux_session_name.is_some())
    {
        return false;
    }
    let Some(channel) = inflight::opt_channel_id(saved.channel_id) else {
        return true;
    };
    let owner = super::mailbox_snapshot(shared, channel).await;
    if crate::services::provider::cancel_requested(owner.cancel_token.as_deref()) {
        return false;
    }
    if owner.cancel_token.is_some()
        || saved.rebind_origin
        || saved.runtime_kind_unknown_on_disk
        || saved.version > inflight::inflight_state_version()
    {
        return true;
    }
    let mut row = saved.clone();
    if (row.restart_mode.is_some() && shared.pg_pool.is_none())
        || !super::restore_inflight::replay_hold::hydrate_replay_hold(
            shared.pg_pool.as_ref(),
            &mut row,
            shared.restart.replay_restart.get(),
        )
        .await
    {
        return true;
    }
    if row.restart_mode.is_some() {
        let Some(adopted) = commit_captured_ready_delivery(
            &shared.mailbox(channel),
            CapturedReadyDeliveryCommit {
                shared: shared.clone(),
                state: row,
                actor: None,
                quiet_restart_generation: Some(shared.restart.current_generation),
                delivery: RecoveryRelayOutcome::Delivered.into(),
            },
        )
        .await
        else {
            return true;
        };
        row = adopted.state;
    }
    let current = inflight::load_inflight_state_read_only(provider, row.channel_id);
    if current.as_ref().is_none_or(|current| {
        !inflight::InflightEpisodePin::from_state(&row).matches_state(current)
            || current.save_generation != row.save_generation
    }) {
        return true;
    }
    let Some(lease_owner) = inflight::opt_channel_id(row.delivery_record_owner_channel_id()) else {
        return true;
    };
    let Some(lease) =
        NoVisibleResultLease::acquire(shared, lease_owner, &row, Some(row.last_offset))
    else {
        return true;
    };
    let Some(committed) = commit_captured_ready_delivery(
        &shared.mailbox(channel),
        CapturedReadyDeliveryCommit {
            shared: shared.clone(),
            state: row,
            actor: None,
            quiet_restart_generation: None,
            delivery: RecoveryRelayOutcome::Delivered.into(),
        },
    )
    .await
    else {
        return true;
    };
    row = committed.state;
    if !lease.commit_and_advance(shared, lease_owner, row.tmux_session_name.as_deref()) {
        return true;
    }
    if row.replay_rerun_blocked()
        || !crate::services::discord::receipt_settle::record_or_stamp(
            shared.pg_pool.as_ref(),
            &row,
            crate::services::discord::receipt_settle::body_outcome(&row.full_response),
        )
        .await
    {
        return true;
    }
    let snapshot = crate::services::discord::turn_finalizer::SyntheticClaimSnapshot::from_row(&row);
    super::idle_captured_response::retire_captured_ready_response(
        shared,
        provider,
        &row,
        snapshot,
        |snapshot| {
            super::idle_captured_response::finish_recovered_turn_mailbox_for_captured_state(
                shared, provider, &row, snapshot,
            )
        },
    )
    .await;
    true
}
