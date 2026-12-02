//! The policy close commits in one captured mailbox step: clear, release, debit, fence, witness.
//! Any other outcome keeps the turn held with its receipt row, its +1 and the queued input.
use super::*;
use crate::services::discord::turn_finalizer::{PolicyCloseIntent, PolicyCloseOutcome};
use crate::services::turn_orchestrator::policy_close::test_hooks::{
    self as step, Loss, Probe, Stage,
};
use crate::services::turn_orchestrator::policy_close::{
    Point, PolicyClear, PolicyRetain, PolicyStage,
};
use crate::services::turn_orchestrator::{Intervention, InterventionMode};
use std::sync::Mutex;

pub(super) type Seen = Arc<Mutex<Vec<Stage>>>;

/// Arms the next request built on this thread to record each stage its step reaches.
pub(super) fn armed() -> Seen {
    let seen = Seen::default();
    let slot = seen.clone();
    step::arm(Box::new(move |stage| slot.lock().unwrap().push(stage)));
    seen
}

/// Makes the request's own step panic once at `at`.
pub(super) fn panic_once_at(probe: &Probe, at: Stage) {
    let fired = std::sync::atomic::AtomicBool::new(false);
    probe.on_stage(Box::new(move |stage| {
        if stage == at && !fired.swap(true, Ordering::Relaxed) {
            panic!("injected policy close panic at {stage:?}");
        }
    }));
}

/// A queued successor input: its id, payload and source ids must survive every close.
fn successor_input(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(3),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id), MessageId::new(id + 1)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("successor input {id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

type Queued = Vec<(MessageId, String, Vec<MessageId>)>;

impl Close {
    pub(super) fn channel(&self) -> ChannelId {
        ChannelId::new(self.row.channel_id)
    }

    fn other_channel(&self) -> ChannelId {
        ChannelId::new(self.row.channel_id + 1_000_000_000)
    }

    /// Whether the other channel's live turn still holds its slot.
    pub(super) async fn other_holds(&self) -> bool {
        let mailbox = self.shared.mailbox_peek(self.other_channel()).unwrap();
        mailbox.snapshot().await.cancel_token.is_some()
    }

    pub(super) fn active(&self) -> usize {
        self.shared.restart.global_active.load(Ordering::Relaxed)
    }

    pub(super) async fn slot(&self) -> Option<Arc<CancelToken>> {
        let mailbox = self.shared.mailbox_peek(self.channel()).unwrap();
        mailbox.snapshot().await.cancel_token
    }

    /// Whether the slot is still this close's own actor.
    pub(super) async fn actor_holds(&self) -> bool {
        self.slot()
            .await
            .is_some_and(|slot| Arc::ptr_eq(&slot, &self.actor))
    }

    pub(super) async fn queued(&self) -> Queued {
        let mailbox = self.shared.mailbox_peek(self.channel()).unwrap();
        let queue = mailbox.snapshot().await.intervention_queue;
        queue
            .into_iter()
            .map(|item| (item.message_id, item.text, item.source_message_ids))
            .collect()
    }

    /// Another channel's live turn, on a real actor of the same `SharedData`, with its +1, and one
    /// queued successor input here; a close must keep all of them.
    pub(super) async fn other_turn_and_queue(&self) -> Queued {
        assert!(
            discord::mailbox_try_start_turn_kinded(
                &self.shared,
                self.other_channel(),
                Arc::new(CancelToken::new()),
                UserId::new(4),
                MessageId::new(self.row.user_msg_id + 60),
                crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
            )
            .await
        );
        discord::increment_global_active(&self.shared, "other_turn");
        let provider = self.shared.provider.clone();
        let input = successor_input(self.row.user_msg_id + 50);
        discord::mailbox_enqueue_intervention(&self.shared, &provider, self.channel(), input).await;
        let queued = self.queued().await;
        assert_eq!(queued.len(), 1);
        queued
    }

    /// Writes the receipt and acks a shown notice, as `consume` does before it submits.
    pub(super) async fn acked(&self) -> InflightTurnState {
        let generation = self.shared.restart.current_generation;
        let admitted = self
            .row
            .admit_before_start_receipt(&self.proof.turn_nonce, self.proof.basis, generation)
            .await
            .unwrap();
        admitted
            .ack_before_start_notice(&shown().await)
            .await
            .unwrap()
    }

    /// The intent `consume` submits for `acked`, on the actor it captured.
    pub(super) fn intent(&self, acked: InflightTurnState) -> PolicyCloseIntent {
        let mailbox = self.shared.mailbox_peek(self.channel()).unwrap();
        policy_intent(
            &self.shared,
            &self.actor,
            &self.row,
            &self.proof,
            mailbox,
            acked,
        )
        .unwrap()
    }

    pub(super) async fn submit(&self, intent: PolicyCloseIntent) -> PolicyCloseOutcome {
        self.fin
            .submit_policy_close(intent, self.shared.clone())
            .await
    }

    /// Mailbox-release events published for this channel since `events` subscribed.
    pub(super) fn released(
        &self,
        events: &mut tokio::sync::broadcast::Receiver<
            crate::services::discord::turn_completion_events::TurnCompletionEvent,
        >,
    ) -> usize {
        let mut count = 0;
        while let Ok(event) = events.try_recv() {
            count += usize::from(
                event.channel_id == self.channel()
                    && event.phase
                        == crate::services::discord::turn_completion_events::TurnCompletionPhase::MailboxReleased,
            );
        }
        count
    }

    pub(super) fn events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<
        crate::services::discord::turn_completion_events::TurnCompletionEvent,
    > {
        crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
            &self.shared,
        )
    }
}

