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
use super::turn_completion_events::{
    TurnCompletionEvent, publish_queue_eligible_completion_event, publish_turn_completion_event,
};

#[cfg(unix)]
pub mod active_supply;
pub mod cleanup;
mod episode;
pub mod execution_context;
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

/// Identity carried by a submission. The ledger key is the FULL identity
/// (`channel_id`, `generation`, `user_msg_id`) so two SEQUENTIAL turns in the
/// same channel are distinct entries — a finalized turn-1 must NOT swallow
/// turn-2's terminal as `AlreadyFinalized` (stuck-channel bug).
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
    MailboxReleased {
        key: TurnKey,
        shared: Arc<SharedData>,
    },
    HostTerminated {
        key: TurnKey,
        provider: ProviderKind,
        actor: Weak<CancelToken>,
        shared: Arc<SharedData>,
        ack: oneshot::Sender<FinalizeOutcome>,
    },
    #[cfg(unix)]
    QueryHealthPending(oneshot::Sender<std::collections::HashSet<ChannelId>>),
}

/// A per-runtime actor, held as `Arc<TurnFinalizer>` on `SharedData`. One
/// owning task drains the `mpsc`; all public methods are cheap
/// submit-or-await wrappers.
pub struct TurnFinalizer {
    pub tx: mpsc::UnboundedSender<FinalizeMsg>,
}

impl TurnFinalizer {
    /// Spawn the owning actor task and return the handle. Cheap and idle until
    /// the first submission, so it is safe to construct unconditionally at
    /// every `SharedData` construction site (incl. tests). The actor task is
    /// only spawned when a Tokio runtime handle is available: synchronous unit
    /// tests build `SharedData` outside any runtime (`tokio::spawn` would
    /// panic), so without a reactor the unbounded sender just buffers and the
    /// dormant finalizer stays inert.
    pub fn spawn() -> Arc<Self> {
        let (tx, rx) = mpsc::unbounded_channel();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(actor_loop(rx));
        }
        Arc::new(Self { tx })
    }

    pub(in crate::services::discord) fn note_mailbox_released(
        &self,
        key: TurnKey,
        shared: Arc<SharedData>,
    ) {
        let _ = self.tx.send(FinalizeMsg::MailboxReleased { key, shared });
    }

    /// Physical hosted execution ended; settle its captured mailbox without provider output.
    pub async fn submit_host_terminated(
        &self,
        key: TurnKey,
        provider: ProviderKind,
        actor: Weak<CancelToken>,
        shared: Arc<SharedData>,
    ) -> FinalizeOutcome {
        let (ack, settled) = oneshot::channel();
        let _ = self.tx.send(FinalizeMsg::HostTerminated {
            key,
            provider,
            actor,
            shared,
            ack,
        });
        settled.await.unwrap_or(FinalizeOutcome::AlreadyFinalized)
    }

    #[cfg(unix)]
    pub async fn pending_channels_for_health(
        &self,
    ) -> Option<std::collections::HashSet<ChannelId>> {
        let (ack, rx) = oneshot::channel();
        self.tx.send(FinalizeMsg::QueryHealthPending(ack)).ok()?;
        rx.await.ok()
    }
}

struct SettledTurn {
    queue_eligible_published: bool,
    at: Instant,
}

impl SettledTurn {
    fn publish_queue_eligible(&mut self, shared: &SharedData, key: TurnKey) {
        if !std::mem::replace(&mut self.queue_eligible_published, true) {
            publish_queue_eligible_completion_event(shared, key.channel_id, Some(key.user_msg_id));
        }
    }
}

