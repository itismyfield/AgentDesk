//! A text command live intake already consumed must not come back as a catch-up
//! prompt, while every input it did not consume stays recoverable.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{AbortOnDrop, RelayE2eHarness};
use crate::services::discord::Error;
use crate::services::discord::catch_up::retry_state::arm_catch_up_retry_for_tests;
use crate::services::provider::CancelToken;

/// A snowflake base minted 30s ago, inside both catch-up age windows.
pub(super) fn recent_snowflake_base() -> u64 {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let discord_ms = chrono::Utc::now().timestamp_millis() - 30_000 - DISCORD_EPOCH_MS;
    u64::try_from(discord_ms).expect("after Discord epoch") << 22
}

/// Every source message the queue carries; consecutive inputs merge into one entry.
pub(super) async fn queued_ids(harness: &RelayE2eHarness) -> Vec<u64> {
    let mailbox = harness.mailbox().await;
    let mut ids: Vec<u64> = mailbox
        .intervention_queue
        .iter()
        .flat_map(|intervention| {
            std::iter::once(intervention.message_id)
                .chain(intervention.source_message_ids.iter().copied())
        })
        .map(|id| id.get())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Holds a live turn on `active` at its placeholder POST, leaving the mailbox busy.
pub(super) async fn hold_a_turn(
    harness: &RelayE2eHarness,
    active: u64,
) -> (AbortOnDrop<Result<(), Error>>, Arc<CancelToken>) {
    let held = harness
        .spawn_turn_held_at_placeholder(active, "long running work", super::PLACEHOLDER_HOLD_LIMIT)
        .await;
    let token = harness
        .mailbox()
        .await
        .cancel_token
        .expect("an active turn");
    (held, token)
}

/// Interrupts the held turn with a live `!stop`, which posts no reply.
async fn stop_the_turn(harness: &RelayE2eHarness, token: &CancelToken, stop: u64) {
    stop_the_turn_with(harness, token, stop, "!stop").await;
}

/// [`stop_the_turn`] with the command spelled as `text` (a leading mention allowed).
pub(super) async fn stop_the_turn_with(
    harness: &RelayE2eHarness,
    token: &CancelToken,
    stop: u64,
    text: &str,
) {
    harness
        .deliver_user_message(stop, text)
        .await
        .expect("live intake handles the command");
    assert!(
        token.cancelled.load(Ordering::SeqCst),
        "the command must interrupt the active turn"
    );
    assert!(
        !harness
            .messages()
            .iter()
            .any(|(reply_to, _)| *reply_to == Some(stop)),
        "an interrupting stop answers nothing: {:?}",
        harness.messages()
    );
}

pub(super) fn assert_no_unhandled(harness: &RelayE2eHarness) {
    let unhandled = harness.unhandled_requests();
    assert!(unhandled.is_empty(), "{unhandled:?}");
}

/// Ids `answered < active < stop < missed`, history without any reply to the stop.
async fn stop_before_a_dropped_question() -> (
    RelayE2eHarness,
    AbortOnDrop<Result<(), Error>>,
    Arc<CancelToken>,
    [u64; 3],
) {
    let harness = RelayE2eHarness::start().await;
    harness.register_channel_in_role_map();
    let base = recent_snowflake_base();
    let (answered, active, stop, missed) = (base | 1, base | 2, base | 3, base | 4);
    harness.seed_channel_history(&[
        (answered, "bot answer", true),
        (stop, "!stop", false),
        (missed, "question the gateway dropped", false),
    ]);
    let (held, token) = hold_a_turn(&harness, active).await;
    (harness, held, token, [active, stop, missed])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_interrupts_a_turn_is_not_replayed_by_catch_up() {
    let (harness, _held, token, [_, stop, missed]) = stop_before_a_dropped_question().await;
    stop_the_turn(&harness, &token, stop).await;

    harness.run_catch_up().await;

    assert_eq!(
        queued_ids(&harness).await,
        vec![missed],
        "catch-up must recover the dropped question and never the consumed stop"
    );
    assert_no_unhandled(&harness);
}

/// Consuming a stop says nothing about older input the gateway dropped, a
/// question or an unanswered command alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_keeps_earlier_dropped_input_recoverable() {
    let mut lost = Vec::new();
    for dropped in ["question the gateway dropped", "!skill review"] {
        let harness = RelayE2eHarness::start().await;
        harness.register_channel_in_role_map();
        let base = recent_snowflake_base();
        let (answered, active, missed, stop) = (base | 1, base | 2, base | 3, base | 4);
        harness.seed_channel_history(&[
            (answered, "bot answer", true),
            (missed, dropped, false),
            (stop, "!stop", false),
        ]);
        let (_held, token) = hold_a_turn(&harness, active).await;
        stop_the_turn(&harness, &token, stop).await;

        harness.run_catch_up().await;

        let queued = queued_ids(&harness).await;
        if queued != vec![missed] {
            lost.push((dropped, queued));
        }
        assert_no_unhandled(&harness);
    }
    assert!(
        lost.is_empty(),
        "only the input before the stop recovers, never the stop: {lost:?}"
    );
}
