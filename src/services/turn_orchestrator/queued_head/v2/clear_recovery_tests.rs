use super::*;
use adk_test_support::test_support::wait::{WAIT_CAP, join_within};

#[test]
fn routine_deadline_requires_the_local_admission_receipt() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_780);
        let (path, namespace) = actor::v2_queue(&ctx(), channel).unwrap();
        let peer_path = path.with_file_name("7272780-peer.json");
        let local = ChannelMailboxRegistry::default().handle(channel);
        let peer = ChannelMailboxRegistry::default().handle(channel);
        local.v2_adopt(path, namespace.clone()).await.unwrap();
        peer.v2_adopt(peer_path.clone(), namespace.clone())
            .await
            .unwrap();
        let mut original = item(200);
        original.channel_id = Some(channel.get());
        let context = json!({"origin":"routine","run_id":"run","turn_id":"turn"});
        let address = (namespace, String::from("routine-ticket"));
        local
            .v2_admit_ticket_with_context(original.clone(), address.1.clone(), context.clone())
            .await
            .unwrap();
        let before = std::fs::read(&peer_path).unwrap();

        assert!(
            peer.settle_routine_input(address.clone(), original.clone(), context.clone())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(peer_path).unwrap(), before);
        assert_eq!(ids(&v2(&local).await), [200]);
        assert_eq!(
            local.settle_routine_input(address, original, context).await,
            Ok(routine_settlement::Disposition::Withdrawn)
        );
    });
}

pub(super) fn durable_watch(path: &Path, fail: &[Step]) -> Watch {
    Watch::new(
        path,
        Plan {
            fail: fail.to_vec(),
            ..Default::default()
        },
    )
}

pub(super) fn publish_marker(channel: ChannelId, id: u64) {
    let ctx = ctx();
    crate::services::turn_orchestrator::save_channel_pending_dispatch_marker(
        &ctx.provider,
        &ctx.token_hash,
        channel,
        &intervention(id),
        None,
    )
    .unwrap();
}

pub(super) fn failures(watch: &Watch, step: Step) -> usize {
    watch
        .events()
        .iter()
        .filter(|event| event.step == step && !event.ok)
        .count()
}

#[test]
fn clear_recover_committed_candidate_returns_original_discarded_ids() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let registry = ChannelMailboxRegistry::default();
        let (handle, path) = seeded(&registry, 7_272_940, &[200]).await;
        let watch = durable_watch(&path, &[]);
        watch.fail_once(Step::ParentSync);
        let clear = handle.clear(ctx()).await;
        assert_eq!(failures(&watch, Step::ParentSync), 1);
        assert_eq!(watch.count(Step::CreateTemp), 1);
        assert_eq!(clear.persistence.retried, ["queue_publish"]);
        assert!(clear.persistence.failed.is_empty());
        assert_eq!(clear.discarded_message_ids, [100, 200].map(MessageId::new));
        assert_eq!(
            clear
                .removed_inputs
                .iter()
                .map(|item| item.message_id.get())
                .collect::<Vec<_>>(),
            [100, 200]
        );
        assert!(handle.clear(ctx()).await.discarded_message_ids.is_empty());
    });
}

#[test]
fn clear_all_sync_unconfirmed_must_not_readopt_pending_owner() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let (handle, path) = seeded(&ChannelMailboxRegistry::default(), 7_272_941, &[200]).await;
        let watch = durable_watch(&path, &[Step::ParentSync]);
        let cleared = handle.clear(ctx()).await;
        assert_eq!(cleared.persistence.failed, ["queue_publish"]);
        assert!(cleared.persistence.count_unknown);
        assert!(cleared.discarded_message_ids.is_empty());
        assert_eq!(watch.count(Step::CreateTemp), 1);
        assert_eq!(failures(&watch, Step::ParentSync), 2);
        assert!(
            handle
                .v2_read(|owner| {
                    let owner = owner.ok_or("pending owner disappeared")?;
                    Ok(owner.pending.is_some() && owner.snapshot.items.len() == 2)
                })
                .await
                .unwrap()
        );
        drop(watch);
        assert!(handle.clear(ctx()).await.discarded_message_ids.is_empty());
    });
}

