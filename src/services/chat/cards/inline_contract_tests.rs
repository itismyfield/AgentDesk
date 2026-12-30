use std::sync::atomic::Ordering;

use super::inline_contract_test_support::{
    CHANNEL, Transport, WireCall, assert_inline, clients, database, deliver, snapshot,
};
use super::*;

#[path = "inline_contract_tests/retention_tests.rs"]
mod retention_tests;

const LEGACY_MESSAGE: u64 = 72_280_900;

fn event(
    task: &str,
    source: Option<&str>,
    status: Option<&str>,
    summary: &str,
    result: &str,
) -> TaskCardEvent {
    let status = status
        .map(|value| format!("<status>{value}</status>"))
        .unwrap_or_default();
    TaskCardEvent::from_task_prompt_with_source_event_id(
        CHANNEL,
        "claude",
        "inline-contract-session",
        &format!(
            "<task-notification><task-id>{task}</task-id>{status}<summary>{summary}</summary><result>{result}</result></task-notification>"
        ),
        source,
    )
}

fn monitor(source: Option<&str>, number: usize) -> TaskCardEvent {
    event(
        "monitor",
        source,
        None,
        "Monitor event: \"coord events\"",
        &format!("event-{number} *preview*\nsecond line\nthird line"),
    )
}

fn assert_notify_body_card(call: &WireCall, snippets: &[&str]) {
    assert_eq!(call.bot, "notify");
    assert!(call.message_id > 0);
    assert!(call.content.lines().count() > 1, "{call:?}");
    for snippet in snippets {
        assert!(
            call.content.contains(snippet),
            "missing {snippet:?}: {call:?}"
        );
    }
}

#[tokio::test]
async fn legacy_ambiguous_post_releases_only_the_claim_pg() {
    let (database, pool) = database("legacy POST without a receipt").await;
    let event = monitor(Some("legacy-post"), 1);
    let content = "original legacy card\nsecond line";
    let CardClaim::Owned(claimed) = store::claim_card_pg(
        &pool,
        &event.scope,
        "notify",
        content,
        &content_hash(content),
    )
    .await
    .unwrap() else {
        panic!("expected to own the initial POST lease");
    };
    let attempt = store::begin_card_post(&pool, &claimed).await.unwrap();
    let transport = Transport::default();
    let result =
        inline_delivery::reconcile_legacy(&pool, &clients("claude"), &transport, &claimed).await;
    assert!(
        matches!(result, Err(CardEnsureError::Ambiguous(_))),
        "{result:?}"
    );
    assert_eq!(transport.counts(), (0, 0));

    let saved = snapshot(&pool, &event).await;
    assert_eq!(saved.nonce, claimed.discord_nonce);
    assert_eq!(saved.content, content);
    assert_eq!(saved.message, None);
    let (state, released, error): (String, bool, String) = sqlx::query_as(
        "SELECT delivery_state, lease_owner IS NULL AND lease_expires_at IS NULL, last_error
         FROM task_notification_card_state
         WHERE discord_nonce = $1 AND post_started_at = $2",
    )
    .bind(&claimed.discord_nonce)
    .bind(attempt.started_at)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, "posting");
    assert!(released);
    assert_eq!(error, "no exact legacy POST receipt");
    database.drop().await;
}

#[tokio::test]
async fn monitor_without_source_replays_once_after_pool_restart_pg() {
    let (database, pool) = database("source-free Monitor durable payload replay").await;
    let first = monitor(None, 1);
    let receipt = deliver(&pool, &Transport::default(), &first).await;
    let before = snapshot(&pool, &first).await;
    pool.close().await;
    let pool = database.connect_and_migrate().await;
    let transport = Transport::default();
    let replay = deliver(&pool, &transport, &first).await;
    assert_eq!(receipt.message_id, replay.message_id);
    assert_eq!(transport.counts(), (0, 0));
    assert_eq!(snapshot(&pool, &first).await, before);
    let sourced = monitor(Some("source-discovered-after-restart"), 1);
    let aliased = deliver(&pool, &transport, &sourced).await;
    assert_eq!(aliased.message_id, receipt.message_id);
    assert_eq!(transport.counts(), (0, 0));
    assert_eq!(snapshot(&pool, &first).await, before);
    let separate_event = monitor(Some("different-source-same-payload"), 1);
    let separate = deliver(&pool, &transport, &separate_event).await;
    assert_eq!(separate.message_id, receipt.message_id);
    assert_eq!(transport.counts(), (0, 1));
    assert_eq!(snapshot(&pool, &first).await.count, 2);
    let second = monitor(None, 2);
    let next = deliver(&pool, &transport, &second).await;
    assert_eq!(next.message_id, receipt.message_id);
    assert_eq!(transport.counts(), (0, 2));
    assert_inline(&transport.latest(), "claude", "📡", "event-2");
    assert_eq!(snapshot(&pool, &second).await.count, 3);
    database.drop().await;
}

#[tokio::test]
async fn unavailable_provider_never_falls_back_to_notify_pg() {
    let (database, pool) = database("provider-required task delivery").await;
    let clients = CardDeliveryClients::new([CardBot::new("notify")]);
    let transport = Transport::default();
    let result = ensure_card(
        Some(&pool),
        &clients,
        &transport,
        &monitor(Some("missing-provider"), 1),
    )
    .await;
    assert!(
        result.is_err(),
        "missing provider must keep the delivery retryable"
    );
    assert_eq!(transport.counts(), (0, 0));
    database.drop().await;
}

