use super::root_test_support::{TOKEN, bytes, ctx, human, path, queue, reserve, root, run};
use super::*;

fn disk(channel: ChannelId) -> serde_json::Value {
    serde_json::from_slice(&bytes(channel)).unwrap()
}

fn payloads(mut items: serde_json::Value) -> serde_json::Value {
    for item in items.as_array_mut().unwrap() {
        item.as_object_mut()
            .unwrap()
            .remove("created_at_wall_time_ms");
    }
    items
}

async fn may_have_sent(handle: &ChannelMailboxHandle, ticket: HeadTicket) -> HeadTicket {
    match handle
        .settle_queued_head(ticket, HeadOutcome::MayHaveSent, ctx())
        .await
    {
        HeadSettle::Committed(Some(ticket)) => ticket,
        _ => panic!("expected durable MayHaveSent"),
    }
}

/// Purge refuses an unresolved head before any mutation; an explicit clear discards it with the
/// queue and the active turn, and the held ticket's later settle revives neither.
#[test]
fn s2a_purge_refuses_an_unresolved_head_and_a_clear_discards_it() {
    let _root = root();
    run(async {
        for (index, phase) in ["reserved", "may_have_sent", "unknown"]
            .into_iter()
            .enumerate()
        {
            let channel = ChannelId::new(6_813_220 + index as u64);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel);
            let token = Arc::new(CancelToken::new());
            handle
                .restore_active_turn(token.clone(), UserId::new(9), MessageId::new(901))
                .await;
            let signal = registry.turn_finished(channel);
            let head = human(220 + index as u64, 7, "H");
            assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
            let ticket = reserve(&handle, &head).await;
            let held = match phase {
                "reserved" => Some(ticket),
                "may_have_sent" => Some(may_have_sent(&handle, ticket).await),
                _ => {
                    assert!(matches!(
                        handle
                            .settle_queued_head(ticket, HeadOutcome::Unconfirmed, ctx())
                            .await,
                        HeadSettle::Unknown
                    ));
                    None
                }
            };
            assert!(
                handle
                    .enqueue(human(230 + index as u64, 8, "B"), ctx())
                    .await
                    .enqueued
            );
            let before_queue = queue(&handle).await;
            let before = bytes(channel);
            let other = path(channel)
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("other-token")
                .join(format!("{}.json", channel.get()));
            std::fs::create_dir_all(other.parent().unwrap()).unwrap();
            std::fs::write(&other, "[]").unwrap();
            super::super::save_channel_pending_dispatch_marker(
                &ProviderKind::Claude,
                TOKEN,
                channel,
                &human(999, 10, "marker"),
                None,
            )
            .unwrap();
            let marker = path(channel).with_extension("dispatch");
            let marker_before = std::fs::read(&marker).unwrap();
            let purged = handle.purge_queue(ctx(), true).await;
            assert!(purged.queued_head_refused, "{phase}");
            assert_eq!((purged.drained, purged.disk_files_removed), (0, 0));
            assert!(!purged.cleared_active_anchor);
            assert_eq!(queue(&handle).await, before_queue, "{phase}");
            assert_eq!(bytes(channel), before, "{phase}");
            assert_eq!(std::fs::read(&marker).unwrap(), marker_before);
            let after = handle.snapshot().await;
            assert!(Arc::ptr_eq(after.cancel_token.as_ref().unwrap(), &token));
            assert_eq!(after.active_user_message_id, Some(MessageId::new(901)));
            assert_eq!(after.active_request_owner, Some(UserId::new(9)));

            let cleared = handle.clear(ctx()).await;
            assert_eq!(
                (cleared.persistence.retried, cleared.persistence.failed),
                Default::default(),
                "{phase}"
            );
            assert!(cleared.removed_token.is_some());
            let (head_id, behind) = (head.message_id, MessageId::new(230 + index as u64));
            let reclaimed = MessageId::new(999);
            for id in [head_id, behind, MessageId::new(901), reclaimed] {
                assert!(cleared.discarded_message_ids.contains(&id), "{phase}: {id}");
            }
            let kinds: Vec<_> = cleared.queue_exit_events.iter().map(|e| e.kind).collect();
            assert_eq!(kinds, [QueueExitKind::Superseded; 3], "{phase}");
            assert!(
                !marker.exists(),
                "{phase}: the marker's input left with the queue"
            );
            assert_eq!(
                bytes(channel),
                b"[]",
                "{phase}: the cleared snapshot is empty"
            );
            assert_eq!(std::fs::read(&other).unwrap(), b"[]");
            tokio::time::timeout(Duration::from_millis(25), signal.wait())
                .await
                .expect("a clear signals the released holder finished");
            if let Some(ticket) = held {
                let outcome = match phase {
                    "reserved" => HeadOutcome::MayHaveSent,
                    _ => HeadOutcome::Injected,
                };
                let settled = handle.settle_queued_head(ticket, outcome, ctx()).await;
                assert!(matches!(settled, HeadSettle::Stale), "{phase}");
            }
            assert!(queue(&handle).await.is_empty(), "{phase}");
            assert_eq!(bytes(channel), b"[]", "{phase}");
            let next = human(240 + index as u64, 8, "next");
            assert!(handle.enqueue(next.clone(), ctx()).await.enqueued);
            let taken = handle.take_next_soft(ctx()).await.intervention;
            assert_eq!(taken.map(|item| item.message_id), Some(next.message_id));
        }
    });
}

#[test]
fn s2a_not_sent_releases_only_the_reservation_and_never_requeues() {
    let _root = root();
    run(async {
        let channel = ChannelId::new(6_813_231);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let head = human(231, 7, "exact H body");
        assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
        let ticket = reserve(&handle, &head).await;
        assert!(
            handle
                .enqueue(human(232, 8, "different B body"), ctx())
                .await
                .enqueued
        );
        let before = payloads(disk(channel)["items"].clone());
        assert!(matches!(
            handle
                .settle_queued_head(ticket, HeadOutcome::NotSent, ctx())
                .await,
            HeadSettle::Committed(None)
        ));
        assert_eq!(
            queue(&handle).await,
            [
                (231, "exact H body".into()),
                (232, "different B body".into())
            ]
        );
        let after = disk(channel);
        let items = if after.is_array() {
            &after
        } else {
            &after["items"]
        };
        assert_eq!(payloads(items.clone()), before);
        assert!(
            after
                .get("head_injection")
                .is_none_or(serde_json::Value::is_null)
        );
        let _second = reserve(&handle, &head).await;
        assert_eq!(queue(&handle).await.len(), 2);
    });
}

#[test]
fn s2a_unknown_head_cannot_be_skipped_to_dispatch_its_tail() {
    let _root = root();
    run(async {
        let channel = ChannelId::new(6_813_361);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let head = human(361, 7, "UNKNOWN H");
        assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
        assert!(handle.enqueue(human(362, 8, "B"), ctx()).await.enqueued);
        let ticket = reserve(&handle, &head).await;
        assert!(matches!(
            handle
                .settle_queued_head(ticket, HeadOutcome::Unconfirmed, ctx())
                .await,
            HeadSettle::Unknown
        ));
        let before = bytes(channel);
        let taken = handle
            .take_soft_matching(ctx(), Some(MessageId::new(362)))
            .await;
        assert!(taken.intervention.is_none());
        assert!(taken.dispatch_lease.is_none());
        assert!(taken.persistence_error.is_none());
        assert!(!path(channel).with_extension("dispatch").exists());
        assert_eq!(bytes(channel), before);
        assert_eq!(
            queue(&handle).await,
            [(361, "UNKNOWN H".into()), (362, "B".into())]
        );
    });
}
