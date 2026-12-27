use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::RelayE2eHarness;
use crate::services::provider::CancelToken;

pub(super) fn recent_snowflake_base() -> u64 {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let discord_ms = chrono::Utc::now().timestamp_millis() - 30_000 - DISCORD_EPOCH_MS;
    u64::try_from(discord_ms).expect("after Discord epoch") << 22
}

pub(super) async fn queued_ids(harness: &RelayE2eHarness) -> Vec<u64> {
    let queue = harness.queue_items().await;
    let mut ids: Vec<u64> = queue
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

async fn stop_the_turn(harness: &RelayE2eHarness, token: &CancelToken, stop: u64) {
    stop_the_turn_with(harness, token, stop, "!stop").await;
}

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

async fn stop_before_a_dropped_question() -> (RelayE2eHarness, Arc<CancelToken>, [u64; 3]) {
    let harness = RelayE2eHarness::start().await;
    harness.register_channel_in_role_map();
    let base = recent_snowflake_base();
    let (answered, active, stop, missed) = (base | 1, base | 2, base | 3, base | 4);
    harness.seed_channel_history(&[
        (answered, "bot answer", true),
        (stop, "!stop", false),
        (missed, "question the gateway dropped", false),
    ]);
    let token = harness.hold_turn(active).await;
    (harness, token, [active, stop, missed])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_interrupts_an_active_turn_when_remote_history_is_unavailable_pg() {
    let mut database = None;
    let harness = RelayE2eHarness::start_bound_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        database = Some(db);
        pool
    })
    .await;
    harness.register_channel_in_role_map();
    let base = recent_snowflake_base();
    let token = harness.hold_turn(base | 1).await;
    harness.shared.pg_pool.as_ref().unwrap().close().await;
    let result = harness.deliver_user_message(base | 2, "!stop").await;
    assert!(
        token.cancelled.load(Ordering::SeqCst),
        "the active turn must stop even when remote history is unavailable: {result:?}"
    );
    result.unwrap();
    database.unwrap().drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_interrupts_a_turn_is_not_replayed_by_catch_up() {
    let (harness, token, [_, stop, missed]) = stop_before_a_dropped_question().await;
    stop_the_turn(&harness, &token, stop).await;

    harness.run_catch_up().await;

    assert_eq!(
        queued_ids(&harness).await,
        vec![missed],
        "catch-up must recover the dropped question and never the consumed stop"
    );
    assert_no_unhandled(&harness);
}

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
        let token = harness.hold_turn(active).await;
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