#[test]
fn clear_all_old_snapshot_confirmed_retries_without_false_success() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let (handle, path) = seeded(&ChannelMailboxRegistry::default(), 7_272_942, &[200]).await;
        let old = std::fs::read(&path).unwrap();
        let gate = std::sync::Arc::new(Gate::default());
        let watch = Watch::new(
            &path,
            Plan {
                block: Some(gate.clone()),
                ..Default::default()
            },
        );
        watch.fail_once(Step::ParentSync);
        let actor_path = path.clone();
        let swap = std::thread::spawn(move || {
            let entered = gate.wait_entered(std::time::Duration::from_secs(3));
            if entered {
                std::fs::write(&actor_path, old).unwrap();
            }
            gate.release();
            assert!(entered, "clear published the candidate");
        });
        let result = handle.clear(ctx()).await;
        join_within(swap, WAIT_CAP);
        assert_eq!(failures(&watch, Step::ParentSync), 1);
        assert_eq!(result.persistence.retried, ["queue_publish"]);
        assert!(result.persistence.failed.is_empty());
        assert_eq!(result.discarded_message_ids, [100, 200].map(MessageId::new));
        assert!(ids(&v2(&handle).await).is_empty());
    });
}

#[test]
fn clear_sync_unknown_does_not_finalize_remint_or_marker() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_943);
        let registry = ChannelMailboxRegistry::default();
        let (handle, path) = seeded(&registry, channel.get(), &[200]).await;
        publish_marker(channel, 200);
        let marker = path.with_extension("dispatch");
        let before = std::fs::read(&marker).unwrap();
        let fence = registry.fence_cell(channel);
        let namespace = crate::services::turn_orchestrator::remint_fence::namespace(&ctx());
        let fault = durable_watch(&path, &[Step::ParentSync]);
        assert!(handle.clear(ctx()).await.persistence.count_unknown);
        assert_eq!(failures(&fault, Step::ParentSync), 2);
        assert_eq!(std::fs::read(&marker).unwrap(), before);
        assert!(fence.trusts_marker(&namespace));
        assert!(fence.trusts_queue(&namespace));
    });
}

#[test]
fn clear_recovery_does_not_double_count_dispatch_and_queue_ids() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_944);
        let (handle, path) =
            seeded(&ChannelMailboxRegistry::default(), channel.get(), &[200]).await;
        publish_marker(channel, 200);
        let watch = durable_watch(&path, &[]);
        watch.fail_once(Step::ParentSync);
        let result = handle.clear(ctx()).await;
        assert_eq!(failures(&watch, Step::ParentSync), 1);
        assert_eq!(result.discarded_message_ids, [100, 200].map(MessageId::new));
        assert!(!path.with_extension("dispatch").exists());
    });
}

#[test]
fn admit_after_failed_clear_finalizes_original_once_before_mutation() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_945);
        let (handle, path) =
            seeded(&ChannelMailboxRegistry::default(), channel.get(), &[200]).await;
        publish_marker(channel, 200);
        let watch = durable_watch(&path, &[Step::ParentSync]);
        let completed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = completed.clone();
        let response = handle
            .discard_explicitly_or_refused(
                ctx(),
                false,
                std::sync::Arc::new(move |_| {
                    count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }),
            )
            .await
            .unwrap();
        assert!(response.persistence.count_unknown);
        assert!(response.discarded_message_ids.is_empty());
        assert_eq!(failures(&watch, Step::ParentSync), 2);
        drop(watch);
        let marker = path.with_extension("dispatch");
        let replacement = marker.with_extension("old-marker");
        std::fs::rename(&marker, &replacement).unwrap();
        publish_marker(channel, 300);
        assert!(handle.enqueue(intervention(300), ctx()).await.enqueued);
        assert_eq!(ids(&v2(&handle).await), [300]);
        assert_eq!(completed.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(marker.exists(), "new dispatch marker outlives old clear");
        let remaining = handle.clear(ctx()).await;
        assert_eq!(remaining.discarded_message_ids, [MessageId::new(300)]);
        assert_eq!(completed.load(std::sync::atomic::Ordering::Relaxed), 1);
    });
}