/// The held state: actor in the slot, the delivered receipt row's exact bytes, this turn's +1
/// beside the other turn's, and the successor input unchanged.
pub(super) async fn assert_held(
    close: &Close,
    bytes: &Option<Vec<u8>>,
    queued: &Queued,
    case: &str,
) {
    assert!(
        close.actor_holds().await,
        "{case}: the actor keeps the slot"
    );
    assert_eq!(
        close.bytes(),
        *bytes,
        "{case}: the receipt row keeps its bytes"
    );
    assert_eq!(close.active(), 2, "{case}: nothing debited");
    assert!(close.other_holds().await, "{case}: the other turn stays");
    assert_eq!(
        close.queued().await,
        *queued,
        "{case}: the successor input stays"
    );
}

/// The released state: no row, no slot, exactly this turn's debit, the successor input kept.
pub(super) async fn assert_released(close: &Close, queued: &Queued, case: &str) {
    assert!(close.slot().await.is_none(), "{case}: the slot is free");
    assert!(close.durable().is_none(), "{case}: the receipt row is gone");
    assert_eq!(close.active(), 1, "{case}: exactly one debit");
    assert!(close.other_holds().await, "{case}: the other turn stays");
    assert_eq!(
        close.queued().await,
        *queued,
        "{case}: the successor input stays"
    );
}

/// The same close asked again after its commit is confirmed by its witness: a successor started
/// since keeps its slot, row and +1, and nothing is debited or announced again.
#[tokio::test(flavor = "current_thread")]
async fn p10_fin_duplicate_exact_commit() {
    let close = Close::open(5_340_978, |_| {}).await;
    let queued = close.other_turn_and_queue().await;
    let acked = close.acked().await;
    assert!(matches!(
        close.submit(close.intent(acked.clone())).await,
        PolicyCloseOutcome::Settled
    ));
    let successor = Arc::new(CancelToken::new());
    assert!(
        discord::mailbox_try_start_turn_kinded(
            &close.shared,
            close.channel(),
            successor.clone(),
            UserId::new(1),
            MessageId::new(close.row.user_msg_id + 7),
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
        )
        .await
    );
    discord::increment_global_active(&close.shared, "successor");
    let mut row = close.row.clone();
    row.user_msg_id += 7;
    row.turn_nonce = successor.turn_nonce().map(str::to_owned);
    discord::inflight::save_inflight_state(&row).unwrap();
    let bytes = close.bytes();
    let mut events = close.events();
    let again = close.submit(close.intent(acked)).await;
    assert!(
        matches!(again, PolicyCloseOutcome::DuplicateConfirmed),
        "{again:?}"
    );
    assert!(
        close
            .slot()
            .await
            .is_some_and(|slot| Arc::ptr_eq(&slot, &successor))
    );
    assert_eq!(close.bytes(), bytes, "the successor's row stays");
    assert_eq!(close.active(), 2, "the successor's +1 stays");
    assert_eq!(close.queued().await, queued, "the queued input stays");
    assert_eq!(close.released(&mut events), 0);
    assert!(!successor.cancelled.load(Ordering::Relaxed));
}

