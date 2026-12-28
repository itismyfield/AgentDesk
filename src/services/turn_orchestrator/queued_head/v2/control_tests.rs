#![cfg(unix)]

use super::source_admission::{AdmitError, Admitted};
use super::*;
use crate::domain::ids::{ChannelId, UserId};
use crate::services::provider::CancelToken;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    ActiveTurnKind, ChannelMailboxHandle, ChannelMailboxRegistry, QueuePersistenceContext,
    TurnAdmissionOrder,
};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "v2-control", None)
}

fn item(id: u64) -> PendingQueueItem {
    use crate::services::turn_orchestrator::test_support::queue_item;
    queue_item(7272, id, 7, 5, format!("input {id}"))
}

fn attempt(id: u64) -> AttemptIdentity {
    AttemptIdentity {
        nonce: format!("nonce-{id}"),
        provider: "claude".into(),
        target: TargetIdentity {
            host: "tmux".into(),
            owner: "control-pane".into(),
            root: "/test".into(),
            execution_nonce: "execution".into(),
        },
        source: AttemptSource::Existing {
            session_id: "native".into(),
            transcript: "/test/rollout".into(),
            file: [1, 2],
            offset: 0,
        },
    }
}

fn run(work: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work);
}

async fn seeded(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    rest: &[u64],
) -> (ChannelMailboxHandle, PathBuf) {
    let channel = ChannelId::new(channel);
    let path =
        super::super::super::pending_queue_file_path(&ctx().provider, &ctx().token_hash, channel)
            .unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let handle = registry.handle(channel);
    handle
        .v2_adopt(path.clone(), "claude/v2-control".into())
        .await
        .unwrap();
    let rest = rest.to_vec();
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.enqueue_fixture(&item(100)).map_err(String::from)?;
            let payload = PreparedPayload {
                frame: "frame".into(),
                digest: "digest".into(),
                attribution: json!({}),
                followers: Vec::new(),
            };
            let key = owner.reserve(attempt(100), payload)?;
            drop(owner.arm(&key, 0)?);
            for id in rest {
                owner.enqueue_fixture(&item(id)).map_err(String::from)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    (handle, path)
}

async fn v2(handle: &ChannelMailboxHandle) -> Value {
    handle
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap()
}

fn ids(snapshot: &Value) -> Vec<u64> {
    snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["message_id"].as_u64().unwrap())
        .collect()
}

async fn single_writer(handle: &ChannelMailboxHandle, path: &Path, step: &str) -> Value {
    let owner = v2(handle).await;
    let disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(disk, owner, "{step}: disk is the owner's commit");
    owner
}

#[test]
fn a_full_v2_queue_refuses_enqueue_without_dropping_the_attempted_head() {
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let rest: Vec<u64> = (201..230).collect();
        let (handle, path) = seeded(&registry, 7_272_402, &rest).await;
        let refused = handle.v2_admit_ticket(item(999), "full-input".into()).await;
        assert_eq!(refused, Err(AdmitError::Full));
        let after = single_writer(&handle, &path, "full").await;
        assert_eq!(ids(&after).len(), 30);
        assert_eq!(ids(&after)[0], 100);
        assert!(!ids(&after).contains(&999));
    });
}

#[test]
fn enqueue_keeps_one_custody_across_pending_retries() {
    use crate::services::runtime_store::durable_probe::{Plan, Step, Watch};
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(7_272_691);
        let path = super::super::super::pending_queue_file_path(
            &ctx().provider,
            &ctx().token_hash,
            channel,
        )
        .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let handle = registry.handle(channel);
        handle
            .v2_adopt(path.clone(), "claude/v2-control".into())
            .await
            .unwrap();
        let watch = Watch::new(
            &path,
            Plan {
                fail: vec![Step::ParentSync],
                ..Default::default()
            },
        );
        let first = handle
            .v2_admit_ticket(item(500), "pending-input".into())
            .await;
        assert_eq!(first, Err(AdmitError::Pending));
        drop(watch);
        let retry = handle
            .v2_admit_ticket(item(500), "pending-input".into())
            .await;
        assert_eq!(retry, Ok(Admitted::Queued));
        let again = handle
            .v2_admit_ticket(item(500), "pending-input".into())
            .await;
        assert_eq!(again, Ok(Admitted::Duplicate));
        let snapshot = v2(&handle).await;
        assert_eq!(ids(&snapshot), [500]);
        assert_eq!(
            snapshot["admission_receipts"].as_array().map(Vec::len),
            Some(1)
        );
    });
}

