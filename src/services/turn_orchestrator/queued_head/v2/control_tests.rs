// Windows has no directory fsync, so the queued V2 owner these tests adopt refuses every commit.
#![cfg(unix)]

use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::runtime_store::{
    self,
    durable_probe::{Gate, Plan, Step, Watch},
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, QueuePersistenceContext,
};
use serde_json::{Value, json};
use std::path::Path;

fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "v2-control", None)
}

fn item(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":7272,
        "source_message_ids":[id],"queued_generation":5,"text":format!("input {id}")}))
    .unwrap()
}

fn intervention(id: u64) -> Intervention {
    pending_queue_item_to_intervention(item(id), SystemTime::now(), Instant::now())
}

fn attempt(id: u64) -> AttemptIdentity {
    AttemptIdentity {
        nonce: format!("nonce-{id}"),
        provider: "codex".into(),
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

/// An actor holding a V2 owner whose queue is an attempted head 100 and untried `rest`.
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
        .v2_adopt(path.clone(), format!("claude/{}", ctx().token_hash))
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

/// No V1 queue beside the owner, and disk holds exactly what the owner committed.
async fn single_writer(handle: &ChannelMailboxHandle, path: &Path, step: &str) -> Value {
    assert!(
        handle.snapshot().await.intervention_queue.is_empty(),
        "{step}: V1 queue stays empty"
    );
    let owner = v2(handle).await;
    let disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(disk, owner, "{step}: disk is the owner's commit");
    owner
}

#[test]
fn a_full_v2_queue_refuses_enqueue_without_dropping_the_attempted_head() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let rest: Vec<u64> = (201..230).collect();
        let (handle, path) = seeded(&registry, 7_272_402, &rest).await;
        let refused = handle.enqueue(intervention(999), ctx()).await;
        assert!(
            !refused.enqueued,
            "a full queue is never reported as queued"
        );
        assert!(refused.persistence_error.is_some());
        let after = single_writer(&handle, &path, "full").await;
        assert_eq!(ids(&after).len(), 30);
        assert_eq!(ids(&after)[0], 100);
        assert!(!ids(&after).contains(&999));
    });
}

async fn running(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    fault: bool,
) -> (
    ChannelMailboxHandle,
    PathBuf,
    std::sync::Arc<crate::services::turn_orchestrator::TurnFinishedSignal>,
) {
    let token = std::sync::Arc::new(crate::services::provider::CancelToken::new());
    let owner = poise::serenity_prelude::UserId::new(7);
    let idle = registry.handle(ChannelId::new(channel));
    assert!(idle.try_start_turn(token, owner, MessageId::new(900)).await);
    let (handle, path) = seeded(registry, channel, &[200]).await;
    if fault {
        // A directory at the file path makes both the original commit and readoption fail.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
    }
    let signal = crate::services::turn_orchestrator::turn_finished_signal(ChannelId::new(channel));
    (handle, path, signal)
}

async fn finished(signal: &crate::services::turn_orchestrator::TurnFinishedSignal) -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(1), signal.wait())
        .await
        .is_ok()
}

#[test]
fn a_v2_clear_still_releases_the_running_turn_when_asked() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let (handle, path, signal) = running(&registry, 7_272_404, false).await;
        let cleared = handle.clear(ctx()).await;
        assert!(
            cleared.removed_token.is_some(),
            "the running turn is released"
        );
        assert!(handle.snapshot().await.cancel_token.is_none());
        assert!(ids(&single_writer(&handle, &path, "clear").await).is_empty());
        assert!(
            finished(&signal).await,
            "a waiter that subscribes after the clear still wakes"
        );

        let (kept, _, signal) = running(&registry, 7_272_405, false).await;
        let waiting = kept.discard_waiting_or_refused(ctx()).await.unwrap();
        assert!(waiting.removed_token.is_none());
        assert!(kept.snapshot().await.cancel_token.is_some());
        let emptied = v2(&kept).await;
        assert!(ids(&emptied).is_empty());
        assert!(emptied["head_injection"].is_null());
        assert!(
            !finished(&signal).await,
            "a clear that keeps the turn signals nothing"
        );

        let (failing, _, signal) = running(&registry, 7_272_406, true).await;
        let cleared = failing.clear(ctx()).await;
        assert!(cleared.persistence.failed.contains(&"queue_publish"));
        assert!(cleared.removed_token.is_some());
        assert!(
            finished(&signal).await,
            "a released turn signals even when the queue did not publish"
        );
    });
}

/// A V1 enqueue that saw Pending is acknowledged on its retry; a fresh custody per retry would
/// call the recovered input refused or a duplicate.
#[test]
fn enqueue_keeps_one_custody_across_pending_retries() {
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    let _root = TestRuntimeRootGuard::new();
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
            .v2_adopt(path.clone(), format!("claude/{}", ctx().token_hash))
            .await
            .unwrap();
        let watch = Watch::new(
            &path,
            Plan {
                fail: vec![Step::ParentSync],
                ..Default::default()
            },
        );
        let first = handle.enqueue(intervention(500), ctx()).await;
        assert!(!first.enqueued && first.persistence_error.is_some());
        drop(watch);
        let retry = handle.enqueue(intervention(500), ctx()).await;
        assert!(
            retry.enqueued && retry.persistence_error.is_none(),
            "{:?} {:?}",
            retry.refusal_reason,
            retry.persistence_error
        );
        let again = handle.enqueue(intervention(500), ctx()).await;
        assert!(!again.enqueued && again.refusal_reason.is_some());
        let snapshot = v2(&handle).await;
        assert_eq!(ids(&snapshot), [500]);
        assert_eq!(
            snapshot["admission_receipts"].as_array().map(Vec::len),
            Some(1)
        );
    });
}