/// A successor in the slot, or the same message and nonce under another token, is not this
/// close's turn: nothing clears, and the successor keeps its slot, row and +1.
#[tokio::test(flavor = "current_thread")]
async fn p10_fin_successor_or_actor_mismatch() {
    for same_episode in [false, true] {
        let close = Close::open(5_340_980, |_| {}).await;
        let queued = close.other_turn_and_queue().await;
        let acked = close.acked().await;
        let intent = close.intent(acked);
        let (channel, provider) = (close.channel(), close.shared.provider.clone());
        discord::mailbox_finish_turn(&close.shared, &provider, channel).await;
        let (successor, message) = if same_episode {
            let nonce = close.row.turn_nonce.clone();
            (
                Arc::new(CancelToken::from_persisted_turn_nonce(nonce)),
                close.row.user_msg_id,
            )
        } else {
            (Arc::new(CancelToken::new()), close.row.user_msg_id + 3)
        };
        let mailbox = close.shared.mailbox(channel);
        mailbox
            .restore_active_turn(successor.clone(), UserId::new(1), MessageId::new(message))
            .await;
        let bytes = close.bytes();
        let probe = intent.request.trace.probe();
        let outcome = close.submit(intent).await;
        assert!(
            matches!(outcome, PolicyCloseOutcome::Superseded),
            "{outcome:?}"
        );
        assert_eq!(probe.stages(), [Stage::BeforeClaim], "no clear was tried");
        assert!(
            close
                .slot()
                .await
                .is_some_and(|slot| Arc::ptr_eq(&slot, &successor))
        );
        assert_eq!(close.bytes(), bytes);
        assert_eq!(close.active(), 2);
        assert_eq!(close.queued().await, queued);
    }
}

/// A panic anywhere after the clear still finishes the release, the one debit, the fence and
/// the witness before the actor reads on; the close settles and asking again is a duplicate.
#[tokio::test(flavor = "current_thread")]
async fn p10_fin_panic_after_clear_commits() {
    for at in [
        Stage::AfterClear,
        Stage::AfterDetach,
        Stage::AfterFence,
        Stage::AfterCommit,
    ] {
        let close = Close::open(5_340_982, |_| {}).await;
        let queued = close.other_turn_and_queue().await;
        let acked = close.acked().await;
        let intent = close.intent(acked.clone());
        let unwound = intent.request.trace.probe();
        panic_once_at(&unwound, at);
        let outcome = close.submit(intent).await;
        assert!(
            matches!(outcome, PolicyCloseOutcome::Settled),
            "{at:?}: {outcome:?}"
        );
        assert_released(&close, &queued, &format!("{at:?}")).await;
        let intent = close.intent(acked);
        let asked = intent.request.trace.probe();
        let again = close.submit(intent).await;
        assert!(
            matches!(again, PolicyCloseOutcome::DuplicateConfirmed),
            "{at:?}: {again:?}"
        );
        // The unwound commit counted once; the duplicate counts none.
        let read = |probe: &Probe| {
            probe
                .snapshot()
                .judge(probe.request, &[Point::MailboxCommitted])
        };
        assert_eq!(
            (read(&unwound), read(&asked)),
            (Ok(vec![1]), Ok(vec![0])),
            "{at:?}"
        );
        assert_eq!(close.active(), 1, "{at:?}");
    }
}