#[test]
fn idle_cleanup_excludes_only_the_terminating_native_group() {
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let (handle, _) = seeded(&registry, 10_184_004, &[]).await;
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let head = owner.snapshot.head_injection.as_ref().unwrap();
                let mut group = (
                    AttemptRef {
                        identity: head.identity.clone(),
                        attempt: head.attempt.clone().unwrap(),
                    },
                    head.members().map(sources::identity).collect::<Vec<_>>(),
                );
                owner.retain_native_custody(&group.0, &group.1, false)?;
                assert!(owner.holds_only_native_group(&group));
                assert!(owner.snapshot.holds_input());
                let original = group.0.attempt.clone();
                group.0.attempt = attempt(200);
                assert!(!owner.holds_only_native_group(&group));
                group.0.attempt = original;
                owner.enqueue_fixture(&item(200)).map_err(String::from)?;
                assert!(!owner.holds_only_native_group(&group));
                Ok(())
            })
            .await
            .unwrap();
    });
}

#[test]
fn native_clear_removes_only_the_fenced_archived_cohort() {
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(7_272_486);
        let (handle, path) = seeded(&registry, channel.get(), &[200]).await;
        let persistence = ctx();
        handle
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let head = owner.snapshot.head_injection.as_ref().unwrap();
                let archived = (
                    AttemptRef {
                        identity: head.identity.clone(),
                        attempt: head.attempt.clone().unwrap(),
                    },
                    head.members().map(sources::identity).collect::<Vec<_>>(),
                );
                owner.retain_native_custody(&archived.0, &archived.1, false)?;
                let live = owner.reserve(
                    attempt(200),
                    PreparedPayload {
                        frame: "live".into(),
                        digest: "live".into(),
                        attribution: json!({}),
                        followers: Vec::new(),
                    },
                )?;
                drop(owner.arm(&live, 0)?);
                owner.retain_native_custody(&live, std::slice::from_ref(&live.identity), false)?;
                let (fence, settled) =
                    owner
                        .capture_native_clear(&persistence, channel, |group| group == &archived)?;
                let request = uuid::Uuid::new_v4();
                {
                    use crate::services::turn_orchestrator::native_settlement as native;
                    let mut unproven =
                        native::ChannelSettlement::new(channel.get(), 1, native::Budget::default());
                    let evidence = native::ClearFence {
                        request,
                        epoch: unproven.epoch(),
                        revision: unproven.revision(),
                        episode: None,
                        targets: native::ClearTargets {
                            originals: fence.originals(),
                            settled: settled.clone(),
                            ..Default::default()
                        },
                        selector: native::SelectorExpectation::VerifiedAbsent,
                        queue: Some(fence.clone()),
                        host: None,
                    };
                    assert_eq!(
                        unproven.apply(
                            1,
                            native::SettlementEvent::Clear(native::ClearEvent::Fence(Box::new(
                                evidence
                            )))
                        ),
                        Err(native::Refusal::ControlMismatch)
                    );
                    assert!(unproven.clear_fence().is_none());
                }
                let original = owner.snapshot.clone();
                for changed_attempt in [true, false] {
                    let mut changed = original.clone();
                    let input = &mut changed.retained_inputs[0].input;
                    if changed_attempt {
                        input.attempt.as_mut().unwrap().nonce.push_str("-successor");
                    } else {
                        input.payload.as_mut().unwrap().followers.push(item(300));
                    }
                    owner.commit(changed)?;
                    let before = owner.json()?;
                    assert!(
                        owner
                            .remove_native_clear(&persistence, channel, request, &fence, &settled)
                            .is_err()
                    );
                    assert_eq!(owner.json()?, before);
                }
                owner.commit(original)?;
                owner.remove_native_clear(&persistence, channel, request, &fence, &settled)?;
                owner.remove_native_clear(&persistence, channel, request, &fence, &settled)?;
                assert!(!owner.snapshot.holds_source(100));
                assert!(owner.snapshot.holds_source(200));
                Ok(())
            })
            .await
            .unwrap();
        let after = single_writer(&handle, &path, "fenced clear").await;
        assert_eq!(after["retained_inputs"].as_array().unwrap().len(), 1);
        assert_eq!(
            after["retained_inputs"][0]["input"]["identity"]["primary"],
            200
        );
        assert_eq!(after["retained_inputs"][0]["disposition"], "native_held");
    });
}

