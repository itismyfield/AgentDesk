use super::*;
use crate::services::discord::queue_io::cancel_backstop_test_support::KickoffCompletion;
use crate::services::discord::{mailbox_snapshot, queue_io};
use crate::services::turn_orchestrator::{
    Intervention, PendingQueueItem, pending_queue_item_to_intervention,
};
use crate::test_support::wait::poll_within;

const CAP: Duration = Duration::from_secs(5);
fn channel(f: &Fixture) -> serenity::ChannelId {
    serenity::ChannelId::new(f.channel)
}

fn one_original(f: &Fixture) -> Intervention {
    let disk = f.disk();
    assert_eq!(disk.len(), 1);
    assert_eq!(disk[0].message_id, f.message);
    assert_eq!(disk[0].text, "one boot original");
    assert_eq!(disk[0].source_message_ids, [f.message]);
    intervention(disk.into_iter().next().unwrap())
}

fn intervention(item: PendingQueueItem) -> Intervention {
    pending_queue_item_to_intervention(
        item,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    )
}

fn source_generations(item: &Intervention) -> Vec<serde_json::Value> {
    item.source_message_queued_generations.iter().map(|source| serde_json::json!({
        "message_id": source.message_id.get(), "queued_generation": source.queued_generation,
        "enqueued_at_epoch_us": source.enqueued_at_epoch_us, "preserve_on_cancel": source.preserve_on_cancel,
        "route": source.route, "origin": source.origin, "origin_id": source.origin_id,
    })).collect()
}

async fn one_effect(f: &Fixture) {
    poll_within(
        async || {
            let mailbox = mailbox_snapshot(&f.shared, channel(f)).await;
            (f.effects.load(Ordering::SeqCst) > 0 && !mailbox.holds_input())
                .then_some(())
                .ok_or_else(|| "the original has not run".into())
        },
        CAP,
        "run the original once the writer is ready",
    )
    .await
    .unwrap();
    assert_eq!(
        f.effects.load(Ordering::SeqCst),
        1,
        "one provider-boundary call, rather than physical native key evidence"
    );
    assert!(
        f.disk().is_empty(),
        "the actual queue drain took the one original"
    );
}

