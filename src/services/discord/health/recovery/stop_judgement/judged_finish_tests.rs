//! A stop's finish acts only on the turn it judged: a successor admitted between the judgement
//! and the finish, or a finish the actor does not answer, leaves the channel's turn in place.

use std::cell::RefCell;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::FutureExt;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::health::recovery::{
    HardStopRuntimeResult, RuntimeTurnStopResult, TOKEN_SUPERSEDED_PATH, stop_channel_runtime,
    stop_result::FINISH_UNOBSERVED_PATH, stop_runtime_turn_preserving_watcher,
};
use crate::services::discord::{self as discord, SharedData, inflight};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_lifecycle::TurnLifecycleTarget;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;

type Hook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

thread_local! {
    static HOOKS: RefCell<Vec<(ChannelId, Hook)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `hook` once, the next time a name-lookup stop on `channel` has judged it.
pub(crate) fn at<F>(channel: ChannelId, hook: impl FnOnce() -> F + Send + 'static)
where
    F: Future<Output = ()> + Send + 'static,
{
    let hook: Hook = Box::new(move || Box::pin(hook()));
    HOOKS.with_borrow_mut(|hooks| hooks.push((channel, hook)));
}

pub(super) async fn after_judge(channel: ChannelId) {
    let hook = HOOKS.with_borrow_mut(|hooks| {
        let at = hooks.iter().position(|(held, _)| *held == channel)?;
        Some(hooks.remove(at).1)
    });
    if let Some(hook) = hook {
        hook().await;
    }
}

/// A Claude runtime whose channel runs the process turn `judged`, with the provider session,
/// start time, inflight row and soft queue item the stop must leave to a successor.
pub(crate) struct Channel {
    pub(crate) shared: Arc<SharedData>,
    pub(crate) registry: Arc<HealthRegistry>,
    pub(crate) channel: ChannelId,
    pub(crate) judged: Arc<CancelToken>,
}

const QUEUED: u64 = 7;

impl Channel {
    pub(crate) async fn new(channel: u64) -> Self {
        let shared = discord::make_shared_data_for_tests();
        let registry = Arc::new(HealthRegistry::new());
        registry
            .register("claude".to_string(), shared.clone())
            .await;
        let channel = ChannelId::new(channel);
        let judged = Arc::new(CancelToken::new());
        let user_msg = MessageId::new(channel.get() + 1);
        let start = discord::mailbox_try_start_turn;
        assert!(start(&shared, channel, judged.clone(), UserId::new(7), user_msg).await);
        crate::services::discord::health::test_support::seed_runtime_session(&shared, channel)
            .await;
        shared
            .turn_start_times
            .insert(channel, std::time::Instant::now());
        let queued = ChannelMailboxRegistry::queued_for_test(channel.get() + QUEUED);
        let persistence = discord::queue_persistence_context(&shared, &claude(), channel);
        shared
            .mailbox(channel)
            .replace_queue(vec![queued], persistence)
            .await;
        Self::row(channel, 1);
        Self {
            shared,
            registry,
            channel,
            judged,
        }
    }

    /// The channel's inflight row for the turn admitted `n`th, with no session name.
    pub(crate) fn row(channel: ChannelId, n: u64) -> PathBuf {
        let root = inflight::inflight_runtime_root().expect("inflight root");
        let path = inflight::inflight_state_path(&root, &claude(), channel.get());
        let _ = std::fs::remove_file(&path);
        let user_msg = channel.get() + n;
        let text = format!("judged finish turn {n}");
        let row = inflight::InflightTurnState::new(
            claude(),
            channel.get(),
            None,
            1,
            user_msg,
            user_msg + 100,
            text,
            None,
            None,
            None,
            Some("fifo".to_string()),
            0,
        );
        inflight::save_inflight_state_create_new(&row).expect("persist the inflight row");
        path
    }

    /// Waits until the stop raised the judged turn's cancel flag, then admits a successor.
    pub(crate) async fn admit_successor_after_cancel(&self) -> Successor {
        self.wait_judged_cancelled().await;
        admit_successor(&self.shared, self.channel).await
    }

    pub(crate) async fn wait_judged_cancelled(&self) {
        while !self.judged.cancelled.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }

    /// The successor `next` holds the channel with its row, session and start time, untouched.
    pub(crate) async fn assert_successor_kept(&self, next: &Successor, case: &str) {
        let snapshot = discord::mailbox_snapshot(&self.shared, self.channel).await;
        let held = snapshot.cancel_token.as_ref();
        assert!(
            held.is_some_and(|held| Arc::ptr_eq(held, &next.token)),
            "{case}: Y holds it"
        );
        assert_eq!(
            snapshot.active_user_message_id,
            Some(next.user_msg),
            "{case}"
        );
        assert!(
            !next.token.cancelled.load(Ordering::SeqCst),
            "{case}: Y not cancelled"
        );
        let queued = snapshot
            .intervention_queue
            .iter()
            .map(|item| item.message_id);
        let queued: Vec<_> = queued.map(MessageId::get).collect();
        assert_eq!(queued, [self.channel.get() + QUEUED], "{case}: Y's queue");
        self.assert_runtime_kept(case).await;
        let path = Self::row_path(self.channel);
        assert_eq!(file_state(&path), next.row, "{case}: Y's row as it was");
    }

    /// The provider session and turn start time a cleanup would clear are still there.
    pub(crate) async fn assert_runtime_kept(&self, case: &str) {
        let session = self
            .shared
            .core
            .lock()
            .await
            .sessions
            .get(&self.channel)
            .cloned();
        let session = session.and_then(|session| session.session_id);
        assert_eq!(
            session.as_deref(),
            Some("runtime-provider-session"),
            "{case}"
        );
        let started = self.shared.turn_start_times.contains_key(&self.channel);
        assert!(started, "{case}: the start time stays");
    }

    pub(crate) fn row_path(channel: ChannelId) -> PathBuf {
        let root = inflight::inflight_runtime_root().expect("inflight root");
        inflight::inflight_state_path(&root, &claude(), channel.get())
    }

    fn target(&self) -> TurnLifecycleTarget {
        TurnLifecycleTarget {
            provider: Some(claude()),
            channel_id: Some(self.channel),
            tmux_name: String::new(),
        }
    }

    pub(crate) async fn force_kill(&self) -> RuntimeTurnStopResult {
        force_kill(&self.shared, self.channel).await
    }

    async fn lookup_stop(&self) -> HardStopRuntimeResult {
        let channel = Some(self.channel.get());
        stop_runtime_turn_preserving_watcher(Some(&self.registry), None, channel, None, "rs13")
            .await
    }
}

pub(crate) async fn force_kill(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) -> RuntimeTurnStopResult {
    let policy = TmuxCleanupPolicy::CleanupSession {
        termination_reason_code: Some("rs13_force"),
    };
    let nameless = (Some(None), None);
    stop_channel_runtime(shared, &claude(), channel, "rs13", policy, nameless).await
}

/// Ends the channel's turn, if any, and admits `Y` in one step, as a turn ending while a queued
/// message starts; `Y` writes its own row.
pub(crate) async fn admit_successor(shared: &SharedData, channel: ChannelId) -> Successor {
    let handle = shared.mailbox(channel);
    let next = Arc::new(CancelToken::new());
    let user_msg = MessageId::new(channel.get() + 2);
    let persistence = discord::queue_persistence_context(shared, &claude(), channel);
    let finish = handle.finish_turn(persistence);
    let start = handle.try_start_turn(next.clone(), UserId::new(8), user_msg);
    let (_, started) = tokio::join!(finish, start);
    assert!(started, "Y holds the channel");
    let row = Channel::row(channel, 2);
    Successor {
        token: next,
        user_msg,
        row: file_state(&row),
    }
}

pub(crate) struct Successor {
    pub(crate) token: Arc<CancelToken>,
    user_msg: MessageId,
    row: Option<(Vec<u8>, std::time::SystemTime)>,
}

pub(crate) fn claude() -> ProviderKind {
    ProviderKind::Claude
}

/// The row's bytes and modification time, which any save changes.
pub(crate) fn file_state(path: &PathBuf) -> Option<(Vec<u8>, std::time::SystemTime)> {
    let bytes = std::fs::read(path).ok()?;
    Some((bytes, std::fs::metadata(path).ok()?.modified().ok()?))
}

/// A current-thread runtime on paused time, so a stop's three-second wait passes at once.
pub(crate) fn run<F: Future>(future: F) -> F::Output {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().start_paused(true).build().unwrap();
    runtime.block_on(future)
}

// A stop whose judged turn ends and whose channel admits a successor during its wait leaves the
// successor, its queue, row, session and start time, and sets no latch or completion for it.
#[test]
fn a_stop_leaves_a_turn_admitted_after_the_judged_one_ended() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    run(async {
        let fx = Channel::new(5_340_131_000).await;
        let target = fx.target();
        let stop = crate::services::turn_lifecycle::stop_turn_preserving_queue;
        let stop = stop(Some(fx.registry.as_ref()), &target, "rs13");
        let race = async {
            let next = fx.admit_successor_after_cancel().await;
            let handle = fx.shared.mailbox(fx.channel);
            handle.recovery_done().reset();
            let events = discord::turn_completion_events::subscribe_turn_completion_events;
            (next, handle, events(&fx.shared))
        };
        let (result, (next, handle, mut events)) = tokio::join!(stop, race);

        assert!(!result.host_guard_kept(), "the judged turn was stopped");
        fx.assert_successor_kept(&next, "preserve").await;
        let recovery = handle.recovery_done().wait().now_or_never();
        assert!(recovery.is_none(), "no recovery done for Y");
        let finished = fx.shared.mailboxes.turn_finished(fx.channel);
        assert!(
            finished.wait().now_or_never().is_none(),
            "Y's turn is not finished"
        );
        while let Ok(event) = events.try_recv() {
            assert_ne!(
                event.channel_id, fx.channel,
                "no completion for Y: {event:?}"
            );
        }

        // A finish the channel's actor does not answer clears nothing and keeps the turn.
        let fx = Channel::new(5_340_131_100).await;
        let row = file_state(&Channel::row_path(fx.channel));
        let target = fx.target();
        let stop = crate::services::turn_lifecycle::stop_turn_preserving_queue;
        let stop = stop(Some(fx.registry.as_ref()), &target, "rs13");
        let unanswered = async {
            fx.wait_judged_cancelled().await;
            fx.shared.mailboxes.insert_unreachable_for_test(fx.channel);
        };
        let (result, ()) = tokio::join!(stop, unanswered);
        fx.assert_runtime_kept("unanswered").await;
        assert_eq!(
            file_state(&Channel::row_path(fx.channel)),
            row,
            "unanswered: row"
        );
        assert!(result.host_guard_kept(), "unanswered: kept");
        fx.shared.mailboxes.remove_fixture_for_test(fx.channel);
    });
}

// A stop whose judged turn was superseded reports the owner queue's waiting depth: the V2 front an
// attempt carries is not waiting, and the empty V1 queue is not the one that owns the input.
#[test]
fn a_superseded_stop_reports_the_owner_queue_waiting_depth() {
    use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
    let _root = crate::config::TestRuntimeRootGuard::new();
    run(async {
        let fx = Channel::new(5_340_134_000).await;
        let target = fx.target();
        let stop = crate::services::turn_lifecycle::stop_turn_preserving_queue;
        let stop = stop(Some(fx.registry.as_ref()), &target, "rs13");
        let race = async {
            let next = fx.admit_successor_after_cancel().await;
            let (handle, channel) = (fx.shared.mailbox(fx.channel), fx.channel);
            let persistence = discord::queue_persistence_context(&fx.shared, &claude(), channel);
            handle.replace_queue(Vec::new(), persistence.clone()).await;
            let (path, namespace) = v2_queue(&persistence, channel).unwrap();
            handle.v2_adopt(path, namespace).await.unwrap();
            let item = |id: u64| -> PendingQueueItem {
                serde_json::from_value(serde_json::json!({"author_id": 7, "message_id": id,
                    "channel_id": channel.get(), "source_message_ids": [id],
                    "queued_generation": 1, "text": format!("queued {id}")}))
                .unwrap()
            };
            let (front, waiting) = (item(9_974_101), item(9_974_102));
            let attempt = serde_json::json!({"nonce": "superseded", "provider": "claude",
                "target": {"host": "tmux", "owner": "s", "root": "/test", "execution_nonce": "e"},
                "source": {"kind": "pre_source", "expected_session_id": null,
                    "expected_transcript": null, "binding_watermark": null}});
            let attempted = handle.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                owner
                    .enqueue_fixture(&front)
                    .map_err(|e| format!("{e:?}"))?;
                let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
                let key =
                    owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
                drop(owner.arm(&key, u64::MAX - 60_000)?);
                owner
                    .enqueue_fixture(&waiting)
                    .map_err(|e| format!("{e:?}"))
            });
            assert_eq!(attempted.await, Ok(true));
            next
        };
        let (result, _next) = tokio::join!(stop, race);
        let superseded = crate::services::discord::health::TOKEN_SUPERSEDED_PATH;
        assert_eq!(result.lifecycle_path, superseded);
        assert_eq!(
            result.queue_depth,
            Some(1),
            "an agent stop's `queued_remaining`"
        );
    });
}

