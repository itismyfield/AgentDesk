use crate::services::cluster::attachment_transfer::uploads::Upload;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem, QueuePersistenceContext,
    read_channel_queue, v2_queue,
};

use super::super::Node;
use super::*;

const OTHER_TOKEN: &str = "other-registry";

const LATE: [&str; 5] = ["new-item", "merged", "upload", "generation", "reservation"];

const RECEIPT: [&str; 4] = ["plain", "other-token", "re-inflow", "published-error"];

type Item = (u64, String, Vec<u64>, usize, u64);

fn view(items: &[PendingQueueItem]) -> Vec<Item> {
    items
        .iter()
        .map(|i| {
            (
                i.message_id,
                i.text.clone(),
                i.source_message_ids.clone(),
                i.pending_uploads.len(),
                i.queued_generation,
            )
        })
        .collect()
}

async fn actor(handle: &ChannelMailboxHandle) -> (Vec<Item>, Option<u64>) {
    handle
        .v2_request(|slot| {
            Ok(slot.as_ref().map_or((vec![], None), |owner| {
                (
                    view(&owner.snapshot.items),
                    owner
                        .snapshot
                        .head_injection
                        .as_ref()
                        .map(|head| head.original.message_id),
                )
            }))
        })
        .await
        .unwrap()
}

fn on_disk(token: &str) -> (Vec<Item>, Option<u64>) {
    read_channel_queue(&ProviderKind::Claude, token, channel())
        .unwrap()
        .map_or((vec![], None), |snapshot| {
            (
                view(&snapshot.items),
                snapshot
                    .head_injection
                    .as_ref()
                    .map(|head| head.original.message_id),
            )
        })
}

async fn restarted(token: &str) -> Vec<Item> {
    let handle = ChannelMailboxRegistry::default().handle(channel());
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
    let (path, namespace) = v2_queue(&persistence, channel()).unwrap();
    handle.v2_adopt(path, namespace).await.unwrap();
    actor(&handle).await.0
}

fn pending(id: u64, text: &str) -> PendingQueueItem {
    serde_json::from_value(json!({
        "author_id":7,"message_id":id,"source_message_ids":[id],"channel_id":CHANNEL,
        "queued_generation":5,"text":text
    }))
    .unwrap()
}

fn assert_purged(reply: &Value, ids: &[u64], row: &str) {
    assert_eq!(reply["queue_purged"], json!(ids.len()), "{row}: {reply}");
    assert_eq!(
        reply["queue_dead_lettered_message_ids"],
        json!(ids),
        "{row}: {reply}"
    );
}

async fn running(rig: &hosted::P11TerminationRig, _metadata: bool) -> Node {
    let node = Node::bind(rig, hosted::HostedState::Bound, None).await;
    node.start(51, "turn-a").await;
    test_queue::queue_original(&node.shared, channel()).await;
    node
}

async fn arrive(shared: &Arc<SharedData>, row: &str) {
    let mailbox = shared.mailbox(channel());
    if row == "reservation" {
        mailbox
            .v2_reserve_head_for_tests("new-reservation", false)
            .await
            .unwrap();
        return;
    }
    let mut item = pending(62, "late input");
    match row {
        "new-item" => {}
        "merged" => item.merge_consecutive = true,
        "upload" => item.pending_uploads = vec![Upload::Local("late".into())],
        "generation" => item.queued_generation += 1,
        _ => unreachable!(),
    }
    mailbox
        .v2_admit_ticket(item, format!("late-{row}"))
        .await
        .unwrap();
}

#[test]
fn e07_snapshot_purge_refuses_late_durable_input_pg() {
    let name = "e07_snapshot_purge_refuses_late_durable_input_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let mut rows = 0;
        for row in LATE {
            let node = running(&rig, false).await;
            let token = node.shared.token_hash.clone();
            let (flag, seen) = (ran(), Arc::new(Mutex::new(None)));
            let (shared, probe_flag, probe_seen) =
                (node.shared.clone(), flag.clone(), seen.clone());
            crate::services::queue::set_pre_purge_probe_for_test(
                channel(),
                Box::new(move || {
                    async move {
                        arrive(&shared, row).await;
                        let late = actor(&shared.mailbox(channel())).await;
                        *probe_seen.lock().unwrap() = Some(late);
                        probe_flag.store(true, Ordering::SeqCst);
                    }
                    .boxed()
                }),
            );
            let (status, reply) = node.cancel().await;
            assert!(
                flag.load(Ordering::SeqCst),
                "{row}: input arrived after the capture"
            );
            let late = seen.lock().unwrap().take().unwrap();
            let kept = actor(&node.shared.mailbox(channel())).await;
            assert_eq!(kept, late, "{row}: the actor keeps the late queue: {reply}");
            assert_eq!(on_disk(&token), late, "{row}: so does its own file");
            let recorded = node.effects(&rig).await.dead_lettered;
            assert!(
                recorded.is_empty(),
                "{row}: nothing recorded as removed: {recorded:?}"
            );
            assert_eq!(
                termination(status, &reply),
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    result("retired", "retired")
                ),
                "{row}: {reply}"
            );
            let restored: Vec<u64> = restarted(&token).await.iter().map(|item| item.0).collect();
            let live: Vec<u64> = late.0.iter().map(|item| item.0).collect();
            assert_eq!(
                restored, live,
                "{row}: a restart restores the queue and any reservation"
            );
            node.finish().await;
            rows += 1;
        }
        assert_eq!(rows, LATE.len());
    });
}