#[tokio::test]
async fn concurrent_monitor_observation_posts_once_and_counts_once_pg() {
    let (database, pool) = database("concurrent Monitor observation dedup").await;
    let transport = Transport::default();
    let event = monitor(Some("concurrent-monitor"), 1);
    let (left, right) = tokio::join!(
        deliver(&pool, &transport, &event),
        deliver(&pool, &transport, &event),
    );
    assert_eq!(left.message_id, right.message_id);
    assert_eq!(transport.counts(), (1, 0));
    assert_eq!(snapshot(&pool, &event).await.count, 1);
    assert_inline(&transport.latest(), "claude", "📡", "event-1");
    database.drop().await;
}

#[tokio::test]
async fn monitor_failed_edit_retry_counts_the_event_once_pg() {
    let (database, pool) = database("Monitor PATCH retry preserves one observation count").await;
    let transport = Transport::default();
    let first = monitor(Some("edit-retry-first"), 1);
    let receipt = deliver(&pool, &transport, &first).await;
    let next = monitor(Some("edit-retry-next"), 2);
    transport.fail_next_edit.store(true, Ordering::Release);
    let failed = ensure_card(Some(&pool), &clients("claude"), &transport, &next).await;
    assert!(
        matches!(failed, Err(CardEnsureError::Transient(_))),
        "{failed:?}"
    );
    assert_eq!(transport.counts(), (1, 1));
    assert_eq!(
        snapshot(&pool, &next).await.count,
        1,
        "failed PATCH cannot commit an observation count"
    );
    let attempted_content = transport.latest().content;
    assert!(attempted_content.ends_with(" · 2회"));

    let retried = deliver(&pool, &transport, &next).await;
    assert_eq!(retried.message_id, receipt.message_id);
    assert_eq!(
        transport.counts(),
        (1, 2),
        "a failed PATCH must actually retry"
    );
    assert_eq!(transport.latest().content, attempted_content);
    assert_eq!(snapshot(&pool, &next).await.count, 2);
    let after = snapshot(&pool, &next).await;
    deliver(&pool, &transport, &next).await;
    assert_eq!(transport.counts(), (1, 2));
    assert_eq!(snapshot(&pool, &next).await, after);
    database.drop().await;
}

#[tokio::test]
async fn summary_then_body_completion_preserves_both_delivery_receipts_pg() {
    let (database, pool) = database("task summary to body completion surface transition").await;
    let short = event(
        "surface-transition",
        Some("short-summary-source"),
        Some("completed"),
        "Agent \"transition worker\" completed",
        "",
    );
    let transport = Transport::default();
    let original = deliver(&pool, &transport, &short).await;
    assert_inline(&transport.latest(), "claude", "✅", "transition worker");
    let complete = event(
        "surface-transition",
        Some("body-completion-source"),
        Some("completed"),
        "Agent \"transition worker\" completed",
        "completion body first\ncompletion body second",
    );
    let completion = deliver(&pool, &transport, &complete).await;
    assert_ne!(completion.message_id, original.message_id);
    assert_eq!(completion.bot_key, "notify");
    assert_eq!(transport.counts(), (2, 0));
    assert_notify_body_card(
        &transport.latest(),
        &["completion body first", "completion body second"],
    );
    let after = snapshot(&pool, &complete).await;
    let short_replay = deliver(&pool, &transport, &short).await;
    assert_eq!(short_replay.message_id, original.message_id);
    assert_eq!(short_replay.bot_key, "provider:claude");
    let completed_replay = deliver(&pool, &transport, &complete).await;
    assert_eq!(completed_replay.message_id, completion.message_id);
    assert_eq!(completed_replay.bot_key, "notify");
    assert_eq!(transport.counts(), (2, 0));
    assert_eq!(snapshot(&pool, &complete).await, after);
    database.drop().await;
}

#[tokio::test]
async fn completion_updates_render_the_count_and_remove_obsolete_parts_pg() {
    let (database, pool) = database("long completion card edits").await;
    let transport = Transport::default();
    let card = |summary: &str| event("long-update", None, Some("completed"), summary, "done");
    let long = card(&"긴".repeat(2200));
    let first = deliver(&pool, &transport, &long).await;
    let posted = transport.posts.lock().unwrap().clone();
    assert!(posted.len() > 1);
    let join = |calls: &[WireCall]| {
        calls
            .iter()
            .map(|call| call.content.as_str())
            .collect::<String>()
    };
    assert_eq!(join(&posted), long.payload.render(1));
    let updated = card(&"새".repeat(2200));
    let edit = deliver(&pool, &transport, &updated).await;
    assert_eq!(edit.message_id, first.message_id);
    let shown = join(&transport.edits.lock().unwrap());
    assert!(shown.contains("갱신 2회"));
    assert_eq!(shown, updated.payload.render(2));
    let short = card("끝");
    assert_eq!(
        deliver(&pool, &transport, &short).await.message_id,
        first.message_id
    );
    assert_eq!(transport.latest().content, short.payload.render(3));
    assert_eq!(
        *transport.deleted.lock().unwrap(),
        posted[1..].iter().map(|p| p.message_id).collect::<Vec<_>>()
    );
    assert_eq!(
        deliver(&pool, &transport, &long).await.message_id,
        first.message_id
    );
    let restored =
        transport.latest().content + &join(&transport.posts.lock().unwrap()[posted.len()..]);
    assert_eq!(restored, long.payload.render(4));
    database.drop().await;
}
