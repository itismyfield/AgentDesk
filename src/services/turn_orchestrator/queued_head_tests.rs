use super::root_test_support::{human, hydrate, plant_head, queue, root, run as block_on};
use super::*;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

const TOKEN: &str = "queued-head";

fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN, None)
}

fn queue_path(channel: ChannelId) -> std::path::PathBuf {
    v2_queue(&ctx(), channel).unwrap().0
}

fn disk(channel: ChannelId) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(queue_path(channel)).unwrap()).unwrap()
}

async fn starts(handle: &ChannelMailboxHandle, id: u64, order: TurnAdmissionOrder) -> bool {
    handle
        .try_start_turn_kinded_with_persistence(
            Arc::new(CancelToken::new()),
            UserId::new(9),
            MessageId::new(id),
            ActiveTurnKind::UserOrAgent,
            order,
            ctx(),
        )
        .await
        .started
}

#[test]
fn a_possibly_sent_head_found_by_a_restart_is_unknown_and_never_resubmitted() {
    let _root = root();
    block_on(async {
        for (channel, id, phase) in [
            (6_813_012, 12, HeadPhase::Reserved),
            (6_813_013, 13, HeadPhase::MayHaveSent),
        ] {
            let channel = ChannelId::new(channel);
            let head = human(id, 7, "status?");
            let next = human(14, 8, "next");
            plant_head(&ctx(), channel, &[head, next], phase, &[]);
            let restart = ChannelMailboxRegistry::default().handle(channel);
            hydrate(&restart, ctx(), channel).await;
            assert_eq!(
                queue(&restart).await,
                [(id, "status?".into()), (14, "next".into())]
            );
            if phase == HeadPhase::Reserved {
                assert!(disk(channel)["head_injection"].is_null());
                let taken = restart
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
                    .await
                    .unwrap();
                assert_eq!(taken.map(|(_, item)| item.message_id), Some(id));
            } else {
                assert_eq!(disk(channel)["head_injection"]["phase"], "unknown");
                let blocked = restart
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
                    .await
                    .unwrap();
                assert!(blocked.is_none());
                assert!(!starts(&restart, 15, TurnAdmissionOrder::Immediate).await);
                restart
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().unwrap();
                        let key = owner.active_attempt()?;
                        assert_eq!(key.identity.primary, id);
                        assert!(owner.arm(&key, 0).is_err());
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
        }
    });
}

#[test]
fn a_clear_keeps_an_unknown_head_until_its_write_commits() {
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_995_001);
        let done = human(30, 6, "done");
        let items = [
            human(31, 7, "status?"),
            human(32, 8, "b"),
            human(33, 9, "c"),
        ];
        plant_head(&ctx(), channel, &items, HeadPhase::Unknown, &[done]);
        let restart = ChannelMailboxRegistry::default().handle(channel);
        hydrate(&restart, ctx(), channel).await;
        let before = std::fs::read(queue_path(channel)).unwrap();
        let expected = queue(&restart).await;
        let watch = Watch::new(
            &queue_path(channel),
            Plan {
                fail: vec![Step::CreateTemp],
                ..Default::default()
            },
        );
        let failed = restart.clear(ctx()).await;
        assert_eq!(failed.persistence.failed, ["queue_publish"]);
        assert!(failed.persistence.count_unknown);
        assert!(failed.discarded_message_ids.is_empty());
        assert_eq!(std::fs::read(queue_path(channel)).unwrap(), before);
        assert_eq!(queue(&restart).await, expected);
        assert!(!starts(&restart, 34, TurnAdmissionOrder::Immediate).await);
        assert!(watch.count(Step::CreateTemp) >= 2);
        drop(watch);
        let cleared = restart.clear(ctx()).await;
        assert!(cleared.persistence.failed.is_empty());
        for id in [31, 32, 33] {
            assert!(cleared.discarded_message_ids.contains(&MessageId::new(id)));
        }
        assert!(queue(&restart).await.is_empty());
        let saved = disk(channel);
        assert_eq!(saved["items"], serde_json::json!([]));
        assert!(saved["head_injection"].is_null());
        assert_eq!(saved["terminal_identities"][0]["identity"]["primary"], 30);
    });
}

#[path = "clear_trust_tests.rs"]
mod clear_trust;

#[test]
fn a_namespace_conflict_is_not_a_queue_read_failure() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_709_901);
        let head = human(6_709_911, 7, "head");
        plant_head(&ctx(), channel, &[head], HeadPhase::Unknown, &[]);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        hydrate(&handle, ctx(), channel).await;
        let other = QueuePersistenceContext::new(&ProviderKind::Claude, "other-namespace", None);
        let error = handle.v2_ensure_channel(&other, channel).await.unwrap_err();
        assert!(error.contains("another queue file"), "{error}");
        assert_eq!(queue(&handle).await, [(6_709_911, "head".into())]);
    });
}