fn unit() -> PreparedPayload {
    PreparedPayload {
        frame: "frame".into(),
        digest: "digest".into(),
        attribution: json!({}),
        followers: Vec::new(),
    }
}

async fn queued(channel: ChannelId, items: Vec<PendingQueueItem>) -> ChannelMailboxHandle {
    let path =
        super::super::super::pending_queue_file_path(&ctx().provider, &ctx().token_hash, channel)
            .unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let handle = ChannelMailboxRegistry::default().handle(channel);
    handle
        .v2_adopt(path, "claude/v2-control".into())
        .await
        .unwrap();
    let enqueue = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        for item in &items {
            assert!(owner.enqueue_fixture(item).map_err(String::from)?);
        }
        Ok(())
    });
    enqueue.await.unwrap();
    handle
}

#[test]
fn a_clear_removes_the_reservation_it_captured_or_met_and_refuses_its_replay_for_a_day() {
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
    let automatic = SYNTHETIC_KEY_BASE + 9_054;
    run(async {
        for (n, case) in ["captured", "released", "late", "restarted"]
            .into_iter()
            .enumerate()
        {
            let channel = ChannelId::new(7_272_810 + n as u64);
            let handle = queued(channel, vec![item(automatic)]).await;
            let cleared = handle.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let reserved = match case {
                    "late" => None,
                    _ => Some(owner.reserve(attempt(300), unit())?),
                };
                let (fence, settled) = owner.capture_native_clear(&ctx(), channel, |_| false)?;
                match (case, reserved) {
                    ("released", Some(key)) => assert!(owner.release_reserved(&key)?),
                    ("late", _) => drop(owner.reserve(attempt(300), unit())?),
                    ("restarted", _) => {
                        *owner = Owner::adopt(owner.path.clone(), "claude/v2-control".into())?
                    }
                    _ => {}
                }
                let request = uuid::Uuid::new_v4();
                owner.remove_native_clear(&ctx(), channel, request, &fence, &settled)?;
                assert!(owner.snapshot.head_injection.is_none(), "{case}");
                assert!(owner.snapshot.items.is_empty(), "{case}");
                let now = chrono::Utc::now().timestamp_millis() as u64;
                let refused = |owner: &mut Owner, at| {
                    Ok::<_, String>(owner.replay_evidence(at)?.held.contains(&automatic))
                };
                assert!(refused(owner, now)?, "{case}");
                assert!(!refused(owner, now + 86_460_000)?, "{case}");
                Ok(())
            });
            cleared
                .await
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        }
    });
}

#[test]
fn a_front_reserved_but_never_sent_waits_and_is_cancelled_alone() {
    run(async {
        let handle = queued(ChannelId::new(7_272_820), vec![item(300), item(301)]).await;
        let released = handle.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.reserve(attempt(300), unit())?;
            assert_eq!((owner.waiting(), owner.cancelable().len()), (2, 2));
            owner.release_cancelled(Some(300))
        });
        released.await.unwrap();
        let cancelled = handle.cancel_queued_primary_message(MessageId::new(300), ctx());
        assert_eq!(cancelled.await.removed.unwrap().message_id.get(), 300);
        assert_eq!(ids(&v2(&handle).await), [301]);
    });
}

