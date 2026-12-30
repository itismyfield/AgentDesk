use std::time::Duration;

use super::RelayE2eHarness;
use super::discord_mock::BOT_ID;
use super::stop_command_catch_up_e2e::{
    assert_no_unhandled, queued_ids, recent_snowflake_base, stop_the_turn_with,
};
use crate::services::chat::catch_up::consumed_commands::test_gate::{self, Stage};
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_consumed_after_classification_is_refused_at_the_commit() {
    let mention = format!("<@{BOT_ID}> ");
    let nick_mention = format!("<@!{BOT_ID}> ");
    for prefix in ["", mention.as_str(), nick_mention.as_str()] {
        for resumed in [false, true] {
            let case = format!("{prefix:?} resumed={resumed}");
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
            if resumed {
                harness.seed_channel_history(&[(answered, "bot answer", true)]);
                harness.run_catch_up().await;
                harness.hold_next_history();
            } else {
                harness.seed_channel_history(&history);
            }
            let token = harness.hold_turn(active).await;
            let (held, release) = test_gate::hold(Stage::BeforeLock, stop);
            let sweep = harness.spawn_catch_up();
            if resumed {
                assert!(harness.wait_for_held_history(Duration::from_secs(5)).await);
                harness.seed_channel_history(&history);
                harness.release_held_history();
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

            assert_eq!(queued_ids(&harness).await, vec![dropped, missed], "{case}");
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