struct ReleaseOnDrop(Arc<tokio::sync::Semaphore>);
impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.add_permits(1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_commit_after_ready_callback_rechecks_current_level_pg() {
    scenario("race_tests::writer_boot_commit_after_ready_callback_rechecks_current_level_pg",
        73_369_531, "mac-a", |f| Box::pin(async move {
            let done = KickoffCompletion::install(channel(f));
            let entered = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Semaphore::new(0));
            let release_guard = ReleaseOnDrop(release.clone());
            let preflight_guard = boot_probe::pause_boot_preflight_for_tests(entered.clone(), release.clone());
            let live = f.live(ProviderKind::Claude);
            tokio::pin!(live);
            tokio::select! {
                result = &mut live => panic!("actual live admission must pause before custody: {result:?}"),
                () = entered.notified() => {}
            }
            assert!(f.disk().is_empty());
            f.release.add_permits(1);
            done.requests_processed(1, CAP).await;
            assert!(host::process_readiness().accepts(f.channel));
            assert_eq!(f.effects.load(Ordering::SeqCst), 0);
            release.add_permits(1);
            live.await.unwrap();
            drop((preflight_guard, release_guard));
            one_effect(f).await;
            assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
        })).await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_same_canonical_live_redelivery_keeps_one_original_pg() {
    scenario(
        "race_tests::writer_boot_same_canonical_live_redelivery_keeps_one_original_pg",
        73_369_532,
        "mac-a",
        |f| {
            Box::pin(async move {
                f.live(ProviderKind::Claude).await.unwrap();
                let first = one_original(f);
                f.live(ProviderKind::Claude).await.unwrap();
                let second = one_original(f);
                assert_eq!(source_generations(&first), source_generations(&second));
                assert_eq!(first.pending_uploads, second.pending_uploads);
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                assert_eq!(
                    f.checkpoints.load(Ordering::SeqCst),
                    2,
                    "the same live source receives the existing durable duplicate outcome twice"
                );
                f.release.add_permits(1);
                one_effect(f).await;
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_original_survives_new_runtime_queue_restore_pg() {
    scenario_with(
        "race_tests::writer_boot_original_survives_new_runtime_queue_restore_pg",
        73_369_534,
        "mac-a",
        None,
        false,
        |f| {
            Box::pin(async move {
                f.live(ProviderKind::Claude).await.unwrap();
                let original = one_original(f);
                for handle in f.handles.drain(..) {
                    handle.stop_and_join().await.unwrap();
                }
                assert!(!host::process_readiness().is_hosted(f.channel));
                let old = f.shared.clone();
                old.mailboxes.remove_fixture_for_test(channel(f));
                let pool = old.pg_pool.as_ref().unwrap().clone();
                let (restored_registry, restored) =
                    runtime(&pool, ProviderKind::Claude, f.channel, "gateway").await;
                #[cfg(unix)]
                native_boot(&restored);
                assert_eq!(old.token_hash, restored.token_hash);
                assert!(
                    restored
                        .http
                        .cached_serenity_ctx
                        .set(old.http.cached_serenity_ctx.get().unwrap().clone())
                        .is_ok()
                );
                let permit = execution::read(&pool, "claude", f.channel, "mac-a", || Ok(false))
                    .await
                    .unwrap()
                    .unwrap();
                let local = permit.gate();
                assert!(!Arc::ptr_eq(&local, &f.global));
                cutover::boot_snapshot()
                    .unwrap()
                    .install_execution(f.channel, Some(Ok(permit)));
                let entered = Arc::new(tokio::sync::Notify::new());
                let release = Arc::new(tokio::sync::Semaphore::new(0));
                let release_guard = ReleaseOnDrop(release.clone());
                let parts = parts_with_rest(
                    &restored,
                    &ProviderKind::Claude,
                    None,
                    Some(f.discord.http.clone()),
                );
                f.handles = host::start_managed(
                    ShadowProvider::Claude,
                    true,
                    cutover::boot_ownership(),
                    || host::HostParts {
                        io: Arc::new(Paused {
                            io: parts.io,
                            entered: entered.clone(),
                            release: release.clone(),
                            once: AtomicBool::new(false),
                        }),
                        runtime_root: parts.runtime_root,
                        gate: parts.gate,
                        readiness: host::process_readiness(),
                    },
                );
                assert_eq!(f.handles.len(), 1);
                tokio::time::timeout(CAP, entered.notified()).await.unwrap();
                assert!(!host::process_readiness().accepts(f.channel));
                let http = restored
                    .http
                    .cached_serenity_ctx
                    .get()
                    .unwrap()
                    .http
                    .clone();
                crate::services::discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
                    &http,
                    &restored,
                    &ProviderKind::Claude,
                )
                .await;
                assert!(!restored.channel_restart_recovery_pending(channel(f)));
                let actual = restored
                    .mailbox(channel(f))
                    .v2_request(|slot| {
                        let items = &slot.as_ref().ok_or("owner absent")?.snapshot.items;
                        assert_eq!(items.len(), 1);
                        Ok(items[0].clone())
                    })
                    .await
                    .unwrap();
                let actual = intervention(actual);
                assert_eq!(actual.message_id, original.message_id);
                assert_eq!(actual.text, original.text);
                assert_eq!(actual.source_message_ids, original.source_message_ids);
                assert_eq!(source_generations(&actual), source_generations(&original));
                assert_eq!(actual.pending_uploads, original.pending_uploads);
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                f.shared = restored;
                f.local = Some(local);
                f.release = release;
                f.release.add_permits(1);
                one_effect(f).await;
                assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
                drop((release_guard, restored_registry));
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_ready_before_last_recovery_part_releases_original_pg() {
    use crate::services::discord::shared_state::RestartWork;

    scenario(
        "race_tests::writer_boot_ready_before_last_recovery_part_releases_original_pg",
        73_369_538,
        "mac-a",
        |f| {
            Box::pin(async move {
                let id = channel(f);
                f.live(ProviderKind::Claude).await.unwrap();
                one_original(f);
                f.shared.register_restart_recovery([
                    (id, RestartWork::Owner),
                    (id, RestartWork::History),
                ]);
                let http = f
                    .shared
                    .http
                    .cached_serenity_ctx
                    .get()
                    .unwrap()
                    .http
                    .clone();
                crate::services::discord::runtime_bootstrap::restore_queued_and_inflight_for_tests(
                    &http,
                    &f.shared,
                    &ProviderKind::Claude,
                )
                .await;
                assert!(!f.shared.restart_work_in_scope(id, RestartWork::Owner));
                assert!(f.shared.channel_restart_recovery_pending(id));

                f.release.add_permits(1);
                poll_within(
                    async || {
                        host::process_readiness()
                            .accepts(f.channel)
                            .then_some(())
                            .ok_or_else(|| "writer starting".into())
                    },
                    CAP,
                    "ready writer before the last recovery part",
                )
                .await
                .unwrap();
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                one_original(f);

                f.shared.finish_restart_work(id, RestartWork::History);
                assert!(!f.shared.channel_restart_recovery_pending(id));
                one_effect(f).await;
                assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_ready_normal_local_admits_once_before_effect_pg() {
    scenario(
        "race_tests::writer_boot_ready_normal_local_admits_once_before_effect_pg",
        73_369_535, "mac-a", |f| {
            Box::pin(async move {
                let done = KickoffCompletion::install(channel(f));
                f.release.add_permits(1);
                done.requests_processed(1, CAP).await;
                assert_eq!(for_input_placement("claude", f.channel).await, IntakeRoute::Gateway);
                let _generation = crate::services::discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
                f.live(ProviderKind::Claude).await.unwrap();
                one_effect(f).await;
                let path = crate::services::discord::input_queue_path_for_test(&f.shared, f.channel);
                let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert_eq!(saved["version"], 2);
                assert!(saved["items"].as_array().unwrap().is_empty());
                assert_eq!(saved["admission_receipts"].as_array().unwrap().len(), 1);
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
                assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
            })
        },
    ).await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_v2_active_front_is_held_before_busy_branch_and_resumes_once_pg() {
    scenario(
        "race_tests::writer_boot_v2_active_front_is_held_before_busy_branch_and_resumes_once_pg",
        73_369_536,
        "mac-a",
        |f| {
            Box::pin(async move {
                let done = KickoffCompletion::install(channel(f));
                let generation =
                    crate::services::discord::runtime_store::generation_path().unwrap();
                std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
                std::fs::write(generation, "7").unwrap();
                f.shared
                    .restart
                    .reconcile_done
                    .store(true, Ordering::SeqCst);
                let old_message = serenity::MessageId::new(f.message - 1);
                let mailbox = f.shared.mailbox(channel(f));
                mailbox
                    .restore_active_turn(
                        Arc::new(crate::services::provider::CancelToken::new()),
                        serenity::UserId::new(7),
                        old_message,
                    )
                    .await;
                f.live(ProviderKind::Claude).await.unwrap();
                assert_eq!(
                    queue_io::input_owner::ingress::installed(&mailbox).await,
                    Ok(true)
                );
                done.owner_boot_holds(f.message, 1, CAP).await;
                f.live(ProviderKind::Claude).await.unwrap();
                done.owner_boot_holds(f.message, 2, CAP).await;
                let (snapshot, outstanding) = mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_ref().ok_or("V2 missing")?;
                        Ok((owner.json()?, owner.front_outstanding()))
                    })
                    .await
                    .unwrap();
                assert!(
                    !outstanding,
                    "boot hold revoked the unattempted front's grant"
                );
                assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
                assert_eq!(snapshot["items"][0]["message_id"], f.message);
                assert_eq!(
                    snapshot["items"][0]["source_message_ids"],
                    serde_json::json!([f.message])
                );
                assert!(
                    snapshot["head_injection"].is_null(),
                    "no attempted input while host boots"
                );
                let path =
                    crate::services::discord::input_queue_path_for_test(&f.shared, f.channel);
                let disk: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
                assert_eq!(disk["version"], 2);
                assert_eq!(disk["items"][0]["message_id"], f.message);
                assert_eq!(
                    mailbox_snapshot(&f.shared, channel(f))
                        .await
                        .active_user_message_id,
                    Some(old_message)
                );
                assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                assert_eq!(f.checkpoints.load(Ordering::SeqCst), 2);
                mailbox
                    .finish_turn(
                        crate::services::turn_orchestrator::QueuePersistenceContext::new(
                            &ProviderKind::Claude,
                            &f.shared.token_hash,
                            None,
                        ),
                    )
                    .await;
                f.release.add_permits(1);
                tokio::time::timeout(CAP, async {
                    loop {
                        let snapshot = mailbox
                            .v2_request(|slot| {
                                slot.as_ref()
                                    .ok_or_else(|| "V2 missing".to_string())?
                                    .json()
                            })
                            .await
                            .unwrap();
                        if snapshot["items"].as_array().unwrap().is_empty()
                            && snapshot["head_injection"].is_null()
                            && f.effects.load(Ordering::SeqCst) == 1
                        {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("ready wakes the same accepted owner original once");
                assert_eq!(f.effects.load(Ordering::SeqCst), 1);
            })
        },
    )
    .await;
}

#[path = "boot_input_payload_tests.rs"]
mod payload_tests;