// A force-kill keeps a turn superseded during its wait: nothing of the successor's is cleared or
// killed.
#[test]
fn a_force_kill_keeps_a_superseded_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    run(async {
        let fx = Channel::new(5_340_132_000).await;
        let (result, next) = tokio::join!(fx.force_kill(), fx.admit_successor_after_cancel());
        fx.assert_successor_kept(&next, "superseded").await;
        assert_eq!(result.lifecycle_path, TOKEN_SUPERSEDED_PATH);
    });
}

#[test]
fn c1_lookup_stop_keeps_runtime_when_live_receiver_drops_judgement_reply() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    run(async {
        let fx = Channel::new(6_325_451).await;
        fx.shared
            .mailboxes
            .insert_reply_dropping_for_test(fx.channel);
        let handle = fx.shared.mailbox_peek(fx.channel).unwrap();
        assert!(!handle.is_closed());
        assert!(handle.cancel_token().await.is_err());
        let result = fx.lookup_stop().await;
        fx.assert_runtime_kept("live receiver lost reply").await;
        assert_eq!(
            result.cleanup_path, "host-guard-kept",
            "lost judgement reply must not retire the session"
        );
        assert!(!fx.judged.cancelled.load(Ordering::SeqCst));
        fx.shared.mailboxes.remove_fixture_for_test(fx.channel);
    });
}

