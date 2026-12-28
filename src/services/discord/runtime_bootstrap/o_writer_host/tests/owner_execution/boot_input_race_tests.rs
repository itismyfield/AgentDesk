use super::*;
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::discord::queue_io::cancel_backstop_test_support::KickoffCompletion;
use crate::services::discord::{mailbox_snapshot, queue_io};
use crate::test_support::wait::poll_within;

const CAP: Duration = Duration::from_secs(5);
fn channel(f: &Fixture) -> ChannelId {
    ChannelId::new(f.channel)
}

fn one_original(f: &Fixture) {
    let disk = f.disk();
    assert_eq!(disk.len(), 1);
    assert_eq!(disk[0].message_id, f.message);
    assert_eq!(disk[0].text, "one boot original");
    assert_eq!(disk[0].source_message_ids, [f.message]);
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
                let old_message = MessageId::new(f.message - 1);
                let mailbox = f.shared.mailbox(channel(f));
                mailbox
                    .restore_active_turn(
                        Arc::new(crate::services::provider::CancelToken::new()),
                        UserId::new(7),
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