/// Polls `work` once so its mailbox request is queued now, keeping it to await later.
pub(super) fn queue_now<T>(
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>> {
    let mut work: std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>> = Box::pin(work);
    let waker = futures::task::noop_waker();
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(
        work.as_mut().poll(&mut cx).is_pending(),
        "the request waits on the actor"
    );
    work
}

/// Admits and acks `close`'s receipt the way a first pass did, leaving it delivered.
async fn delivered(close: &Close) {
    let generation = close.shared.restart.current_generation;
    let admitted = close
        .row
        .admit_before_start_receipt(&close.proof.turn_nonce, close.proof.basis, generation)
        .await
        .unwrap();
    admitted
        .ack_before_start_notice(&shown().await)
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn native_8148_review_receipt_callback_preserves_native_authority() {
    use crate::services::discord::turn_finalizer::native_prepare::Handle;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    let runtime = crate::config::TestRuntimeRootGuard::new();
    HERDR_SETTLEMENT_OVERRIDE.set(true);
    let mut f = Fixture::at(
        runtime.path().join("runtime/receipt-native.json"),
        81489880,
        true,
    );
    let source = f.ticket.source.as_ref().unwrap().clone();
    let mut close = Close::open_in(1, f.ticket.channel_id, |row| {
        row.born_generation = 1;
        row.session_id = Some(source.session_id.clone());
        row.output_path = Some(source.transcript.to_string_lossy().into_owned());
        row.hosted_execution_nonce = source.target["execution_nonce"].as_str().map(str::to_owned);
    })
    .await;
    f.ticket.owning_episode.as_mut().unwrap().turn_nonce = close.actor.turn_nonce().unwrap().into();
    let mut stored = f.history.json().unwrap();
    stored["live"][0]["registration"]["native_settlement"]["ticket"] =
        serde_json::to_value(&f.ticket).unwrap();
    std::fs::write(
        runtime.path().join("runtime/receipt-native.json"),
        stored.to_string(),
    )
    .unwrap();
    close.fin = close.shared.turn_finalizer.clone();
    let key = TurnKey::new(close.channel(), close.row.user_msg_id, 1)
        .with_episode_nonce(close.actor.turn_nonce());
    close.fin.register_start(
        key,
        ProviderKind::Claude,
        RelayOwnerKind::None,
        &close.shared,
    );
    let handle = await_within(
        Handle::prepare(
            &close.shared,
            key,
            Some(close.actor.clone()),
            f.history.clone(),
            "native-fixture".into(),
            f.ticket.clone(),
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let acked = close.acked().await;
    let bytes = close.bytes().unwrap();
    let lock = discord::inflight::lock_inflight_state_path(&close.path()).unwrap();
    let refused = await_within(close.submit(close.intent(acked.clone())), WAIT_CAP).await;
    assert!(matches!(
        refused,
        PolicyCloseOutcome::Retained(PolicyRetain::Clear(PolicyClear::LockBusy))
    ));
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert!(close.actor_holds().await);
    assert_eq!(close.active(), 1);
    drop(lock);
    let mut replaced = acked.clone();
    replaced.user_msg_id += 100;
    std::fs::write(close.path(), serde_json::to_vec(&replaced).unwrap()).unwrap();
    let refused = await_within(close.submit(close.intent(acked.clone())), WAIT_CAP).await;
    assert!(matches!(refused, PolicyCloseOutcome::Retained(_)));
    assert!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert_eq!(close.active(), 1);
    std::fs::write(close.path(), bytes).unwrap();
    let settled = await_within(close.submit(close.intent(acked)), WAIT_CAP).await;
    assert!(
        matches!(settled, PolicyCloseOutcome::Settled),
        "{settled:?}"
    );
    await_within(
        async {
            while !f
                .history
                .native_settlement("native-fixture", &f.ticket)
                .unwrap()
                .cleanup_complete
            {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    assert!(!close.path().exists());
    assert!(!close.actor_holds().await);
    assert_eq!(close.active(), 0);
    assert_eq!(
        f.history
            .native_settlement("native-fixture", &f.ticket)
            .unwrap()
            .outcome
            .unwrap()
            .disposition,
        crate::services::tui_input::human_frame::history::v2::native::Disposition::Cancelled
    );
    drop(handle);
}
