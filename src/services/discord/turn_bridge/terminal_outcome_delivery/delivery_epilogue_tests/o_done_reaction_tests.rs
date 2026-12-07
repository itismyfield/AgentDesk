//! O completion preserves the input's done reaction.
#![cfg(unix)]

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::discord::turn_view_reconciler::note_intake_turn_started_current;
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

/// A user message id the reaction view treats as a real Discord message.
const USER: u64 = 1_430_000_000_000_008_152;

#[tokio::test]
async fn confirmed_o_turn_marks_done_once_without_removing_done() {
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0);
    driver.inflight.runtime_kind = Some(ClaudeTui);
    driver.inflight.user_msg_id = USER;
    prove_claude_input(driver._temp.path(), &mut driver.inflight);
    assert!(completion_proof::input_confirmed(
        &ProviderKind::Claude,
        &driver.inflight,
        &driver.body,
    ));
    let selection = [(DRIVER_CHANNEL_ID, ClaudeTui)];
    let _selection_guard =
        crate::services::tui_o::cutover::test_override::force_channels(&selection);
    let (channel, user) = (ChannelId::new(DRIVER_CHANNEL_ID), MessageId::new(USER));
    let http = Arc::new(serenity::http::Http::new("test-token"));
    assert!(note_intake_turn_started_current(&driver.shared, &http, channel, user, "start").await);
    let (mut ctx, mut state) = driver.parts();
    ctx.user_msg_id = Some(user);
    state.terminal_full_replay_cleanup_msg_ids.clear();
    let output = await_within(run_terminal_outcome_delivery(ctx, state), WAIT_CAP).await;
    assert!(output.terminal_delivery_committed);
    assert!(!output.preserve_inflight_for_cleanup_retry);
    assert!(
        driver.publish_entries().is_empty(),
        "O owns the answer body"
    );
    let ops = driver
        .shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.message_id == user)
        .map(|op| (op.emoji, op.add))
        .collect::<Vec<_>>();
    assert!(!ops.contains(&('✅', false)), "{ops:?}");
    assert_eq!(
        ops.iter().filter(|op| **op == ('✅', true)).count(),
        1,
        "{ops:?}"
    );
}