#[test]
fn clear_recover_completion_does_not_revoke_new_grant() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let (handle, path) = seeded(&ChannelMailboxRegistry::default(), 7_272_946, &[200]).await;
        let watch = durable_watch(&path, &[Step::ParentSync]);
        assert!(handle.clear(ctx()).await.persistence.count_unknown);
        drop(watch);
        assert!(handle.enqueue(intervention(300), ctx()).await.enqueued);
        let (front, grant) = handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let front = owner.front().ok_or("no waiting front")?;
                assert!(owner.grant_front(&front)?);
                let grant = owner.grant_number_of(&front).ok_or("no grant")?;
                Ok((front, grant))
            })
            .await
            .unwrap();
        assert_eq!(front.1.message_id, 300);
        assert!(handle.enqueue(intervention(400), ctx()).await.enqueued);
        assert_eq!(
            handle
                .v2_read(move |owner| Ok(owner.unwrap().grant_number_of(&front)))
                .await
                .unwrap(),
            Some(grant)
        );
    });
}

#[test]
fn idle_clear_without_spawn_keeps_pending_plan_for_successor() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_947);
        let (path, namespace) = actor::v2_queue(&ctx(), channel).unwrap();
        let mut owner = Owner::adopt(path.clone(), namespace.clone()).unwrap();
        owner.enqueue_fixture(&item(100)).unwrap();
        drop(owner);
        publish_marker(channel, 100);
        let marker = path.with_extension("dispatch");
        let watch = durable_watch(&marker, &[Step::ParentSync]);
        let registry = ChannelMailboxRegistry::default();
        let (clear, handle) = registry.clear_without_spawn(channel, ctx()).await.unwrap();
        assert!(handle.is_none());
        assert!(ChannelMailboxRegistry::global_handle(channel).is_none());
        assert_eq!(clear.persistence.failed, ["marker_unlink"]);
        assert_eq!(clear.discarded_message_ids, [MessageId::new(100)]);
        assert_eq!(failures(&watch, Step::ParentSync), 2);
        drop(watch);
        let successor = registry.handle(channel);
        successor.v2_ensure(path, namespace).await.unwrap();
        assert!(successor.enqueue(intervention(200), ctx()).await.enqueued);
        assert_eq!(ids(&v2(&successor).await), [200]);
        assert!(!marker.exists());
    });
}

#[test]
fn clear_marker_unlink_sync_failure_keeps_marker_untrusted_on_enoent_retry() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_948);
        let registry = ChannelMailboxRegistry::default();
        let (handle, path) = seeded(&registry, channel.get(), &[200]).await;
        publish_marker(channel, 200);
        let marker = path.with_extension("dispatch");
        let watch = durable_watch(&marker, &[Step::ParentSync]);
        let cleared = handle.clear(ctx()).await;
        assert_eq!(cleared.persistence.failed, ["marker_unlink"]);
        assert_eq!(failures(&watch, Step::ParentSync), 2);
        assert!(!marker.exists());
        let fence = registry.fence_cell(channel);
        let namespace = crate::services::turn_orchestrator::remint_fence::namespace(&ctx());
        assert!(!fence.trusts_marker(&namespace));
        assert!(!handle.enqueue(intervention(300), ctx()).await.enqueued);
        assert_eq!(failures(&watch, Step::ParentSync), 3);
        assert!(!fence.trusts_marker(&namespace));
        drop(watch);

        let ack_watch = durable_watch(&path, &[Step::ParentSync]);
        assert!(!handle.enqueue(intervention(300), ctx()).await.enqueued);
        assert_eq!(failures(&ack_watch, Step::ParentSync), 1);
        assert!(fence.trusts_marker(&namespace));
        assert!(!handle.enqueue(intervention(300), ctx()).await.enqueued);
        assert_eq!(failures(&ack_watch, Step::ParentSync), 2);
        assert_eq!(ack_watch.count(Step::CreateTemp), 1);
        drop(ack_watch);

        assert!(handle.enqueue(intervention(300), ctx()).await.enqueued);
        assert!(fence.trusts_marker(&namespace));
    });
}