#[test]
fn a_reservation_whose_save_was_unconfirmed_returns_to_the_queue() {
    run(async {
        let handle = queued(ChannelId::new(7_272_821), vec![item(300)]).await;
        let released = handle.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            owner.fault = Fault::Sync;
            assert!(owner.reserve(attempt(300), unit()).is_err());
            owner.fault = Fault::None;
            owner.release_unconfirmed("nonce-other")?;
            assert!(owner.pending.is_some());
            owner.release_unconfirmed("nonce-300")?;
            let disk = std::fs::read_to_string(&owner.path).map_err(|e| e.to_string())?;
            assert!(!disk.contains("nonce-300"), "{disk}");
            assert!(owner.front().is_some());
            Ok(())
        });
        released.await.unwrap();
    });
}

#[test]
fn a_cleared_input_owes_nothing_and_frees_its_number_a_day_later() {
    use crate::services::claude_tui::owner_input::{capture_scope, vetoed};
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
    use crate::services::turn_orchestrator::{Waiting, waiting_origin};
    use std::sync::Arc;
    let automatic = SYNTHETIC_KEY_BASE + 9_055;
    let cases = ["answered", "opaque", "unsent"];
    run(async {
        let mut left = Vec::new();
        for (n, case) in cases.into_iter().enumerate() {
            let channel = ChannelId::new(7_272_830 + n as u64);
            let first = if case == "opaque" { 300 } else { automatic };
            let handle = queued(channel, vec![item(first)]).await;
            if case == "opaque" {
                let mut bundle = item(automatic);
                bundle.source_message_ids.push(300);
                bundle.pending_uploads.push("upload".into());
                let context = json!({"origin":"headless",
                    "metadata":{"human_input":{"origin_id":"o-cleared"}}});
                let admitted =
                    handle.v2_admit_ticket_with_context(bundle, "opaque".into(), context);
                admitted.await.unwrap();
            }
            let cleared = handle.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let now = super::super::origin::now_ms();
                if case == "unsent" {
                    let key = owner.reserve(attempt(300), unit())?;
                    drop(owner.arm(&key, 0)?);
                    let (_, proof) = capture_scope(
                        "claude".into(),
                        json!({"host":"none","_attempt":key}),
                        channel.get(),
                        Arc::new(|_| Ok(())),
                        Arc::new(|_, _| Ok(())),
                        Arc::new(|_| Ok(())),
                        || vetoed("pane_busy"),
                    );
                    owner.retain_not_sent(&key, proof.ok_or("no proof")?)?;
                    let (fence, settled) =
                        owner.capture_native_clear(&ctx(), channel, |_| false)?;
                    let request = uuid::Uuid::new_v4();
                    owner.remove_native_clear(&ctx(), channel, request, &fence, &settled)?;
                } else {
                    if case == "answered" {
                        let key = owner.reserve(attempt(300), unit())?;
                        owner.retain_settled(&key, &[(automatic, "BelowFloor".into())], now)?;
                    }
                    let told = owner.snapshot.retained_inputs[0].input.identity.clone();
                    owner.attemptless_notice_enqueued(told)?;
                    owner.clear_waiting()?;
                }
                let kept = owner.replay_evidence(now + 86_460_000)?.held;
                Ok((owner.snapshot.holds_input(), kept.contains(&automatic)))
            });
            let (input, number) = cleared.await.unwrap();
            let origin = waiting_origin("claude", channel.get(), "o-cleared").unwrap();
            left.push((case, input, number, origin == Some(Waiting::Accepted)));
        }
        assert_eq!(left, cases.map(|case| (case, false, false, false)));
    });
}