#[test]
fn e07_snapshot_purge_records_exact_receipt_pg() {
    let name = "e07_snapshot_purge_records_exact_receipt_pg";
    let Some((rig, runtime)) = test_rig(module_path!(), CHANNEL, name, false) else {
        return;
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    runtime.block_on(async {
        let mut rows = 0;
        for row in RECEIPT {
            let node = running(&rig, row == "published-error").await;
            let token = node.shared.token_hash.clone();
            let (flag, other) = (ran(), Arc::new(Mutex::new(None)));
            let (shared, probe_flag, probe_other) =
                (node.shared.clone(), flag.clone(), other.clone());
            match row {
                "plain" => flag.store(true, Ordering::SeqCst),
                "other-token" => crate::services::queue::set_pre_purge_probe_for_test(
                    channel(),
                    Box::new(move || {
                        async move {
                            let registry = ChannelMailboxRegistry::default();
                            let handle = registry.handle(channel());
                            let theirs = QueuePersistenceContext::new(
                                &ProviderKind::Claude,
                                OTHER_TOKEN,
                                None,
                            );
                            let (path, namespace) = v2_queue(&theirs, channel()).unwrap();
                            handle.v2_adopt(path, namespace).await.unwrap();
                            handle.v2_admit_ticket(pending(99,"the other actor's input"), "other".into()).await.unwrap();
                            *probe_other.lock().unwrap() = Some((registry, handle));
                            probe_flag.store(true, Ordering::SeqCst);
                        }
                        .boxed()
                    }),
                ),
                "re-inflow" => {
                    let original = shared.mailbox(channel()).v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].clone())).await.unwrap();
                    crate::services::turn_cancel_queue_guard::set_pre_record_probe_for_test(
                        channel(),
                        Box::new(move || {
                            async move {
                                let handle = shared.mailbox(channel());
                                let _ = handle.v2_admit_ticket(original, "test-original".into()).await;
                                Node::enqueue(&shared, 63, "input after the purge").await;
                                probe_flag.store(true, Ordering::SeqCst);
                            }
                            .boxed()
                        }),
                    )
                }
                "published-error" => crate::services::queue::set_pre_purge_probe_for_test(
                    channel(),
                    Box::new(move || {
                        async move {
                            let handle = shared.mailbox(channel());
                            handle.v2_request(|slot| { slot.as_mut().unwrap().fault = crate::services::turn_orchestrator::queued_head::v2::Fault::AfterRename; Ok(()) }).await.unwrap();
                            probe_flag.store(true, Ordering::SeqCst);
                        }
                        .boxed()
                    }),
                ),
                _ => unreachable!("unknown row {row}"),
            }
            let (status, reply) = node.cancel().await;
            assert!(flag.load(Ordering::SeqCst), "{row}: the probe ran");
            let mailbox = node.shared.mailbox(channel());
            let recorded = node.effects(&rig).await.dead_lettered;
            assert_eq!(
                recorded,
                dead(&[61]),
                "{row}: the removed item is recorded: {reply}"
            );
            match row {
                "plain" | "other-token" => {
                    assert_eq!(status, StatusCode::OK, "{row}: {reply}");
                    assert_purged(&reply, &[61], row);
                    assert_eq!(reply["queue_loss_recorded"], Value::Null, "{row}");
                    assert_eq!(actor(&mailbox).await, (vec![], None), "{row}");
                    assert_eq!(on_disk(&token), (vec![], None), "{row}");
                }
                "re-inflow" => {
                    assert_eq!(status, StatusCode::OK, "{row}: {reply}");
                    let (queue, _) = actor(&mailbox).await;
                    let ids: Vec<u64> = queue.iter().map(|item| item.0).collect();
                    assert_eq!(ids, [63], "{row}: input after the purge stays");
                    assert_eq!(on_disk(&token).0, queue, "{row}");
                    assert_eq!(
                        reply["queue_dead_lettered_message_ids"],
                        json!([61]),
                        "{row}"
                    );
                }
                _ => {
                    assert_eq!(status, StatusCode::OK, "{row}: {reply}");
                    assert_purged(&reply, &[61], row);
                    assert_eq!(actor(&mailbox).await, (vec![], None), "{row}");
                    assert_eq!(on_disk(&token), (vec![], None), "{row}");
                }
            }
            if row != "re-inflow" {
                assert_eq!(
                    restarted(&token).await,
                    [],
                    "{row}: a restart restores nothing removed"
                );
            }
            if row == "other-token" {
                let (_registry, handle) = other.lock().unwrap().take().unwrap();
                let theirs = vec![(99, "the other actor's input".to_string(), vec![99], 0, 0)];
                let generation = |queue: Vec<Item>| -> Vec<Item> {
                    queue
                        .into_iter()
                        .map(|(id, text, sources, uploads, _)| (id, text, sources, uploads, 0))
                        .collect()
                };
                assert_eq!(
                    generation(actor(&handle).await.0),
                    theirs,
                    "the other actor keeps its queue"
                );
                assert_eq!(generation(on_disk(OTHER_TOKEN).0), theirs, "and its file");
                assert_eq!(
                    generation(restarted(OTHER_TOKEN).await),
                    theirs,
                    "which a restart restores"
                );
            }
            node.finish().await;
            rows += 1;
        }
        assert_eq!(rows, RECEIPT.len());
    });
}

#[path = "http_force_hydrate_tests.rs"]
mod hydrate;