#[test]
fn clear_plan_fingerprint_matches_normalized_published_bytes_after_recovery() {
    let _root = TestRuntimeRootGuard::new();
    run(async {
        let channel = ChannelId::new(7_272_949);
        let (path, namespace) = actor::v2_queue(&ctx(), channel).unwrap();
        let handle = ChannelMailboxRegistry::default().handle(channel);
        handle.v2_adopt(path.clone(), namespace).await.unwrap();
        handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                owner.enqueue_fixture(&item(100)).map_err(String::from)?;
                let front = owner.front().ok_or("no front")?;
                owner.grant_front(&front)?;
                owner.enter_retry_wait_granted(
                    (&front, owner.grant_number_of(&front).ok_or("no grant")?),
                    crate::services::turn_orchestrator::RetryWaitCause::RootRecoveryHeld,
                    10,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert!(v2(&handle).await["retry"]["wait"].is_object());
        let watch = durable_watch(&path, &[]);
        watch.fail_once(Step::ParentSync);
        let cleared = handle.clear(ctx()).await;
        assert_eq!(failures(&watch, Step::ParentSync), 1);
        assert!(cleared.persistence.failed.is_empty());
        assert_eq!(cleared.discarded_message_ids, [MessageId::new(100)]);
        let normalized = single_writer(&handle, &path, "clear uses normalized bytes").await;
        assert!(!normalized["retry"]["wait"].is_object());
    });
}

const CLEAR_CRASH_STAGE: &str = "ADK_8526_CLEAR_CRASH_STAGE";
const CLEAR_CHECKPOINT: u64 = 1_400_000_000_000_000_876;

fn restart_child(root: &Path, stage: &str, function: &str) {
    let exact = format!("{}::{function}", module_path!().split_once("::").unwrap().1);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &exact, "--nocapture"])
        .env(CLEAR_CRASH_STAGE, stage)
        .env("AGENTDESK_ROOT_DIR", root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success(),
        "{stage}: {stdout}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(
        stdout.contains(if stage == "published" || stage == "renamed" {
            "candidate visible before clear effects"
        } else {
            "1 passed; 0 failed"
        }),
        "{stage}: {stdout}"
    );
}

fn restart_storage(channel: ChannelId) -> (PathBuf, PathBuf, PathBuf) {
    let (queue, _) = actor::v2_queue(&ctx(), channel).unwrap();
    let progress = runtime_store::last_message_root()
        .unwrap()
        .join(ctx().provider.as_str());
    (
        queue,
        progress.join(format!("{channel}.txt")),
        progress.join(format!("{channel}.sweep.json")),
    )
}

