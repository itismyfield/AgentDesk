use super::root_test_support::{bytes, ctx, human, hydrate, path, plant_head, queue, root, run};
use super::*;

#[test]
fn s2a_purge_refuses_an_unresolved_head_and_a_clear_discards_it() {
    let _root = root();
    run(async {
        for (index, phase) in [HeadPhase::MayHaveSent, HeadPhase::Unknown]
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
            let behind = human(230 + index as u64, 8, "B");
            plant_head(&ctx(), channel, &[head.clone(), behind.clone()], phase, &[]);
            hydrate(&handle, ctx(), channel).await;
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
            let marker = path(channel).with_extension("dispatch");
            std::fs::write(&marker, b"prior marker").unwrap();
            let purged = handle.purge_queue(ctx(), true).await;
            assert!(purged.queued_head_refused, "{phase:?}");
            assert_eq!((purged.drained, purged.disk_files_removed), (0, 0));
            assert!(!purged.cleared_active_anchor);
            assert_eq!(queue(&handle).await, before_queue);
            assert_eq!(bytes(channel), before);
            let refused = handle.clear(ctx()).await;
            assert!(refused.persistence.count_unknown);
            assert!(refused.discarded_message_ids.is_empty());
            assert_eq!(bytes(channel), before);
            assert_eq!(std::fs::read(&marker).unwrap(), b"prior marker");
            let after = handle.snapshot().await;
            assert!(Arc::ptr_eq(after.cancel_token.as_ref().unwrap(), &token));
            assert_eq!(after.active_user_message_id, Some(MessageId::new(901)));
            assert_eq!(after.active_request_owner, Some(UserId::new(9)));
            std::fs::remove_file(&marker).unwrap();

            let cleared = handle.clear(ctx()).await;
            assert!(cleared.persistence.failed.is_empty(), "{phase:?}");
            assert!(cleared.removed_token.is_some());
            for id in [head.message_id, behind.message_id] {
                assert!(
                    cleared.discarded_message_ids.contains(&id),
                    "{phase:?}: {id}"
                );
            }
            assert_eq!(std::fs::read(&other).unwrap(), b"[]");
            tokio::time::timeout(Duration::from_millis(25), signal.wait())
                .await
                .expect("a clear signals the released holder finished");
            assert!(queue(&handle).await.is_empty());
            let saved: serde_json::Value = serde_json::from_slice(&bytes(channel)).unwrap();
            assert!(saved["items"].as_array().unwrap().is_empty());
            let next = human(240 + index as u64, 8, "next");
            let id = next.message_id.get();
            let original =
                super::super::pending_queue_persistence::pending_queue_item_from_intervention(
                    &next,
                    channel,
                    None,
                    std::time::SystemTime::now(),
                    next.created_at,
                );
            handle
                .v2_admit_ticket(original, format!("next-{id}"))
                .await
                .unwrap();
            let first = handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
                .await
                .unwrap();
            assert_eq!(first.map(|(_, item)| item.message_id), Some(id));
        }
    });
}

#[test]
fn s2a_unknown_head_cannot_be_skipped_to_dispatch_its_tail() {
    let _root = root();
    run(async {
        let channel = ChannelId::new(6_813_361);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let items = [human(361, 7, "UNKNOWN H"), human(362, 8, "B")];
        plant_head(&ctx(), channel, &items, HeadPhase::Unknown, &[]);
        hydrate(&handle, ctx(), channel).await;
        let before = bytes(channel);
        let taken = handle
            .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
            .await
            .unwrap();
        assert!(taken.is_none());
        assert!(!path(channel).with_extension("dispatch").exists());
        let result = handle
            .try_start_turn_kinded_with_persistence(
                Arc::new(CancelToken::new()),
                UserId::new(8),
                MessageId::new(362),
                ActiveTurnKind::UserOrAgent,
                TurnAdmissionOrder::BehindQueue,
                ctx(),
            )
            .await;
        assert!(!result.started);
        assert_eq!(bytes(channel), before);
        assert_eq!(
            queue(&handle).await,
            [(361, "UNKNOWN H".into()), (362, "B".into())]
        );
    });
}
