use super::*;

#[tokio::test]
async fn public_missing_monitor_rebinds_persistent_receipt_pg() {
    let (database, mut pool) = database("public missing Monitor durable receipt replacement").await;
    for (task, source) in [
        ("public-receipt-sourced", Some("public-receipt-source")),
        ("public-receipt-unsourced", None),
    ] {
        let event = event(
            task,
            source,
            None,
            "Monitor event: \"coord events\"",
            "current event\nsecond line",
        );
        let transport = Transport::default();
        let original = deliver(&pool, &transport, &event).await;
        let before = snapshot(&pool, &event).await;
        let replacement = replace_confirmed_missing_card(
            Some(&pool),
            &clients("claude"),
            &transport,
            &event,
            original.message_id,
        )
        .await
        .expect("a confirmed missing Monitor card must receive one canonical replacement");
        assert_ne!(replacement.message_id, original.message_id);
        assert_eq!(replacement.bot_key, "provider:claude");
        assert_eq!(transport.counts(), (2, 0));
        assert_inline(&transport.latest(), "claude", "📡", "current event");
        let after = snapshot(&pool, &event).await;
        assert_eq!(after.count, before.count);
        assert_eq!(after.revision, before.revision + 1);
        assert_eq!(after.message, Some(replacement.message_id as i64));

        pool.close().await;
        pool = database.connect_and_migrate().await;
        let replay_transport = Transport::default();
        let replay = deliver(&pool, &replay_transport, &event).await;
        assert_eq!(
            replay.message_id, replacement.message_id,
            "the permanent Monitor receipt must never return the confirmed missing old card"
        );
        assert_eq!(replay.bot_key, "provider:claude");
        assert_eq!(replay_transport.counts(), (0, 0));
        assert_eq!(snapshot(&pool, &event).await, after);
    }
    database.drop().await;
}
