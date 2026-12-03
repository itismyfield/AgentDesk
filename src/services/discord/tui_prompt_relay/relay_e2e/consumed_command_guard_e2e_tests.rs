//! The live record lands before the handler, catch-up re-reads it under the record lock
//! right before the enqueue commit, and a broken record never settles anything.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::discord_mock::{BOT_ID, HistoryQuery};
use super::stop_command_catch_up_e2e::{
    assert_no_unhandled, hold_a_turn, queued_ids, recent_snowflake_base, stop_the_turn_with,
};
use super::{PROVIDER_KEY, RelayE2eHarness, wait_until};
use crate::services::discord::catch_up::consumed_commands::test_gate::{self, Stage};
use crate::services::discord::runtime_store;

#[derive(Clone, Copy, Debug)]
enum Phase {
    One,
    Two,
}

fn record_path() -> std::path::PathBuf {
    let root = runtime_store::last_message_root().expect("an isolated runtime root");
    root.join(PROVIDER_KEY)
        .join(format!("{}.consumed.json", super::CHANNEL_ID))
}

/// Keep the scanner before the incoming scenario while the live cursor tracks the active turn.
fn leave_the_scan_to_phase2(harness: &RelayE2eHarness, active: u64, frontier: u64, newest: u64) {
    runtime_store::save_last_message_id(PROVIDER_KEY, super::CHANNEL_ID, newest);
    harness.seed_scanner_checkpoint(frontier);
    harness
        .shared
        .last_message_ids
        .insert(harness.channel_id, active);
}

fn assert_phase1_read_past(harness: &RelayE2eHarness, frontier: u64) {
    assert_eq!(
        harness.history_queries(),
        vec![
            HistoryQuery {
                limit: Some(50),
                before: None,
                after: Some(frontier)
            },
            HistoryQuery {
                limit: Some(20),
                before: None,
                after: None
            },
        ],
        "phase 1 reads the earlier snapshot; phase 2 alone sees the incoming scenario"
    );
}

async fn reveal_to_phase2(harness: &RelayE2eHarness, history: &[(u64, &str, bool)]) {
    assert!(
        harness.wait_for_held_history(Duration::from_secs(5)).await,
        "the first After GET must be held before reading the old history"
    );
    harness.hold_next_history();
    harness.release_held_history();
    assert!(
        harness.wait_for_held_history(Duration::from_secs(5)).await,
        "the phase 2 GET must be held after the empty After response"
    );
    assert_eq!(harness.history_queries().len(), 2);
    eprintln!("phase2 history GET held after the empty After snapshot");
    harness.seed_channel_history(history);
    harness.release_held_history();
}

/// A command consumed after classification is refused at the commit in either phase, with or
/// without a leading mention, while an unconsumed command of the same spelling recovers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_consumed_after_classification_is_refused_at_the_commit() {
    let mention = format!("<@{BOT_ID}> ");
    let nick_mention = format!("<@!{BOT_ID}> ");
    for prefix in ["", mention.as_str(), nick_mention.as_str()] {
        for phase in [Phase::One, Phase::Two] {
            let case = format!("{prefix:?} {phase:?}");
            let harness = RelayE2eHarness::start().await;
            harness.register_channel_in_role_map();
            let base = recent_snowflake_base();
            let (answered, active, dropped, stop, missed) =
                (base | 1, base | 2, base | 3, base | 4, base | 5);
            let (dropped_text, stop_text) =
                (format!("{prefix}!skill review"), format!("{prefix}!stop"));
            let history = [
                (answered, "bot answer", true),
                (dropped, &dropped_text, false),
                (stop, &stop_text, false),
                (missed, "question the gateway dropped", false),
            ];
            if let Phase::Two = phase {
                harness.seed_channel_history(&[(answered, "bot answer", true)]);
            } else {
                harness.seed_channel_history(&history);
            }
            let (_turn, token) = hold_a_turn(&harness, active).await;
            if let Phase::Two = phase {
                leave_the_scan_to_phase2(&harness, active, answered, missed);
                harness.hold_next_history();
            }
            let (held, release) = test_gate::hold(Stage::BeforeLock, stop);
            let sweep = harness.spawn_catch_up();
            if let Phase::Two = phase {
                reveal_to_phase2(&harness, &history).await;
            }
            let parked = tokio::time::timeout(Duration::from_secs(5), held.notified()).await;
            assert!(
                parked.is_ok(),
                "{case}: the sweep must classify the stop as recoverable"
            );
            eprintln!("BeforeLock(stop) reached: {case}");
            stop_the_turn_with(&harness, &token, stop, &stop_text).await;
            release.notify_one();
            sweep.await.expect("the sweep finishes");
            if let Phase::Two = phase {
                assert_phase1_read_past(&harness, answered);
            }

            assert_eq!(queued_ids(&harness).await, vec![dropped, missed], "{case}");
            // The refusal leaves a retry; the next sweep settles the stop from the record.
            harness.run_catch_up().await;
            assert_eq!(
                queued_ids(&harness).await,
                vec![dropped, missed],
                "{case}: rescan"
            );
            assert_no_unhandled(&harness);
        }
    }
}