async fn actor_loop(mut rx: mpsc::UnboundedReceiver<FinalizeMsg>) {
    let mut settled: HashMap<TurnKey, SettledTurn> = HashMap::new();
    let mut released: HashMap<TurnKey, Instant> = HashMap::new();
    while let Some(msg) = rx.recv().await {
        let now = Instant::now();
        settled.retain(|_, turn| now.duration_since(turn.at) < COMPLETION_ADMISSION_TTL);
        released.retain(|_, at| now.duration_since(*at) < COMPLETION_ADMISSION_TTL);
        match msg {
            FinalizeMsg::MailboxReleased { key, shared } => match settled.get_mut(&key) {
                Some(turn) => turn.publish_queue_eligible(&shared, key),
                None => {
                    released.insert(key, now);
                }
            },
            FinalizeMsg::HostTerminated {
                key,
                provider,
                actor,
                shared,
                ack,
            } => {
                // #3866: the actor is a single, never-respawned task that
                // owns finalize for the whole process. The crate unwinds
                // (not `panic = "abort"`), so without this guard ONE panic
                // in a finalize side-effect would silently kill the loop
                // and every subsequent turn would fall through to
                // `AlreadyFinalized` (placeholder stuck / final answer
                // never delivered) for the rest of the process lifetime.
                // Contain the per-message handler: a caught panic logs and
                // resolves the ack as `AlreadyFinalized` so the submitter
                // does not hang, and the loop survives to finalize the next
                // turn.
                let work = settle(&mut settled, &mut released, key, &provider, actor, &shared);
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
            FinalizeMsg::QueryHealthPending(ack) => {
                let _ = ack.send(released.keys().map(|key| key.channel_id).collect());
            }
        }
    }
}

async fn settle(
    settled: &mut HashMap<TurnKey, SettledTurn>,
    released: &mut HashMap<TurnKey, Instant>,
    key: TurnKey,
    provider: &ProviderKind,
    actor: Weak<CancelToken>,
    shared: &Arc<SharedData>,
) -> FinalizeOutcome {
    #[cfg(unix)]
    if shared.holds_native_finalizer(provider, key) {
        return FinalizeOutcome::Deferred;
    }
    released.remove(&key);
    if settled.contains_key(&key) {
        return FinalizeOutcome::AlreadyFinalized;
    }
    let turn = settled.entry(key).or_insert(SettledTurn {
        queue_eligible_published: false,
        at: Instant::now(),
    });
    #[cfg(any(test, feature = "test-support"))]
    test_panic_hook::maybe_panic_in_finalize();
    let Some(actor) = actor.upgrade() else {
        return FinalizeOutcome::AlreadyFinalized;
    };
    let Ok(removed_token) = episode::claim(shared, provider, key, actor).await else {
        return FinalizeOutcome::AlreadyFinalized;
    };
    cleanup::schedule_input_reaction(shared, key, "turn_finalizer_cleanup");
    publish_turn_completion_event(
        shared,
        TurnCompletionEvent::mailbox_released(key.channel_id, Some(key.user_msg_id)),
    );
    let decremented = super::saturating_decrement_global_active(shared);
    let global_active = shared
        .restart
        .global_active
        .load(std::sync::atomic::Ordering::Relaxed);
    tracing::debug!(
        target: "agentdesk::global_active",
        channel_id = key.channel_id.get(),
        user_msg_id = key.user_msg_id,
        global_active,
        decremented,
        "global_active decrement"
    );
    turn.publish_queue_eligible(shared, key);
    FinalizeOutcome::Finalized { removed_token }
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

            shared
                .turn_finalizer
                .note_mailbox_released(key, shared.clone());
            #[cfg(unix)]
            assert!(
                shared
                    .turn_finalizer
                    .pending_channels_for_health()
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(eligible(), Vec::<bool>::new());
        })
        .await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_released_note_stays_pending_until_its_lifetime_ends() {
        with_isolated_runtime_root(|| async move {
            let shared = make_shared_data_for_tests_with_storage(None);
            let channel = ChannelId::new(3_866_004);
            let key = TurnKey::new(channel, 41, 0).with_episode_nonce(Some("released"));
            shared
                .turn_finalizer
                .note_mailbox_released(key, shared.clone());
            let pending = || async {
                shared
                    .turn_finalizer
                    .pending_channels_for_health()
                    .await
                    .unwrap()
                    .contains(&channel)
            };
            assert!(pending().await);
            tokio::time::advance(COMPLETION_ADMISSION_TTL).await;
            assert!(!pending().await);
        })
        .await;
    }
}
