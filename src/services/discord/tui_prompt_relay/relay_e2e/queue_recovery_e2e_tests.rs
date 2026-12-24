//! Phase-2 `catch_up` over the relay e2e mock: a message that is only queued is
//! not recovered yet, so the checkpoint stays before it until a turn takes it.

use super::RelayE2eHarness;
use super::stop_command_catch_up_e2e::{queued_ids, recent_snowflake_base};

const QUEUED_TEXT: &str = "queued question [queued-input]";
const FRESH_TEXT: &str = "fresh question [fresh-input]";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_queued_message_holds_the_checkpoint_while_it_waits() {
    let name = concat!(
        module_path!(),
        "::a_queued_message_holds_the_checkpoint_while_it_waits"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name) {
        return;
    }
    let harness = RelayE2eHarness::start().await;
    harness.register_channel_in_role_map();
    harness.cache_relay_transport();

    // Bot posts, then two user messages after the last bot reply: `queued` reaches
    // the mailbox through intake, `fresh` is only in history.
    let base = recent_snowflake_base();
    let ids: Vec<u64> = (1..=120).map(|sequence| base | sequence).collect();
    let (queued, fresh) = (ids[118], ids[119]);
    let history: Vec<(u64, &str, bool)> = ids
        .iter()
        .map(|id| match *id {
            id if id == queued => (id, QUEUED_TEXT, false),
            id if id == fresh => (id, FRESH_TEXT, false),
            id => (id, "bot noise", true),
        })
        .collect();
    harness.seed_channel_history(&history);

    harness.hold_turn(base | 500).await;
    harness
        .deliver_user_message(queued, QUEUED_TEXT)
        .await
        .expect("intake queues behind the active turn");
    assert_eq!(queued_ids(&harness).await, vec![queued]);
    // A live cursor lagging the durable queue: phase 1 resumes past the newest
    // intake and reads nothing, so phase 2 alone meets both messages.
    harness
        .shared
        .last_message_ids
        .insert(harness.channel_id, ids[10]);

    harness.run_catch_up().await;

    assert_eq!(
        queued_ids(&harness).await,
        vec![queued, fresh],
        "phase 2 must recover the fresh message and keep the queued one"
    );
    let checkpoint = harness.checkpoint().expect("the rewound cursor stays set");
    assert!(
        checkpoint < queued,
        "queue membership is not dispatch; checkpoint {checkpoint} passed queued {queued}"
    );

    let unhandled = harness.unhandled_requests();
    assert!(
        unhandled.is_empty(),
        "mock Discord swallowed production calls as 404: {unhandled:?}"
    );
}
