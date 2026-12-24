use std::{
    collections::HashMap,
    panic::AssertUnwindSafe,
    sync::{Arc, Weak},
    time::Duration,
};

use futures::FutureExt;
use serenity::model::id::ChannelId;
// `tokio::time::Instant` (not `std::time::Instant`) so deadlines respect the
// paused/virtual test clock and the production `interval` clock alike.
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::services::provider::{CancelToken, ProviderKind};
use crate::utils::observed_task::panic_payload_summary;

use super::SharedData;

#[cfg(unix)]
pub mod active_supply;
mod channel_lanes;
pub mod cleanup;
mod episode;
pub mod execution_context;
mod finalize;
#[cfg(unix)]
pub mod native_control;
#[cfg(unix)]
pub mod native_effects;
#[cfg(unix)]
pub mod native_prepare;
#[cfg(unix)]
mod recall_feedback;
pub mod terminal_handler;
pub mod transcript_lines;

/// Keep finalized admission authority beyond the longest bounded retry lineage.
/// Busy follow-up admission may settle up to five minutes after mailbox release;
/// retaining ten minutes also covers delayed Discord 429 handling without making
/// stale entries permanent. Pending pre-ledger edges use the same lifetime.
const COMPLETION_ADMISSION_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnKey {
    pub(in crate::services::discord) episode: Option<[u8; 32]>,
    pub channel_id: ChannelId,
    pub user_msg_id: u64,
    pub generation: u64,
}

impl TurnKey {
    pub fn new(channel_id: ChannelId, user_msg_id: u64, generation: u64) -> Self {
        Self {
            episode: None,
            channel_id,
            user_msg_id,
            generation,
        }
    }

    /// Bind only identity captured by this producer, never a later live turn.
    pub fn with_episode_nonce(mut self, nonce: Option<&str>) -> Self {
        self.episode = Some(episode::episode_fingerprint(nonce));
        self
    }

    pub fn matches_episode_nonce(self, nonce: Option<&str>) -> bool {
        self.episode
            .is_none_or(|expected| expected == episode::episode_fingerprint(nonce))
    }
}

/// Outcome of a terminal submission. The submitter uses this to decide whether
/// it owns the post-finalize bookkeeping (it performed the one finalize) or
/// must do nothing (someone else already finalized this turn).
pub enum FinalizeOutcome {
    /// This submission performed the one finalize.
    Finalized {
        removed_token: Arc<CancelToken>,
    },
    /// Another actor already finalized this turn; the submitter must do
    /// nothing (no counter touch, no Discord notice, no re-relay).
    AlreadyFinalized,
    Deferred,
}

pub enum FinalizeMsg {
    HostTerminated {
        key: TurnKey,
        provider: ProviderKind,
        actor: Weak<CancelToken>,
        shared: Arc<SharedData>,
        ack: oneshot::Sender<FinalizeOutcome>,
    },
    #[cfg(unix)]
    QueryHealthPending(oneshot::Sender<bool>),
}

pub struct TurnFinalizer {
    lanes: channel_lanes::ChannelLanes,
}

impl TurnFinalizer {
    pub fn spawn() -> Arc<Self> {
        Arc::new(Self {
            lanes: channel_lanes::ChannelLanes::on_current_runtime(),
        })
    }

    pub async fn submit_host_terminated(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        actor: Weak<CancelToken>,
        shared: Arc<SharedData>,
    ) -> FinalizeOutcome {
        let (ack, settled) = oneshot::channel();
        self.lanes.send(
            key.channel_id,
            FinalizeMsg::HostTerminated {
                key,
                provider,
                actor,
                shared,
                ack,
            },
        );
        settled.await.unwrap_or(FinalizeOutcome::AlreadyFinalized)
    }

    #[cfg(unix)]
    pub async fn pending_channels_for_health(
        &self,
    ) -> Option<std::collections::HashSet<ChannelId>> {
        self.lanes.pending_channels().await
    }
}

