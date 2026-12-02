//! A late policy close of an episode the finalizer already released exactly clears its receipt and
//! nothing else; without both the finalized ledger entry and the exact release fence it stays held.
use super::policy::armed;
use super::*;
use crate::services::discord::turn_finalizer::{
    FinalizeContext, FinalizeOutcome, PolicyCloseOutcome, TerminalEvent,
};
use crate::services::turn_orchestrator::policy_close::PolicyRetain;
use crate::services::turn_orchestrator::policy_close::test_hooks::Stage;
use std::sync::Mutex;

/// The ordinary exact terminal of the close's own episode, through the finalizer.
async fn finish_normally(shared: &Arc<SharedData>, fin: &TurnFinalizer, row: &InflightTurnState) {
    let channel = ChannelId::new(row.channel_id);
    let key = TurnKey::new(channel, row.user_msg_id, shared.restart.current_generation);
    let outcome = fin
        .submit_terminal_with_episode_nonce(
            key,
            shared.provider.clone(),
            TerminalEvent::Complete,
            FinalizeContext::bridge(),
            row.turn_nonce.clone(),
            shared.clone(),
        )
        .await;
    assert!(
        matches!(
            &outcome,
            FinalizeOutcome::Finalized {
                removed_token: Some(_),
                ..
            }
        ),
        "the exact terminal releases the episode"
    );
}

/// Starts a successor turn with its +1 in the close's channel.
async fn start_successor(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    message: u64,
) -> Arc<CancelToken> {
    let successor = Arc::new(CancelToken::new());
    assert!(
        discord::mailbox_try_start_turn_kinded(
            shared,
            channel,
            successor.clone(),
            UserId::new(1),
            MessageId::new(message),
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
        )
        .await
    );
    discord::increment_global_active(shared, "successor");
    successor
}

/// What a reconcile must leave alone: the slot owner, the count, the queue and the release events.
struct Untouched {
    slot: Option<Arc<CancelToken>>,
    active: usize,
    queued: Vec<(MessageId, String, Vec<MessageId>)>,
}

impl Untouched {
    async fn of(close: &Close) -> Self {
        Self {
            slot: close.slot().await,
            active: close.active(),
            queued: close.queued().await,
        }
    }

    async fn assert_same(&self, close: &Close, case: &str) {
        let slot = close.slot().await;
        assert_eq!(
            slot.as_ref().map(Arc::as_ptr),
            self.slot.as_ref().map(Arc::as_ptr),
            "{case}: the slot owner stays"
        );
        assert!(
            slot.is_none_or(|token| !token.cancelled.load(Ordering::Relaxed)),
            "{case}: the successor is not cancelled"
        );
        assert_eq!(close.active(), self.active, "{case}: nothing debited");
        assert_eq!(close.queued().await, self.queued, "{case}: the queue stays");
    }
}

/// The normal exact terminal wins the race while the bridge is about to submit its close: the
/// late close clears only the delivered receipt, and the successor, count and queue stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s2cd_normal_terminal_first_reconciles_receipt_only() {
    let close = Close::open(5_341_001, |_| {}).await;
    close.other_turn_and_queue().await;
    let mut events = close.events();
    let raced = Arc::new(Mutex::new(None));
    let (shared, fin, row) = (close.shared.clone(), close.fin.clone(), close.row.clone());
    let (handle, slot) = (tokio::runtime::Handle::current(), raced.clone());
    test_hooks::observe(Some(Box::new(move |step, _| {
        if step != "before_submit" {
            return;
        }
        let (shared, fin, row, handle) = (shared.clone(), fin.clone(), row.clone(), handle.clone());
        // The terminal and the successor run on another thread while the bridge waits here.
        let raced = std::thread::spawn(move || {
            handle.block_on(async move {
                finish_normally(&shared, &fin, &row).await;
                let channel = ChannelId::new(row.channel_id);
                let successor = start_successor(&shared, channel, row.user_msg_id + 9).await;
                let mailbox = shared.mailbox_peek(channel).unwrap();
                let queue = mailbox.snapshot().await.intervention_queue.len();
                let active = shared.restart.global_active.load(Ordering::Relaxed);
                (successor, queue, active)
            })
        })
        .join()
        .unwrap();
        *slot.lock().unwrap() = Some(raced);
    })));
    let seen = armed();
    let settled = close.consume(shown()).await;
    test_hooks::observe(None);
    let raced = raced.lock().unwrap().take();
    let (successor, queue, active) = raced.expect("the terminal raced the submit");
    assert!(settled, "the late close confirms the release");
    assert!(
        close.durable().is_none(),
        "the delivered receipt is cleared"
    );
    let stages = seen.lock().unwrap().clone();
    assert_eq!(
        stages,
        [Stage::BeforeClaim],
        "no commit stage and no finalize tail"
    );
    let after = Untouched::of(&close).await;
    assert!(
        after
            .slot
            .is_some_and(|slot| Arc::ptr_eq(&slot, &successor))
    );
    assert!(!successor.cancelled.load(Ordering::Relaxed));
    assert_eq!(close.active(), active, "nothing debited after the terminal");
    assert_eq!(
        after.queued.len(),
        queue,
        "the queue stays as the terminal left it"
    );
    assert_eq!(
        close.released(&mut events),
        1,
        "only the terminal's own release"
    );
}