#[test]
fn clear_all_stale_owner_without_pending_keeps_existing_readopt() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let (handle, path) = seeded(&registry, 7_272_408, &[200]).await;
        let mut external = v2(&handle).await;
        external["admission_sequence"] = json!(77);
        external["admission_receipts"] = json!(["outside-receipt"]);
        external["items"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(item(300)).unwrap());
        std::fs::write(&path, serde_json::to_vec_pretty(&external).unwrap()).unwrap();
        let cleared = handle.clear(ctx()).await;
        assert!(cleared.persistence.failed.is_empty());
        assert!(!cleared.persistence.count_unknown);
        assert_eq!(cleared.persistence.retried, ["queue_publish"]);
        assert_eq!(
            cleared.discarded_message_ids,
            [100, 200, 300].map(MessageId::new)
        );
        let after = single_writer(&handle, &path, "readopt and clear").await;
        assert!(ids(&after).is_empty());
        assert!(after["head_injection"].is_null());
        for field in [
            "admission_sequence",
            "admission_receipts",
            "terminal_identities",
        ] {
            assert_eq!(after[field], external[field]);
        }
        assert!(handle.enqueue(intervention(400), ctx()).await.enqueued);
        assert_eq!(
            ids(&single_writer(&handle, &path, "next admission").await),
            [400]
        );

        let replacement = serde_json::to_vec(&[item(500)]).unwrap();
        std::fs::write(&path, &replacement).unwrap();
        let watch = durable_watch(&path, &[]);
        let refused = handle.clear(ctx()).await;
        assert_eq!(refused.persistence.failed, ["queue_publish"]);
        assert!(refused.persistence.count_unknown);
        assert!(refused.discarded_message_ids.is_empty());
        assert_eq!(watch.count(Step::CreateTemp), 0);
        assert_eq!(std::fs::read(path).unwrap(), replacement);
    });
}

#[test]
fn clear_recover_preserves_original_ids_with_protected_head() {
    let _root = TestRuntimeRootGuard::new();
    let channel = ChannelId::new(7_272_409);
    let (path, namespace) = actor::v2_queue(&ctx(), channel).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut owner = Owner::adopt(path, namespace).unwrap();
    for id in [100, 200, 300] {
        Custody::with_ticket(&item(id), Ticket::new(&format!("group-{id}")).unwrap())
            .advance(&mut owner)
            .unwrap();
    }
    let key = owner
        .reserve(
            attempt(100),
            PreparedPayload {
                frame: "group".into(),
                digest: "digest".into(),
                attribution: json!({}),
                followers: vec![item(200)],
            },
        )
        .unwrap();
    drop(owner.arm(&key, 0).unwrap());
    let mut state = ChannelMailboxState::default();
    state.active_user_message_id = Some(MessageId::new(100));
    state.active_absorbed_source_ids = vec![MessageId::new(200)];
    clear_recovery_tests::publish_marker(channel, 100);
    let marker = owner.path.with_extension("dispatch");
    let original_marker = std::fs::read(&marker).unwrap();
    let watch = durable_watch(&owner.path, &[]);
    watch.fail_once(Step::ParentSync);
    state.queued_head.v2 = Some(owner);
    let cleared = crate::services::turn_orchestrator::clear_channel::clear_channel_state(
        &mut state,
        channel,
        ctx(),
        crate::services::turn_orchestrator::clear_channel::ActivePolicy::Preserve,
        Default::default(),
    );
    assert!(cleared.persistence.failed.is_empty());
    assert_eq!(cleared.discarded_message_ids, [MessageId::new(300)]);
    assert_eq!(cleared.persistence.retried, ["queue_publish"]);
    assert_eq!(failures(&watch, Step::ParentSync), 1);
    assert_eq!(std::fs::read(marker).unwrap(), original_marker);
    let owner = state.queued_head.v2.as_mut().unwrap();
    assert_eq!(
        owner
            .snapshot
            .items
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        [100, 200]
    );
    assert_eq!(owner.snapshot.admission_binds.len(), 2);
    owner.settle(&key, true, 1).unwrap();
    assert_eq!(
        owner
            .snapshot
            .terminal_identities
            .iter()
            .map(|t| t.identity.primary)
            .collect::<Vec<_>>(),
        [100, 200]
    );
    assert!(
        owner
            .snapshot
            .admission_binds
            .iter()
            .all(|bind| matches!(bind.at, BindAt::Settled { .. }))
    );
}

#[path = "clear_recovery_tests.rs"]
mod clear_recovery_tests;

use clear_recovery_tests::{durable_watch, failures};