#[test]
fn idle_clear_accepts_terminal_receipts_but_refuses_retained_retry_originals() {
    use crate::services::claude_tui::owner_input::{capture_scope, vetoed};
    use crate::services::turn_orchestrator::native_settlement::{AttemptId, ClearTargets};
    for (index, reason) in ["cancel_token", "v2_queue", "episode", "originals", "markers", "reservations"].into_iter().enumerate() {
        let mut targets = ClearTargets::default();
        if index == 3 { targets.originals.insert(301); }
        if index == 4 { targets.markers.insert(301); }
        if index == 5 { targets.reservations.insert(AttemptId { namespace: "fixture".into(), key: "reservation".into() }); }
        let queue = (index != 1).then_some((0, false));
        assert_eq!(targets.idle_block(queue, index == 0, index == 2), Some(reason));
    }
    run(async {
        let channel = ChannelId::new(7_272_839);
        let handle = queued(channel, vec![item(300)]).await;
        handle.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let key = owner.reserve(attempt(300), unit())?;
            drop(owner.arm(&key, 0)?);
            owner.settle_native(&key, std::slice::from_ref(&key.identity), 1)?;
            owner.ack_native_terminal(&key, std::slice::from_ref(&key.identity))?;
            let check = |owner: &Owner| {
                let current = Some((owner.waiting(), owner.snapshot.holds_input()));
                let before = owner.json()?;
                let (queue, settled) = owner.inspect_native_clear(&ctx(), channel, |_| true)
                    .map_err(|(_, error)| error)?;
                let targets = ClearTargets { originals: queue.originals(), markers: queue.markers(), settled, ..Default::default() };
                assert_eq!(owner.json()?, before);
                Ok::<_, String>((current, targets.idle_block(current, false, false)))
            };
            assert_eq!(check(owner)?, (Some((0, false)), None));
            owner.enqueue_fixture(&item(301)).map_err(String::from)?;
            let key = owner.reserve(attempt(301), unit())?;
            drop(owner.arm(&key, 0)?);
            let (_, proof) = capture_scope(
                "claude".into(), json!({"host":"none","_attempt":key}), channel.get(),
                Arc::new(|_| Ok(())), Arc::new(|_, _| Ok(())), Arc::new(|_| Ok(())),
                || vetoed("pane_busy"),
            );
            owner.retain_not_sent(&key, proof.ok_or("no proof")?)?;
            owner.notice_enqueued(&key)?;
            owner.ack_owed_drops(&owner.owed_drops())?;
            assert_eq!(check(owner)?, (Some((0, false)), Some("originals")));
            Ok(())
        }).await.unwrap();
    });
}

#[test]
fn a_clear_refuses_the_replay_of_a_number_its_dispatch_marker_held() {
    run(async {
        let channel = ChannelId::new(7_272_840);
        let handle = queued(channel, vec![item(9_056)]).await;
        let (path, _) = super::super::super::v2_queue(&ctx(), channel).unwrap();
        let marker = path.with_extension("dispatch");
        let raw = br#"{"legacy_marker":"unconfirmed"}"#;
        std::fs::write(&marker, raw).unwrap();
        let before = std::fs::read(&path).unwrap();
        let result = handle.clear(ctx()).await;
        assert!(result.persistence.count_unknown || !result.persistence.failed.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read(&marker).unwrap(), raw);
        assert_eq!(ids(&v2(&handle).await), [9_056]);
    });
}

