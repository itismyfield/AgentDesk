use super::RelayE2eHarness;
use super::stop_command_catch_up_e2e::recent_snowflake_base;

async fn harness_with_history(user_index: usize) -> (RelayE2eHarness, Vec<u64>) {
    let harness = RelayE2eHarness::start().await;
    harness.register_channel_in_role_map();
    let base = recent_snowflake_base();
    let ids: Vec<u64> = (1..=120).map(|sequence| base | sequence).collect();
    let history: Vec<(u64, &str, bool)> = ids
        .iter()
        .enumerate()
        .map(|(index, id)| {
            if index == user_index {
                (*id, "unanswered question", false)
            } else {
                (*id, "bot noise", true)
            }
        })
        .collect();
    harness.seed_channel_history(&history);
    (harness, ids)
}

async fn queued_message_ids(harness: &RelayE2eHarness) -> Vec<u64> {
    harness
        .queue_items()
        .await
        .iter()
        .map(|intervention| intervention.message_id.get())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recent_catch_up_pages_back_to_a_buried_user_message_and_stops() {
    let (harness, ids) = harness_with_history(0).await;

    harness.run_catch_up().await;

    let queries = harness.history_queries();
    assert!(queries.len() <= 4);
    assert!(
        queries
            .iter()
            .all(|q| q.limit.is_some_and(|limit| limit <= 50))
    );
    assert_eq!(queued_message_ids(&harness).await, vec![ids[0]]);
    assert_eq!(harness.checkpoint(), Some(ids[119]));
    assert!(
        harness.unhandled_requests().is_empty(),
        "{:?}",
        harness.unhandled_requests()
    );
}
