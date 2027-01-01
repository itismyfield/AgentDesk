use std::sync::atomic::Ordering;

use super::{GatewayEvent, RelayE2eHarness};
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

pub(super) async fn stop_the_turn_with(
    harness: &RelayE2eHarness,
    token: &CancelToken,
    stop: u64,
    text: &str,
    receive: GatewayEvent,
) {
    harness
        .deliver_user_message(stop, text, receive)
        .await
        .expect("live intake handles the command");
    assert!(
        token.cancelled.load(Ordering::SeqCst),
        "the command must interrupt the active turn"
    );
    let replies: Vec<_> = harness
        .messages()
        .into_iter()
        .filter_map(|(id, text)| (id == Some(stop)).then_some(text))
        .collect();
    assert_eq!(replies, [crate::services::chat::stop::STOPPING_RESPONSE]);
}

pub(super) fn assert_no_unhandled(harness: &RelayE2eHarness) {
    let unhandled = harness.unhandled_requests();
    assert!(unhandled.is_empty(), "{unhandled:?}");
}

pub async fn stop_interrupts_an_active_turn_when_remote_history_is_unavailable_pg(
    receive: GatewayEvent,
) {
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
    let result = harness
        .deliver_user_message(base | 2, "!stop", receive)
        .await;
    assert!(
        token.cancelled.load(Ordering::SeqCst),
        "the active turn must stop even when remote history is unavailable: {result:?}"
    );
    result.unwrap();
    database.unwrap().drop().await;
}