#[test]
fn a_reserved_source_cannot_be_admitted_twice_across_end_and_cancel() {
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(7_272_841);
        let handle = registry.handle(channel);
        let token = Arc::new(CancelToken::new());
        assert!(
            handle
                .try_start_turn(token.clone(), UserId::new(7), MessageId::new(99))
                .await
        );
        handle.v2_ensure_channel(&ctx(), channel).await.unwrap();
        let first = item(100);
        assert_eq!(
            handle.v2_admit_ticket(first.clone(), "first".into()).await,
            Ok(Admitted::Queued)
        );
        let key = handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let key = owner.reserve(attempt(100), unit())?;
                drop(owner.arm(&key, 1)?);
                Ok(key)
            })
            .await
            .unwrap();
        assert_eq!(
            handle.v2_admit_ticket(first.clone(), "first".into()).await,
            Ok(Admitted::Duplicate)
        );
        assert_eq!(
            handle.v2_admit_ticket(item(101), "next".into()).await,
            Ok(Admitted::Queued)
        );
        let (finished, cancelled) = tokio::join!(
            handle.finish_turn(ctx()),
            handle.cancel_queued_primary_message(MessageId::new(100), ctx()),
        );
        assert!(
            finished
                .removed_token
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &token))
        );
        assert!(cancelled.removed.is_none());
        assert_eq!(ids(&v2(&handle).await), [100, 101]);
        handle
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                assert!(owner.front().is_none());
                owner.settle(&key, true, 2)?;
                assert_eq!(owner.front().unwrap().1.message_id, 101);
                Ok(())
            })
            .await
            .unwrap();
        let again = handle.v2_admit_ticket(first, "first".into()).await;
        assert_eq!(again, Ok(Admitted::Duplicate));
        assert_eq!(ids(&v2(&handle).await), [101]);
        assert!(
            !handle
                .try_start_turn_kinded_with_persistence(
                    Arc::new(CancelToken::new()),
                    UserId::new(7),
                    MessageId::new(102),
                    ActiveTurnKind::Background,
                    TurnAdmissionOrder::Immediate,
                    ctx()
                )
                .await
                .started
        );
        let (path, _) = super::super::super::v2_queue(&ctx(), channel).unwrap();
        single_writer(&handle, &path, "end/cancel").await;
    });
}

#[test]
fn restart_drain_all_leaves_unowned_v2_items_uncounted_and_unchanged() {
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(7_884_002);
        let (path, namespace) = super::super::super::v2_queue(&ctx(), channel).unwrap();
        let mut owner = Owner::adopt(path.clone(), namespace).unwrap();
        assert!(owner.enqueue_fixture(&item(78_842)).unwrap());
        let before = std::fs::read(&path).unwrap();
        drop(owner);
        let handle = registry.handle(channel);
        let drain = registry
            .restart_drain_all(&ctx().provider, &ctx().token_hash)
            .await;
        assert_eq!(drain.queued_count, 0);
        assert!(drain.persistence_errors.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(handle.snapshot().await.v2_queue.is_none());
        handle.v2_ensure_channel(&ctx(), channel).await.unwrap();
        let drain = registry
            .restart_drain_all(&ctx().provider, &ctx().token_hash)
            .await;
        assert_eq!(drain.queued_count, 1);
        assert!(drain.persistence_errors.is_empty());
        assert_eq!(ids(&v2(&handle).await), [78_842]);
    });
}

#[test]
fn a_hydrate_over_a_torn_queue_file_keeps_the_file_and_its_dispatch_marker() {
    run(async {
        let channel = ChannelId::new(62_590_100);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let (path, _) = super::super::super::v2_queue(&ctx(), channel).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let marker = path.with_extension("dispatch");
        let before = br#"{"version":2,"items":["#;
        let marker_before = br#"{"head":"retired_marker"}"#;
        std::fs::write(&path, before).unwrap();
        std::fs::write(&marker, marker_before).unwrap();
        assert!(handle.v2_ensure_channel(&ctx(), channel).await.is_err());
        assert!(
            handle
                .restart_drain(ctx())
                .await
                .persistence_error
                .is_some()
        );
        assert!(handle.clear(ctx()).await.persistence.count_unknown);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read(&marker).unwrap(), marker_before);
        assert!(handle.snapshot().await.v2_queue.is_none());
    });
}

#[test]
fn a_boot_item_cleared_before_the_merge_stays_cleared() {
    run(async {
        let channel = ChannelId::new(6_258_001);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        handle.v2_ensure_channel(&ctx(), channel).await.unwrap();
        let first = item(6_258_011);
        assert_eq!(
            handle
                .v2_admit_ticket(first.clone(), "boot-original".into())
                .await,
            Ok(Admitted::Queued)
        );
        let cleared = handle.clear(ctx()).await;
        assert_eq!(cleared.removed_inputs.len(), 1);
        let retry = handle.v2_admit_ticket(first, "boot-original".into()).await;
        assert!(matches!(
            retry,
            Ok(Admitted::Duplicate) | Err(AdmitError::SourceAlreadyKnown)
        ));
        assert!(ids(&v2(&handle).await).is_empty());
    });
}
