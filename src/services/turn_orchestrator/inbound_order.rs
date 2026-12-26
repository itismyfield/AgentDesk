use std::collections::HashSet;
use std::time::{Duration, Instant};

use poise::serenity_prelude::MessageId;

use super::{
    ActiveTurnKind, ChannelMailboxState, clear_pending_user_dispatch,
    pending_dispatch_lease_is_orphaned, record_valve_cleared_pending_dispatch,
};

pub(super) const INBOUND_ORDER_FAIL_OPEN_AFTER: Duration = Duration::from_secs(3 * 60);

const RESTORES_DISCOUNTED_PER_HEAD: u32 = 3;

#[derive(Debug, Default)]
pub(super) struct HeadRestoreStreak {
    head: HashSet<MessageId>,
    restores: u32,
}

pub(super) fn discount_restored_head(state: &mut ChannelMailboxState, head: &HashSet<MessageId>) {
    let streak = &mut state.inbound_restore_streak;
    if streak.head.is_disjoint(head) {
        streak.restores = 0;
    }
    streak.head.clone_from(head);
    streak.restores = streak.restores.saturating_add(1);
    if streak.restores <= RESTORES_DISCOUNTED_PER_HEAD {
        state.inbound_stall_ends_at = None;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TurnAdmissionOrder {
    #[default]
    Immediate,
    BehindQueue,
}

pub(super) fn pause_inbound_stall_for_turn(
    state: &mut ChannelMailboxState,
    turn_started: Option<Instant>,
) {
    if let (Some(ends_at), Some(held_since)) = (state.inbound_stall_ends_at, turn_started) {
        let stalled =
            (Instant::now() + INBOUND_ORDER_FAIL_OPEN_AFTER).saturating_duration_since(ends_at);
        state.inbound_stall_ends_at = Some(ends_at + held_since.elapsed().min(stalled));
    }
}

pub(super) fn claim_yields(
    state: &mut ChannelMailboxState,
    turn_kind: ActiveTurnKind,
    user_message_id: MessageId,
    admission_order: TurnAdmissionOrder,
) -> bool {
    let provider = super::injected_inputs::actor_provider(state);
    if super::injected_inputs::owns(provider, user_message_id) {
        return true;
    }
    let background = background_defers_claim(state, turn_kind);
    let order = inbound_order_defers_claim(state, user_message_id, admission_order);
    background || order
}

fn background_defers_claim(state: &ChannelMailboxState, turn_kind: ActiveTurnKind) -> bool {
    turn_kind.is_background()
        && (!state.intervention_queue.is_empty() || state.pending_user_dispatch.is_some())
}

fn retire_stalled_pending_dispatch(state: &mut ChannelMailboxState) {
    if let Some(cleared_id) = clear_pending_user_dispatch(state) {
        record_valve_cleared_pending_dispatch(state, cleared_id);
    }
}

fn inbound_order_defers_claim(
    state: &mut ChannelMailboxState,
    user_message_id: MessageId,
    admission_order: TurnAdmissionOrder,
) -> bool {
    if admission_order != TurnAdmissionOrder::BehindQueue {
        return false;
    }
    if state.pending_user_dispatch == Some(user_message_id)
        || state
            .pending_user_dispatch_source_ids
            .contains(&user_message_id)
    {
        state.inbound_stall_ends_at = None;
        state.inbound_restore_streak = HeadRestoreStreak::default();
        return false;
    }
    let foreign_backlog = state.intervention_queue.iter().any(|item| {
        item.message_id != user_message_id
            || item
                .source_message_ids
                .iter()
                .any(|id| *id != user_message_id)
    });
    let reserved =
        state.pending_user_dispatch.is_some() && !pending_dispatch_lease_is_orphaned(state);
    if !foreign_backlog && !reserved {
        state.inbound_stall_ends_at = None;
        return false;
    }
    let now = Instant::now();
    let ends_at = *state
        .inbound_stall_ends_at
        .get_or_insert(now + INBOUND_ORDER_FAIL_OPEN_AFTER);
    if now < ends_at {
        return true;
    }
    if reserved {
        retire_stalled_pending_dispatch(state);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::super::actor_hydrate_regression_tests::make_intervention;
    use super::*;

    fn with_queued(message_id: u64, created_at: Instant) -> ChannelMailboxState {
        let mut state = ChannelMailboxState::default();
        let queued = make_intervention(message_id, "queued", created_at);
        state.intervention_queue.push(queued);
        state
    }

    fn defers(state: &mut ChannelMailboxState, claim: u64) -> bool {
        inbound_order_defers_claim(
            state,
            MessageId::new(claim),
            TurnAdmissionOrder::BehindQueue,
        )
    }

    #[test]
    fn a_stalled_drain_fails_open_even_when_every_queued_item_is_fresh() {
        let mut state = with_queued(5_937_411, Instant::now());
        state.inbound_stall_ends_at = Some(Instant::now());

        assert!(!defers(&mut state, 5_937_412), "a wedged drain yields");
    }

    #[test]
    fn an_aged_queue_item_does_not_release_a_live_reservation() {
        let now = Instant::now();
        let aged = now.checked_sub(INBOUND_ORDER_FAIL_OPEN_AFTER + Duration::from_secs(1));
        let mut state = with_queued(5_937_421, aged.unwrap_or(now));
        state.pending_user_dispatch = Some(MessageId::new(5_937_422));

        assert!(defers(&mut state, 5_937_423), "the reservation holds");
    }
}

#[cfg(test)]
#[path = "inbound_order_restore_tests.rs"]
mod restore_tests;