async fn actor_loop(mut inbox: channel_lanes::LaneInbox) {
    let mut settled: HashMap<TurnKey, Instant> = HashMap::new();
    loop {
        let msg = tokio::time::timeout(COMPLETION_ADMISSION_TTL, inbox.rx.recv()).await;
        let now = Instant::now();
        settled.retain(|_, at| now.duration_since(*at) < COMPLETION_ADMISSION_TTL);
        match msg {
            Ok(Some(FinalizeMsg::HostTerminated {
                key,
                provider,
                actor,
                shared,
                ack,
            })) => {
                let work = finalize::settle(&mut settled, key, &provider, actor, &shared);
                let outcome =
                    AssertUnwindSafe(work)
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|payload| {
                            tracing::error!(
                                panic = %panic_payload_summary(payload.as_ref()),
                                channel_id = key.channel_id.get(),
                                user_msg_id = key.user_msg_id,
                                "TurnFinalizer handler panicked; durable work retained"
                            );
                            FinalizeOutcome::AlreadyFinalized
                        });
                let _ = ack.send(outcome);
            }
            #[cfg(unix)]
            Ok(Some(FinalizeMsg::QueryHealthPending(ack))) => {
                let _ = ack.send(false);
            }
            Ok(None) => break,
            Err(_) => {}
        }
        if settled.is_empty() && inbox.retire_if_empty() {
            break;
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
mod test_panic_hook {
    use std::cell::Cell;

    thread_local! {
        static ARMED_IN_FINALIZE: Cell<bool> = const { Cell::new(false) };
    }

    pub(super) fn arm_in_finalize_once() {
        ARMED_IN_FINALIZE.with(|a| a.set(true));
    }

    pub(super) fn maybe_panic_in_finalize() {
        if ARMED_IN_FINALIZE.with(|a| a.replace(false)) {
            panic!("injected do_finalize side-effect panic after phase flip (#3866 test)");
        }
    }
}

/// Arms this thread's next `do_finalize` to panic, so a caller outside the finalizer can drive a
/// terminal that is acknowledged `AlreadyFinalized` with its token still held.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn arm_finalize_panic_once_for_test() {
    test_panic_hook::arm_in_finalize_once();
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod tests {
    use super::test_support::with_isolated_runtime_root;
    use super::*;
    use crate::services::discord::{
        make_shared_data_for_tests_with_storage, turn_completion_events,
    };
    use serenity::model::id::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    async fn active_turn(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        nonce: &str,
    ) -> (Arc<CancelToken>, TurnKey) {
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(nonce.into())));
        shared
            .mailbox(channel)
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(41))
            .await;
        shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
        let key = TurnKey::new(channel, 41, shared.restart.current_generation)
            .with_episode_nonce(Some(nonce));
        (token, key)
    }

    async fn submit(
        shared: &Arc<SharedData>,
        key: TurnKey,
        actor: &Arc<CancelToken>,
    ) -> FinalizeOutcome {
        shared
            .turn_finalizer
            .submit_host_terminated(
                key,
                ProviderKind::Claude,
                Arc::downgrade(actor),
                shared.clone(),
            )
            .await
    }

    async fn holder(shared: &SharedData, channel: ChannelId) -> Option<Arc<CancelToken>> {
        shared.mailbox(channel).snapshot().await.cancel_token
    }

    #[tokio::test(flavor = "current_thread")]
    async fn panic_in_settlement_keeps_its_turn_and_the_next_turn_still_settles() {
        with_isolated_runtime_root(|| async move {
            let shared = make_shared_data_for_tests_with_storage(None);
            let failing = ChannelId::new(3_866_001);
            let (token, key) = active_turn(&shared, failing, "first").await;
            arm_finalize_panic_once_for_test();
            for _ in 0..2 {
                assert!(matches!(
                    submit(&shared, key, &token).await,
                    FinalizeOutcome::AlreadyFinalized
                ));
                assert!(Arc::ptr_eq(
                    &holder(&shared, failing).await.unwrap(),
                    &token
                ));
            }
            let next = ChannelId::new(3_866_002);
            let (token, key) = active_turn(&shared, next, "second").await;
            assert!(matches!(
                submit(&shared, key, &token).await,
                FinalizeOutcome::Finalized { removed_token } if Arc::ptr_eq(&removed_token, &token)
            ));
            assert!(holder(&shared, next).await.is_none());
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
        })
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn settlement_releases_only_the_captured_actor_and_admits_the_queue_once() {
        with_isolated_runtime_root(|| async move {
            let shared = make_shared_data_for_tests_with_storage(None);
            let channel = ChannelId::new(3_866_003);
            let mut events = turn_completion_events::subscribe_turn_completion_events(&shared);
            let mut eligible = || {
                let mut seen = Vec::new();
                while let Ok(event) = events.try_recv() {
                    seen.push(event.queue_is_eligible());
                }
                seen
            };
            let (first, key) = active_turn(&shared, channel, "same").await;
            let (second, _) = active_turn(&shared, channel, "same").await;
            assert!(matches!(
                submit(&shared, key, &first).await,
                FinalizeOutcome::AlreadyFinalized
            ));
            assert!(Arc::ptr_eq(
                &holder(&shared, channel).await.unwrap(),
                &second
            ));
            assert_eq!(eligible(), Vec::<bool>::new());

            let (third, key) = active_turn(&shared, channel, "third").await;
            for expected in [vec![false, true], Vec::new()] {
                let settled = matches!(
                    submit(&shared, key, &third).await,
                    FinalizeOutcome::Finalized { .. }
                );
                assert_eq!(settled, !expected.is_empty());
                assert_eq!(eligible(), expected);
            }
            assert!(holder(&shared, channel).await.is_none());
            assert!(!third.cancelled.load(Ordering::Relaxed));
        })
        .await;
    }

    mod channel_isolation {
        use super::*;
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within, recv_within};

        fn released(outcome: &FinalizeOutcome, token: &Arc<CancelToken>) -> bool {
            matches!(
                outcome,
                FinalizeOutcome::Finalized { removed_token } if Arc::ptr_eq(removed_token, token)
            )
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn bridge_settlement_waiting_on_one_channel_holds_no_other_channel() {
            let _runtime = crate::config::TestRuntimeRootGuard::new();
            let shared = make_shared_data_for_tests_with_storage(None);
            let (a, a_key) = active_turn(&shared, ChannelId::new(9_054_100), "a").await;
            let (b, b_key) = active_turn(&shared, ChannelId::new(9_054_200), "b").await;

            let (release, gate) = std::sync::mpsc::channel::<()>();
            let (entered, holding) = oneshot::channel();
            let mailbox = shared.mailbox(a_key.channel_id);
            let held = tokio::spawn(async move {
                mailbox
                    .v2_request(move |_| {
                        let _ = entered.send(());
                        recv_within(&gate, WAIT_CAP);
                        Ok(())
                    })
                    .await
            });
            await_within(holding, WAIT_CAP).await.unwrap();

            let mut first = Box::pin(submit(&shared, a_key, &a));
            assert!(futures::poll!(first.as_mut()).is_pending());
            let second =
                tokio::time::timeout(Duration::from_secs(10), submit(&shared, b_key, &b)).await;
            let waiting = futures::poll!(first.as_mut()).is_pending();
            release.send(()).unwrap();
            held.await.unwrap().unwrap();
            let first = if waiting {
                await_within(first, WAIT_CAP).await
            } else {
                panic!("A settled while its mailbox was held");
            };

            assert!(
                second.is_ok_and(|outcome| released(&outcome, &b)),
                "B's settlement waited for A's mailbox"
            );
            assert!(released(&first, &a));
            assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
            for (key, token) in [(a_key, &a), (b_key, &b)] {
                assert!(matches!(
                    submit(&shared, key, token).await,
                    FinalizeOutcome::AlreadyFinalized
                ));
            }
        }

        #[tokio::test(flavor = "current_thread", start_paused = true)]
        async fn a_channel_settles_again_after_its_idle_actor_retired() {
            with_isolated_runtime_root(|| async {
                let shared = make_shared_data_for_tests_with_storage(None);
                let channel = ChannelId::new(9_054_300);
                let open = || shared.turn_finalizer.lanes.lanes.contains_key(&channel);
                for nonce in ["first", "second"] {
                    let (token, key) = active_turn(&shared, channel, nonce).await;
                    assert!(released(&submit(&shared, key, &token).await, &token));
                    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
                    assert!(open());
                    tokio::time::sleep(COMPLETION_ADMISSION_TTL * 2).await;
                    assert!(!open());
                }
            })
            .await;
        }
    }
}

#[cfg(test)]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::TurnFinalizer::submit_host_terminated;
        let _ = super::finalize::settle;
        let _ = super::episode::claim;
        let _ = super::episode::publish_released;
        let _ = super::episode::publish_queue_eligible;
    }
}