// The name-lookup stop leaves a successor and an unanswered finish in place.
// A confirmed closed actor or an absent actor takes the existing offline cleanup.
#[test]
fn a_lookup_stop_finishes_only_the_turn_it_judged() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    run(async {
        let cases = [
            "superseded",
            "empty",
            "unanswered",
            "no actor",
            "dead actor",
        ];
        for (n, case) in cases.into_iter().enumerate() {
            let fx = Channel::new(5_340_133_000 + n as u64 * 100).await;
            let (shared, channel) = (fx.shared.clone(), fx.channel);
            if case == "empty" {
                let persistence = discord::queue_persistence_context(&shared, &claude(), channel);
                let finished = shared.mailbox(channel).finish_turn(persistence).await;
                assert!(finished.removed_token.is_some(), "{case}: judged empty");
            }
            if case == "no actor" {
                shared.mailboxes.remove_fixture_for_test(channel);
            }
            if case == "dead actor" {
                shared.mailboxes.insert_unreachable_for_test(channel);
            }
            let next = Arc::new(std::sync::Mutex::new(None));
            let held = next.clone();
            at(channel, move || async move {
                match case {
                    "superseded" | "empty" => {
                        let next = admit_successor(&shared, channel).await;
                        *held.lock().unwrap() = Some(next);
                    }
                    "unanswered" => shared.mailboxes.insert_reply_dropping_for_test(channel),
                    _ => {}
                }
            });
            let result = fx.lookup_stop().await;

            let next = next.lock().unwrap().take();
            match next {
                Some(next) => fx.assert_successor_kept(&next, case).await,
                None if case == "unanswered" => {
                    fx.assert_runtime_kept(case).await;
                    assert_eq!(result.cleanup_path, FINISH_UNOBSERVED_PATH, "{case}: kept");
                }
                None => {
                    let session = fx.shared.core.lock().await.sessions.get(&channel).cloned();
                    let session = session.and_then(|session| session.session_id);
                    assert_eq!(session, None, "{case}: the session is cleared");
                    assert_eq!(result.cleanup_path, "mailbox_fallback", "{case}");
                }
            }
            fx.shared.mailboxes.remove_fixture_for_test(channel);
        }
    });
}