#[test]
fn agy_queue_never_confirms_a_memory_only_or_different_persisted_head() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(8_339_305);
        let provider = ProviderKind::Antigravity;
        let context = QueuePersistenceContext::new(&provider, TOKEN, None);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let file = v2_queue(&context, channel).unwrap().0;
        assert!(matches!(
            handle.agy_queue_evidence(context.clone()).await,
            Ok(crate::services::tui_o::store::agy_delivery::QueueEvidence::CheckedEmpty)
        ));
        handle.v2_ensure_channel(&context, channel).await.unwrap();
        let intervention = human(305, 7, "original");
        let item = super::super::pending_queue_persistence::pending_queue_item_from_intervention(
            &intervention,
            channel,
            None,
            std::time::SystemTime::now(),
            intervention.created_at,
        );
        assert_eq!(
            handle
                .v2_admit_ticket(item, "agy-305".into())
                .await
                .unwrap(),
            v2::source_admission::Admitted::Queued
        );
        let before = std::fs::read_to_string(&file).unwrap();
        let original: serde_json::Value = serde_json::from_str(&before).unwrap();
        for altered in [
            serde_json::json!([]),
            serde_json::json!([{"author_id":7,"text":"other","message_id":305}]),
            serde_json::json!([{"author_id":7,"text":"original","message_id":306}]),
        ] {
            let mut disk = original.clone();
            disk["items"] = altered;
            std::fs::write(&file, disk.to_string()).unwrap();
            assert!(handle.agy_queue_evidence(context.clone()).await.is_err());
        }
        let mut disk = original;
        disk["items"][0]["queued_generation"] = serde_json::json!(6);
        std::fs::write(&file, disk.to_string()).unwrap();
        assert!(handle.agy_queue_evidence(context.clone()).await.is_err());
        assert_eq!(queue(&handle).await, [(305, "original".into())]);
        std::fs::write(&file, before).unwrap();
        assert!(matches!(
            handle.agy_queue_evidence(context).await,
            Ok(crate::services::tui_o::store::agy_delivery::QueueEvidence::DurableHandoff)
        ));
    });
}

#[test]
fn an_agy_turn_ends_on_a_queue_nobody_wrote_while_the_next_turn_runs() {
    use crate::services::tui_o::store::agy_delivery::QueueEvidence::CheckedEmpty;
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(8_339_306);
        let context = QueuePersistenceContext::new(&ProviderKind::Antigravity, TOKEN, None);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let next = handle.try_start_turn_kinded_with_persistence(
            Arc::new(CancelToken::new()),
            UserId::new(9),
            MessageId::new(306),
            ActiveTurnKind::UserOrAgent,
            TurnAdmissionOrder::BehindQueue,
            context.clone(),
        );
        assert!(next.await.started);
        let unowned = handle.agy_queue_evidence(context.clone()).await;
        handle.v2_ensure_channel(&context, channel).await.unwrap();
        let unwritten = handle.agy_queue_evidence(context).await;
        let empty = [unowned, unwritten].map(|seen| matches!(seen, Ok(CheckedEmpty)));
        assert_eq!(empty, [true, true]);
    });
}

#[test]
fn explicit_v2_queue_cancel_matches_only_primary_and_keeps_blocked_head_in_order() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(4_797_101);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let (path, namespace) = v2_queue(&ctx(), channel).unwrap();
        handle.v2_adopt(path, namespace).await.unwrap();
        let item = |primary, sources: Vec<u64>| -> PendingQueueItem {
            serde_json::from_value(serde_json::json!({"author_id":7,"message_id":primary,"channel_id":channel.get(),"source_message_ids":sources,"queued_generation":5,"text":format!("input {primary}")})).unwrap()
        };
        for (id, sources) in [(71, vec![71, 72]), (73, vec![73]), (74, vec![74])] {
            assert_eq!(
                handle
                    .v2_admit_ticket(item(id, sources), format!("item-{id}"))
                    .await
                    .unwrap(),
                v2::source_admission::Admitted::Queued
            );
        }
        handle.v2_arm_head_for_tests("blocking-head").await.unwrap();
        let secondary = handle
            .cancel_queued_primary_message(MessageId::new(72), ctx())
            .await;
        assert!(secondary.removed.is_none());
        let attempted = handle
            .cancel_queued_primary_message(MessageId::new(71), ctx())
            .await;
        assert!(attempted.removed.is_none());
        let removed = handle
            .cancel_queued_primary_message(MessageId::new(73), ctx())
            .await;
        assert_eq!(removed.removed.unwrap().message_id.get(), 73);
        assert_eq!(
            queue(&handle)
                .await
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            [71, 74]
        );
        assert_eq!(
            disk(channel)["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["message_id"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [71, 74]
        );
    });
}
