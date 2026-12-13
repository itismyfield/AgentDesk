#![cfg(any(test, feature = "test-support"))]

use std::sync::{Arc, MutexGuard, PoisonError};

use tokio::sync::{mpsc, oneshot};

pub use super::pending_queue_persistence::{
    load_channel_pending_dispatch_marker_checked, load_channel_pending_queue_checked,
};
use super::{
    ActiveTurnKind, CancelToken, ChannelId, ChannelMailboxHandle, ChannelMailboxMsg,
    ChannelMailboxState, Intervention, InterventionMode, MessageId, RecoveryDoneSignal,
    TurnAdmissionOrder, UserId, reset_turn_finished_signal,
};

pub const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

/// Uses the crate-wide environment lock so root-mutating tests share one guard.
/// Retains `.lock()` for existing callers.
pub(crate) struct SharedEnvLock;

impl SharedEnvLock {
    pub(crate) fn lock(
        &self,
    ) -> Result<MutexGuard<'static, ()>, PoisonError<MutexGuard<'static, ()>>> {
        crate::config::shared_test_env_lock().lock()
    }
}

pub(crate) static TEST_ENV_LOCK: SharedEnvLock = SharedEnvLock;

pub fn lock_test_env() -> MutexGuard<'static, ()> {
    TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Fails the channel's next `count` queue saves.
pub fn fail_queue_saves(channel: super::ChannelId, count: usize) {
    for _ in 0..count {
        super::pending_queue_persistence::save_fault::fail_next(channel);
    }
}

/// Queue-save faults not yet consumed; disarms them when `clear`.
pub fn queue_save_faults(channel: super::ChannelId, clear: bool) -> usize {
    super::pending_queue_persistence::save_fault::armed(channel, clear)
}

static INJECTION_ABANDONS: std::sync::Mutex<Vec<super::ChannelId>> =
    std::sync::Mutex::new(Vec::new());

pub(crate) fn note_injection_abandon(channel: super::ChannelId) {
    let mut abandons = INJECTION_ABANDONS.lock().unwrap_or_else(|e| e.into_inner());
    abandons.push(channel);
}

/// Injection reservations the channel abandoned after its handback attempts ran out.
pub fn injection_abandons(channel: super::ChannelId) -> usize {
    let abandons = INJECTION_ABANDONS.lock().unwrap_or_else(|e| e.into_inner());
    abandons
        .iter()
        .filter(|abandoned| **abandoned == channel)
        .count()
}

pub(super) fn closed_handle() -> ChannelMailboxHandle {
    let (sender, receiver) = mpsc::unbounded_channel();
    drop(receiver);
    ChannelMailboxHandle {
        sender,
        recovery_done: Arc::new(RecoveryDoneSignal::new()),
    }
}

pub(super) fn make_intervention(
    message_id: u64,
    text: &str,
    created_at: std::time::Instant,
) -> Intervention {
    Intervention {
        author_id: UserId::new(1),
        author_is_bot: false,
        message_id: MessageId::new(message_id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(message_id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at,
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

pub(super) enum TurnFixture {
    Rebind {
        token: Arc<CancelToken>,
        owner: UserId,
        message: MessageId,
        kind: ActiveTurnKind,
        reply: oneshot::Sender<()>,
    },
    #[cfg(test)]
    CancelWithoutReason {
        expected: Arc<CancelToken>,
        reply: oneshot::Sender<super::CancelActiveTurnResult>,
    },
}

impl TurnFixture {
    pub(super) fn apply(self, state: &mut ChannelMailboxState, channel: ChannelId) {
        match self {
            Self::Rebind {
                token,
                owner,
                message,
                kind,
                reply,
            } => {
                if !state.remint_fence.refuses_discarded(&[message]) {
                    reset_turn_finished_signal(channel);
                    let was_idle = state.cancel_token.is_none();
                    state.active_turn_nonce = token.turn_nonce().map(str::to_owned);
                    state
                        .remint_fence
                        .note_started(Some(message), token.turn_nonce());
                    state.cancel_token = Some(token);
                    state.active_request_owner = Some(owner);
                    state.active_user_message_id = Some(message);
                    state.active_turn_kind = kind;
                    state.record_claim();
                    if was_idle || state.turn_started_at.is_none() {
                        state.turn_started_at = Some(chrono::Utc::now());
                    }
                    if was_idle || state.turn_started_instant.is_none() {
                        state.turn_started_instant = Some(std::time::Instant::now());
                    }
                }
                let _ = reply.send(());
            }
            #[cfg(test)]
            Self::CancelWithoutReason { expected, reply } => {
                use std::sync::atomic::Ordering::Relaxed;
                let token = super::matching_cancel_token(state, &expected);
                let already_stopping = token.as_ref().is_some_and(|t| t.cancelled.load(Relaxed));
                if let Some(token) = &token
                    && !already_stopping
                {
                    token.cancelled.store(true, Relaxed);
                }
                let _ = reply.send(super::CancelActiveTurnResult {
                    token,
                    already_stopping,
                });
            }
        }
    }
}

impl ChannelMailboxHandle {
    pub async fn try_start_turn(
        &self,
        token: Arc<CancelToken>,
        owner: UserId,
        message: MessageId,
    ) -> bool {
        self.try_start_turn_kinded(token, owner, message, ActiveTurnKind::UserOrAgent)
            .await
    }

    pub(super) async fn try_start_turn_kinded(
        &self,
        token: Arc<CancelToken>,
        owner: UserId,
        message: MessageId,
        kind: ActiveTurnKind,
    ) -> bool {
        self.try_start_turn_kinded_result(
            token,
            owner,
            message,
            kind,
            TurnAdmissionOrder::Immediate,
            None,
        )
        .await
        .started
    }

    pub async fn restore_active_turn(
        &self,
        token: Arc<CancelToken>,
        owner: UserId,
        message: MessageId,
    ) {
        self.restore_active_turn_kinded(token, owner, message, ActiveTurnKind::UserOrAgent)
            .await;
    }

    pub(super) async fn restore_active_turn_kinded(
        &self,
        token: Arc<CancelToken>,
        owner: UserId,
        message: MessageId,
        kind: ActiveTurnKind,
    ) {
        let _ = self
            .request(|reply| {
                ChannelMailboxMsg::TurnFixture(TurnFixture::Rebind {
                    token,
                    owner,
                    message,
                    kind,
                    reply,
                })
            })
            .await;
    }

    #[cfg(test)]
    pub(super) async fn cancel_current_without_reason_for_test(
        &self,
        expected: Arc<CancelToken>,
    ) -> super::CancelActiveTurnResult {
        self.request(|reply| {
            ChannelMailboxMsg::TurnFixture(TurnFixture::CancelWithoutReason { expected, reply })
        })
        .await
        .unwrap_or(super::CancelActiveTurnResult {
            token: None,
            already_stopping: false,
        })
    }
}
