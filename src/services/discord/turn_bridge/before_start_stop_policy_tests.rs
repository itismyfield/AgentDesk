//! The policy close commits in one captured mailbox step: clear, release, debit, fence, witness.
//! Any other outcome keeps the turn held with its receipt row, its +1 and the queued input.
use super::*;
use crate::services::discord::turn_finalizer::{PolicyCloseIntent, PolicyCloseOutcome};
use crate::services::turn_orchestrator::{Intervention, InterventionMode};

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

#[tokio::test(flavor = "current_thread")]
async fn native_8148_review_receipt_callback_preserves_native_authority() {
    use crate::services::discord::turn_finalizer::native_prepare::fixtures;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

    let runtime = crate::config::TestRuntimeRootGuard::new();
    HERDR_SETTLEMENT_OVERRIDE.set(true);
    let mut fixture = Fixture::at(
        runtime.path().join("runtime/receipt-native.json"),
        81489880,
        true,
    );
    let source = fixture.ticket.source.as_ref().unwrap().clone();
    let close = Close::open_in(1, fixture.ticket.channel_id, |row| {
        row.born_generation = 1;
        row.session_id = Some(source.session_id.clone());
        row.output_path = Some(source.transcript.to_string_lossy().into_owned());
        row.hosted_execution_nonce = source.target["execution_nonce"].as_str().map(str::to_owned);
    })
    .await;
    let episode = fixture.ticket.owning_episode.as_mut().unwrap();
    episode.turn_nonce = close.actor.turn_nonce().unwrap().into();
    episode.user_message_id = close.row.user_msg_id;
    fixtures::activate(&close.shared, runtime.path());
    let id = fixtures::keyed(&close.shared, &fixture.ticket, "receipt-policy-refused").await;
    let acked = close.acked().await;
    let bytes = close.bytes().unwrap();
    let lock = discord::inflight::lock_inflight_state_path(&close.path()).unwrap();
    let refused = await_within(close.submit(close.intent(acked.clone())), WAIT_CAP).await;
    assert!(matches!(
        refused,
        PolicyCloseOutcome::Retained(_) | PolicyCloseOutcome::Superseded
    ));
    drop(lock);
    let refused = await_within(close.submit(close.intent(acked)), WAIT_CAP).await;
    assert!(matches!(
        refused,
        PolicyCloseOutcome::Retained(_) | PolicyCloseOutcome::Superseded
    ));
    let owner = close
        .shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .existing(close.channel().get())
        .await
        .unwrap()
        .unwrap();
    assert!(
        owner
            .lock()
            .await
            .settlement()
            .attempt(&id)
            .unwrap()
            .phase
            .outcome()
            .is_none()
    );
    assert_eq!(close.bytes(), Some(bytes));
    assert!(close.actor_holds().await);
    assert_eq!(close.active(), 1);
}
