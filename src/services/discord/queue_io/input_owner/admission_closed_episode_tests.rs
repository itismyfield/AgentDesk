use super::*;
use crate::services::discord::hold_bound::{self, Decline, HoldWitness};
use crate::services::discord::session_transition::SessionTransitionLease;
use crate::services::discord::turn_lease::LeaseIdentity;
use crate::services::turn_orchestrator::QueuePersistenceContext;
use tokio::sync::Notify;

#[tokio::test(start_paused = true)]
async fn hold_bound_closed_proof_does_not_stage_operator_notice_and_legacy_rechecks_lease_after_last_look()
 {
    let _root = TestRuntimeRootGuard::with_isolated_config();
    for (channel, swap) in [(84_354, false), (84_355, true)] {
        let rig = Rig::open(channel, ProviderKind::Claude, None, true).await;
        rig.lease(Some(OLD_MESSAGE)).await;
        rig.hold().await;
        let hold =
            hold_bound::with_drive_clock(&rig.drive, |clock| Some(clock.hold.clone())).unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let finish_read = Arc::new(Notify::new());
        let task = tokio::spawn({
            let (state, reads, finish_read) =
                (rig.shared.clone(), reads.clone(), finish_read.clone());
            async move {
                let id = ChannelId::new(channel);
                let mailbox = state.mailbox(id);
                hold_bound::release_with(
                    &state,
                    channel,
                    &hold,
                    async |old: &LeaseIdentity| {
                        assert!(
                            state
                                .session_transition_locks
                                .lock(id)
                                .try_lock_owned()
                                .is_ok()
                        );
                        let sample = reads.fetch_add(1, Ordering::SeqCst) + 1;
                        if sample == 3 {
                            finish_read.notified().await;
                        }
                        Ok(if swap {
                            HoldWitness::Legacy("herdr")
                        } else {
                            HoldWitness::Closed(old.clone())
                        })
                    },
                    async |lease: &SessionTransitionLease<'_, SharedData>,
                           expected: LeaseIdentity| {
                        assert!(!swap);
                        assert!(lease.matches(state.as_ref(), id));
                        assert!(
                            state
                                .session_transition_locks
                                .lock(id)
                                .try_lock_owned()
                                .is_err()
                        );
                        let actor = mailbox.snapshot().await.cancel_token.unwrap();
                        mailbox
                            .release_turn_lease_if_matches(
                                actor,
                                MessageId::new(expected.user_message_id),
                                expected.turn_nonce,
                                std::time::Instant::now(),
                                QueuePersistenceContext::new(
                                    &ProviderKind::Claude,
                                    &state.token_hash,
                                    None,
                                ),
                                None,
                            )
                            .await
                            .removed_token
                            .is_some()
                    },
                )
                .await
            }
        });
        until(|| reads.load(Ordering::SeqCst) == 1, "first sample").await;
        step(LOOK).await;
        until(|| reads.load(Ordering::SeqCst) == 2, "second sample").await;
        step(LOOK).await;
        until(|| reads.load(Ordering::SeqCst) == 3, "last sample").await;
        let successor = if swap {
            rig.lease(Some(OLD_MESSAGE)).await;
            rig.mailbox.snapshot().await.cancel_token
        } else {
            None
        };
        finish_read.notify_one();
        let result = task.await.unwrap();
        if let Some(next) = successor {
            assert!(matches!(result, Err(Decline::Reset("lease_changed"))));
            let slot = rig.mailbox.snapshot().await;
            assert!(Arc::ptr_eq(&next, slot.cancel_token.as_ref().unwrap()));
            assert!(rig.row().is_some());
        } else {
            assert!(matches!(
                result,
                Ok((_, "herdr", "verified_closed_episode"))
            ));
            assert!(!rig.mailbox.has_active_turn().await.unwrap());
        }
        let notice = crate::services::discord::queue_io::retained_notice::hold_bound_notice_dir(
            "claude",
            &rig.shared.token_hash,
        )
        .unwrap();
        assert!(!notice.exists());
        assert_eq!(rig.mailbox.snapshot().await.queue_depth(), 1);
    }
}