async fn clear_process_stage(channel: ChannelId, stage: &str) {
    use crate::services::turn_orchestrator::clear_replay_blocked;

    let (path, checkpoint, scan) = restart_storage(channel);
    let (_, namespace) = actor::v2_queue(&ctx(), channel).unwrap();
    if stage == "recover" {
        assert!(clear_replay_blocked(
            &ctx().provider,
            &ctx().token_hash,
            channel
        ));
        let prior: crate::services::turn_orchestrator::queued_head::v2_types::previous_v2::SnapshotV2 =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).expect("previous V2 reader can inspect");
        assert_eq!(prior.version, 2);
        assert!(prior.items.is_empty());
        assert_ne!(
            prior.namespace.as_deref(),
            Some(namespace.as_str()),
            "previous owner namespace check would refuse"
        );
    }
    let handle = ChannelMailboxRegistry::default().handle(channel);
    handle.v2_ensure(path.clone(), namespace).await.unwrap();
    if stage == "recover" {
        assert!(!clear_replay_blocked(
            &ctx().provider,
            &ctx().token_hash,
            channel
        ));
        assert!(ids(&v2(&handle).await).is_empty());
        assert!(!path.with_extension("dispatch").exists());
        assert_eq!(
            std::fs::read_to_string(checkpoint).unwrap(),
            CLEAR_CHECKPOINT.to_string()
        );
        assert_eq!(
            runtime_store::catch_up_progress::read(&ctx().provider, channel),
            Some(CLEAR_CHECKPOINT)
        );
        assert!(v2(&handle).await["clear_postprocess"].is_null());
        return;
    }
    handle
        .v2_request(|slot| {
            slot.as_mut()
                .ok_or("no owner")?
                .enqueue_fixture(&item(CLEAR_CHECKPOINT))
                .map_err(String::from)?;
            Ok(())
        })
        .await
        .unwrap();
    publish_marker(channel, CLEAR_CHECKPOINT);
    if stage == "seed" {
        return;
    }
    let (watch, _crash) = if stage == "published" || stage == "renamed" {
        let gate = std::sync::Arc::new(Gate::default());
        let watch = Watch::new(
            &path,
            Plan {
                block: (stage == "renamed").then(|| gate.clone()),
                ..Default::default()
            },
        );
        if stage == "published" {
            watch.pause_after_durable_publish(gate.clone());
        }
        let actor_path = path.clone();
        let crash = std::thread::spawn(move || {
            let entered = gate.wait_entered(std::time::Duration::from_secs(3));
            if !entered {
                std::process::exit(5);
            }
            let bytes = std::fs::read(&actor_path).unwrap();
            let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
            if snapshot["clear_postprocess"]["checkpoint"] != CLEAR_CHECKPOINT
                || !actor_path.with_extension("dispatch").exists()
            {
                std::process::exit(6);
            }
            println!("candidate visible before clear effects");
            std::process::exit(0);
        });
        (watch, Some(crash))
    } else {
        (durable_watch(&scan, &[Step::CreateTemp]), None)
    };
    let cleared = handle
        .discard_explicitly_or_refused(ctx(), false, std::sync::Arc::new(|_| {}))
        .await
        .unwrap();
    assert_eq!(stage, "partial");
    assert_eq!(cleared.persistence.failed, ["catch_up_checkpoint"]);
    assert_eq!(failures(&watch, Step::CreateTemp), 2);
    assert_eq!(
        std::fs::read_to_string(checkpoint).unwrap(),
        CLEAR_CHECKPOINT.to_string()
    );
    assert!(!scan.exists());
    assert!(!path.with_extension("dispatch").exists());
}

#[test]
fn restart_finishes_clear_marker_and_explicit_checkpoint_before_replay() {
    const NAME: &str = "restart_finishes_clear_marker_and_explicit_checkpoint_before_replay";
    if let Ok(stage) = std::env::var(CLEAR_CRASH_STAGE) {
        let channel = ChannelId::new(7_272_950);
        return run(clear_process_stage(channel, &stage));
    }
    for stage in ["published", "partial"] {
        let root = tempfile::tempdir().unwrap();
        restart_child(root.path(), stage, NAME);
        restart_child(root.path(), "recover", NAME);
    }
}

#[test]
fn clear_restart_old_snapshot_never_reports_lost_candidate_as_committed() {
    const NAME: &str = "clear_restart_old_snapshot_never_reports_lost_candidate_as_committed";
    let channel = ChannelId::new(7_272_951);
    if let Ok(stage) = std::env::var(CLEAR_CRASH_STAGE) {
        if stage == "recover_old" {
            return run(async {
                let (path, checkpoint, scan) = restart_storage(channel);
                let (_, namespace) = actor::v2_queue(&ctx(), channel).unwrap();
                let handle = ChannelMailboxRegistry::default().handle(channel);
                handle.v2_ensure(path.clone(), namespace).await.unwrap();
                assert_eq!(ids(&v2(&handle).await), [CLEAR_CHECKPOINT]);
                assert!(path.with_extension("dispatch").is_file());
                assert!(!checkpoint.exists());
                assert!(!scan.exists());
            });
        }
        return run(clear_process_stage(channel, &stage));
    }
    let root = tempfile::tempdir().unwrap();
    restart_child(root.path(), "seed", NAME);
    let _runtime = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let (path, _, _) = restart_storage(channel);
    let old = std::fs::read(&path).unwrap();
    restart_child(root.path(), "renamed", NAME);
    std::fs::write(path, old).unwrap();
    restart_child(root.path(), "recover_old", NAME);
}
