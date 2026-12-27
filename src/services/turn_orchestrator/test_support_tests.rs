#![cfg(any(test, feature = "test-support"))]

use std::sync::{Arc, MutexGuard, PoisonError};

use tokio::sync::{mpsc, oneshot};

use super::{
    ActiveTurnKind, CancelToken, ChannelId, ChannelMailboxHandle, ChannelMailboxMsg,
    ChannelMailboxState, Intervention, InterventionMode, MessageId, RecoveryDoneSignal,
    TurnAdmissionOrder, UserId, reset_turn_finished_signal,
};

pub const AGENTDESK_ROOT_DIR_ENV: &str = "AGENTDESK_ROOT_DIR";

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

pub async fn admit_v2_fixture(
    handle: &ChannelMailboxHandle,
    channel: ChannelId,
    item: Intervention,
    persistence: &super::QueuePersistenceContext,
) -> Result<(), String> {
    let (path, namespace) = super::queued_head::v2_queue(persistence, channel)?;
    handle.v2_ensure(path, namespace).await?;
    let original = super::pending_queue_persistence::pending_queue_item_from_intervention(
        &item,
        channel,
        None,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    handle
        .v2_admit_ticket(original, format!("fixture-{}", item.message_id))
        .await
        .map_err(|error| format!("{error:?}"))
        .and_then(|outcome| {
            matches!(
                outcome,
                super::queued_head::v2::source_admission::Admitted::Queued
            )
            .then_some(())
            .ok_or_else(|| format!("fixture was not queued: {outcome:?}"))
        })
}

pub(super) fn closed_handle() -> ChannelMailboxHandle {
    let (sender, receiver) = mpsc::unbounded_channel();
    drop(receiver);
    ChannelMailboxHandle {
        sender,
        recovery_done: Arc::new(RecoveryDoneSignal::new()),
    }
}

pub fn queue_input(
    message_id: u64,
    author_id: u64,
    generation: u64,
    text: impl Into<String>,
    created_at: impl FnOnce() -> std::time::Instant,
) -> Intervention {
    Intervention {
        author_id: UserId::new(author_id),
        author_is_bot: false,
        message_id: MessageId::new(message_id),
        queued_generation: generation,
        source_message_ids: vec![MessageId::new(message_id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: text.into(),
        mode: InterventionMode::Soft,
        created_at: created_at(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

pub(super) fn make_intervention(
    message_id: u64,
    text: &str,
    created_at: std::time::Instant,
) -> Intervention {
    queue_input(message_id, 1, 1, text, || created_at)
}

pub fn queue_item(
    channel: u64,
    id: u64,
    author: u64,
    generation: u64,
    text: impl Into<String>,
) -> super::PendingQueueItem {
    let text: String = text.into();
    serde_json::from_value(serde_json::json!({
        "author_id":author,"message_id":id,"channel_id":channel,
        "source_message_ids":[id],"queued_generation":generation,"text":text
    }))
    .unwrap()
}

pub(super) enum TurnFixture {
    Rebind(
        Arc<CancelToken>,
        UserId,
        MessageId,
        ActiveTurnKind,
        oneshot::Sender<()>,
    ),
    #[cfg(test)]
    CancelWithoutReason(
        Arc<CancelToken>,
        oneshot::Sender<super::CancelActiveTurnResult>,
    ),
}

impl TurnFixture {
    pub(super) fn apply(self, state: &mut ChannelMailboxState, channel: ChannelId) {
        match self {
            Self::Rebind(token, owner, message, kind, reply) => {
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
            Self::CancelWithoutReason(expected, reply) => {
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
                ChannelMailboxMsg::TurnFixture(TurnFixture::Rebind(
                    token, owner, message, kind, reply,
                ))
            })
            .await;
    }

    #[cfg(test)]
    pub(super) async fn cancel_current_without_reason_for_test(
        &self,
        expected: Arc<CancelToken>,
    ) -> super::CancelActiveTurnResult {
        self.request(|reply| {
            ChannelMailboxMsg::TurnFixture(TurnFixture::CancelWithoutReason(expected, reply))
        })
        .await
        .unwrap_or(super::CancelActiveTurnResult {
            token: None,
            already_stopping: false,
        })
    }
}

impl super::PendingQueueItem {
    pub fn notice_claimed_for_test(&self) -> Option<bool> {
        self.queue_notice_claimed
    }
}
