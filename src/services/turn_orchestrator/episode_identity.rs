use std::time::Instant;

use poise::serenity_prelude::MessageId;

#[cfg(unix)]
use super::queued_head::{QueueIdentity, v2_types::AttemptRef};
use super::*;

#[derive(Clone, Debug)]
pub(super) enum TurnNonceGuard {
    Ignore,
    Exact(Option<String>),
}

impl TurnNonceGuard {
    pub(super) fn exact(turn_nonce: Option<String>) -> Self {
        Self::Exact(turn_nonce.filter(|nonce| !nonce.is_empty()))
    }

    /// The one episode a matching finish provably took; `Ignore` names none.
    pub(super) fn named_nonce(&self) -> Option<&str> {
        match self {
            Self::Exact(Some(nonce)) => Some(nonce),
            _ => None,
        }
    }
}

pub(super) fn turn_nonce_guard_matches(
    guard: &TurnNonceGuard,
    active_turn_nonce: Option<&str>,
) -> bool {
    match guard {
        TurnNonceGuard::Ignore => true,
        TurnNonceGuard::Exact(expected) => expected.as_deref() == active_turn_nonce,
    }
}

pub enum ReleaseCommit {
    #[cfg(unix)]
    Native(
        Box<(
            native_settlement::EffectClaim,
            AttemptRef,
            Vec<QueueIdentity>,
        )>,
    ),
    HoldBound {
        notice_id: uuid::Uuid,
        apply: Box<dyn FnOnce() -> Result<(), String> + Send>,
    },
}

impl ChannelMailboxHandle {
    /// One policy close on this actor incarnation only; a lost send and a lost reply stay
    /// apart, and neither is retried on another actor.
    pub async fn commit_policy_close(
        &self,
        request: policy_close::PolicyCloseRequest,
    ) -> Result<policy_close::PolicyMailboxOutcome, policy_close::PolicyStage> {
        let (reply, answer) = oneshot::channel();
        let request = Box::new(request);
        (self.sender)
            .send(ChannelMailboxMsg::PolicyClose { request, reply })
            .map_err(|_| policy_close::PolicyStage::MailboxSend)?;
        answer
            .await
            .map_err(|_| policy_close::PolicyStage::MailboxReply)
    }

    /// Recovery re-mint: the actor refuses an episode that did not start after
    /// its last exact release in the same step as the claim, so no release can
    /// land between check and mint.
    pub async fn try_start_turn_unless_released(
        &self,
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> TryStartTurnResult {
        let episode = cancel_token.turn_nonce().map(str::to_owned);
        self.try_start_turn_adopting(
            cancel_token,
            request_owner,
            user_message_id,
            ActiveTurnKind::UserOrAgent,
            episode,
            persistence,
        )
        .await
    }

    /// Re-adoption of a persisted episode under a possibly different token:
    /// the fence judges `episode_nonce`, the installed token is what starts.
    pub async fn try_start_turn_adopting(
        &self,
        cancel_token: Arc<CancelToken>,
        request_owner: UserId,
        user_message_id: MessageId,
        turn_kind: ActiveTurnKind,
        episode_nonce: Option<String>,
        persistence: QueuePersistenceContext,
    ) -> TryStartTurnResult {
        self.request(|reply| ChannelMailboxMsg::TryStartTurn {
            cancel_token,
            request_owner,
            user_message_id,
            turn_kind,
            admission_order: TurnAdmissionOrder::Immediate,
            fence_episode: Some(episode_nonce),
            owner_front: None,
            persistence: Some(persistence),
            reply,
        })
        .await
        .unwrap_or_default()
    }

    async fn request_finish_if_matches(&self, request: FinishIfMatches) -> FinishTurnResult {
        self.request(|reply| ChannelMailboxMsg::FinishTurnIfMatches {
            request: Box::new(request),
            reply,
        })
        .await
        .unwrap_or(FinishTurnResult {
            removed_token: None,
            has_pending: false,
            mailbox_online: false,
            queue_exit_events: Vec::new(),
            persistence_error: None,
        })
    }

    /// Operator recovery preserves queue payloads, ordering and pending claims.
    pub async fn release_turn_lease_if_matches(
        &self,
        expected_actor: Arc<CancelToken>,
        expected_user_message_id: MessageId,
        expected_turn_nonce: String,
        active_started_before: Instant,
        persistence: QueuePersistenceContext,
        commit: Option<ReleaseCommit>,
    ) -> FinishTurnResult {
        self.request_finish_if_matches(FinishIfMatches {
            expected_actor: Some(expected_actor),
            expected_user_message_id,
            active_started_before: Some(active_started_before),
            turn_nonce_guard: TurnNonceGuard::exact(Some(expected_turn_nonce)),
            preserve_queue: true,
            commit,
            persistence,
        })
        .await
    }

    #[cfg(unix)]
    pub async fn finish_native_primary(
        &self,
        claim: native_settlement::EffectClaim,
        (key, originals): (AttemptRef, Vec<QueueIdentity>),
        actor: Arc<CancelToken>,
        before: Instant,
        persistence: QueuePersistenceContext,
    ) -> Option<FinishTurnResult> {
        let episode = claim.episode()?;
        let request = FinishIfMatches {
            expected_actor: Some(actor),
            expected_user_message_id: MessageId::new(episode.user_message_id),
            active_started_before: Some(before),
            turn_nonce_guard: TurnNonceGuard::exact(Some(episode.turn_nonce.clone())),
            preserve_queue: false,
            commit: Some(ReleaseCommit::Native(Box::new((claim, key, originals)))),
            persistence,
        };
        Some(self.request_finish_if_matches(request).await)
    }

    /// Episode-identity + monotonic-start guarded finish for durable repair.
    /// The actor compares both axes before taking the active token, so a stale
    /// row cannot release a same-message-id successor admitted before the sweep.
    pub async fn finish_turn_if_matches_episode_started_before(
        &self,
        expected_user_message_id: MessageId,
        expected_turn_nonce: Option<String>,
        active_started_before: Instant,
        persistence: QueuePersistenceContext,
    ) -> FinishTurnResult {
        self.finish_turn_if_matches_episode_and_actor_started_before(
            expected_user_message_id,
            expected_turn_nonce,
            active_started_before,
            None,
            persistence,
        )
        .await
    }

    pub async fn finish_turn_if_matches_episode_and_actor_started_before(
        &self,
        expected_user_message_id: MessageId,
        expected_turn_nonce: Option<String>,
        active_started_before: Instant,
        expected_actor: Option<Arc<CancelToken>>,
        persistence: QueuePersistenceContext,
    ) -> FinishTurnResult {
        self.request_finish_if_matches(FinishIfMatches {
            expected_actor,
            expected_user_message_id,
            active_started_before: Some(active_started_before),
            turn_nonce_guard: TurnNonceGuard::exact(expected_turn_nonce),
            preserve_queue: false,
            commit: None,
            persistence,
        })
        .await
    }

    /// #3016 — identity-guarded finish. Finalizes the active turn ONLY when
    /// the mailbox's current `active_user_message_id` matches
    /// `expected_user_message_id`; otherwise it is a no-op that returns
    /// `removed_token = None` (so the caller's counter decrement is skipped)
    /// and leaves the possibly-newer live turn untouched.
    pub async fn finish_turn_if_matches(
        &self,
        expected_user_message_id: MessageId,
        persistence: QueuePersistenceContext,
    ) -> FinishTurnResult {
        self.request_finish_if_matches(FinishIfMatches {
            expected_actor: None,
            expected_user_message_id,
            active_started_before: None,
            turn_nonce_guard: TurnNonceGuard::Ignore,
            preserve_queue: false,
            commit: None,
            persistence,
        })
        .await
    }

    /// Identity + monotonic-start guarded finish (nonce-agnostic base predicate).
    /// A fresh same-id turn that starts after `active_started_before` must survive
    /// as a no-op. Production durable-repair now goes through the episode-guarded
    /// `finish_turn_if_matches_episode_started_before` (#4595); this nonce-agnostic
    /// entry is retained only to exercise the shared `FinishTurnIfMatches` handler's
    /// start-cutoff branch in tests.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn finish_turn_if_matches_started_before(
        &self,
        expected_user_message_id: MessageId,
        active_started_before: Instant,
        persistence: QueuePersistenceContext,
    ) -> FinishTurnResult {
        self.request_finish_if_matches(FinishIfMatches {
            expected_actor: None,
            expected_user_message_id,
            active_started_before: Some(active_started_before),
            turn_nonce_guard: TurnNonceGuard::Ignore,
            preserve_queue: false,
            commit: None,
            persistence,
        })
        .await
    }
}

/// One finish keyed to the expected episode (`FinishTurnIfMatches`).
pub(super) struct FinishIfMatches {
    pub(super) expected_actor: Option<Arc<CancelToken>>,
    pub(super) preserve_queue: bool,
    pub(super) commit: Option<ReleaseCommit>,
    pub(super) expected_user_message_id: MessageId,
    pub(super) active_started_before: Option<Instant>,
    pub(super) turn_nonce_guard: TurnNonceGuard,
    pub(super) persistence: QueuePersistenceContext,
}

/// Finalizes the active turn only while it is the expected one; `before_release` runs only on
/// that match, before the token leaves, in this same actor step.
pub(super) fn finish_turn_if_matches(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    request: FinishIfMatches,
    before_release: Option<Box<dyn super::witnessed_release::ReleaseWithdrawal>>,
    reply: impl FnOnce(FinishTurnResult, Vec<ChannelId>),
) {
    let FinishIfMatches {
        expected_actor,
        preserve_queue,
        commit,
        expected_user_message_id,
        active_started_before,
        turn_nonce_guard,
        persistence,
    } = request;
    // A mismatch means the caller's turn already finalized and a newer one may own the mailbox:
    // take nothing, and report the live backlog as an idempotent second finish would.
    let matches = finish_turn_identity_matches(
        state,
        expected_user_message_id,
        &expected_actor,
        active_started_before,
        &turn_nonce_guard,
    );
    if !matches || (commit.is_some() && state.cancel_token.is_none()) {
        let has_pending =
            (state.intervention_queue.iter()).any(|item| item.mode == InterventionMode::Soft);
        let unchanged = FinishTurnResult {
            removed_token: None,
            has_pending,
            mailbox_online: true,
            queue_exit_events: Vec::new(),
            persistence_error: None,
        };
        reply(unchanged, Vec::new());
        return;
    }
    // Commit only after the actor owns the exact match. No other message can run before token removal.
    #[cfg(unix)]
    let preserve_v1 = preserve_queue || matches!(&commit, Some(ReleaseCommit::Native(_)));
    #[cfg(not(unix))]
    let preserve_v1 = preserve_queue;
    let allowed = match commit {
        #[cfg(unix)]
        Some(ReleaseCommit::Native(release)) => {
            let (claim, key, originals) = *release;
            if let Some(episode) = claim.episode().filter(|episode| {
                claim.step() == native_settlement::EffectStep::ReleaseLease
                    && claim.channel() == channel_id.get()
                    && claim.attempt().key == key.attempt.nonce
                    && key.identity.primary == expected_user_message_id.get()
                    && episode.user_message_id == expected_user_message_id.get()
                    && turn_nonce_guard.named_nonce() == Some(episode.turn_nonce.as_str())
            }) {
                state.queued_head.settle_native_release(
                    expected_user_message_id,
                    &episode.turn_nonce,
                    &claim.attempt().namespace,
                    &key,
                    &originals,
                )
            } else {
                Err("native lease release claim changed".into())
            }
        }
        Some(ReleaseCommit::HoldBound { apply, .. }) => {
            super::policy_close::permit_ordinary_release(state).and_then(|()| apply())
        }
        None => super::policy_close::permit_ordinary_release(state),
    };
    if let Err(error) = allowed {
        reply(
            FinishTurnResult {
                removed_token: None,
                has_pending: state
                    .intervention_queue
                    .iter()
                    .any(|i| i.mode == InterventionMode::Soft),
                mailbox_online: true,
                queue_exit_events: vec![],
                persistence_error: Some(error),
            },
            vec![],
        );
        return;
    }
    let withdrawn = before_release.map_or_else(Vec::new, |step| step.withdraw());
    state.last_persistence = Some(persistence.clone());
    let finished_user_message_id = state.active_user_message_id;
    let finished = finalize_turn_state(state, channel_id, Some(&persistence), preserve_v1);
    if finished.removed_token.is_some()
        && let Some(nonce) = turn_nonce_guard.named_nonce()
    {
        state
            .remint_fence
            .note_exact_release(expected_user_message_id, nonce);
    }
    reply(finished, withdrawn);
    if !preserve_queue && let Some(user_message_id) = finished_user_message_id {
        consume_pending_dispatch_marker_if_matches(
            state,
            channel_id,
            user_message_id,
            "finish_turn_if_matches",
        );
    }
    mark_turn_finished_signal_done(channel_id);
}

pub(super) fn finish_turn_identity_matches(
    state: &ChannelMailboxState,
    expected_user_message_id: MessageId,
    expected_actor: &Option<Arc<CancelToken>>,
    active_started_before: Option<Instant>,
    turn_nonce_guard: &TurnNonceGuard,
) -> bool {
    state
        .active_user_message_id
        .is_some_and(|active| active == expected_user_message_id)
        && expected_actor.as_ref().is_none_or(|expected| {
            state
                .cancel_token
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, expected))
        })
        && active_started_before.is_none_or(|started_before| {
            state
                .turn_started_instant
                .is_some_and(|started_at| started_at < started_before)
        })
        && turn_nonce_guard_matches(turn_nonce_guard, state.active_turn_nonce.as_deref())
}

pub(super) fn persist_queue_or_restore(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: &QueuePersistenceContext,
    previous_queue: Vec<Intervention>,
    operation: &str,
) -> Result<(), String> {
    match persist_queue(state, channel_id, persistence) {
        Ok(()) => Ok(()),
        Err(error) => {
            state.intervention_queue = previous_queue;
            log_queue_persistence_rollback(operation, channel_id, persistence, &error);
            Err(error)
        }
    }
}

/// Match an execution token; restoring the same nonce still creates a different Arc.
pub(super) fn matching_cancel_token(
    state: &ChannelMailboxState,
    expected: &Arc<CancelToken>,
) -> Option<Arc<CancelToken>> {
    state
        .cancel_token
        .clone()
        .filter(|token| Arc::ptr_eq(token, expected))
}

/// A finish keyed to a judged turn: its token, or `None` for a judged empty slot.
pub enum TokenFinish {
    /// The judged turn was the channel's and is finished.
    Finished(FinishTurnResult),
    /// No turn held the channel; the channel finish ran as it does with none.
    NoActiveTurn(FinishTurnResult),
    /// Another turn holds the channel; nothing was written.
    TokenMismatch { has_pending: bool },
    /// The actor did not answer.
    Unavailable,
    /// The runtime registers no actor for the channel.
    NoMailbox,
}

impl ChannelMailboxHandle {
    pub async fn finish_turn_if_token(
        &self,
        expected: Option<Arc<CancelToken>>,
        persistence: QueuePersistenceContext,
    ) -> TokenFinish {
        let request = |reply| ChannelMailboxMsg::FinishTurnIfToken {
            expected,
            persistence,
            reply,
        };
        self.request(request)
            .await
            .unwrap_or(TokenFinish::Unavailable)
    }
}

/// Finishes as `FinishTurn` does only while `expected` still keys the slot; a mismatch returns
/// before any write, so the successor's queue, latches and marker stay as they are.
pub(super) fn finish_turn_if_token(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    expected: Option<Arc<CancelToken>>,
    persistence: QueuePersistenceContext,
    reply: oneshot::Sender<TokenFinish>,
) {
    let same = match (&expected, &state.cancel_token) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(expected), Some(_)) => matching_cancel_token(state, expected).is_some(),
    };
    if !same {
        let queue = &state.intervention_queue;
        let has_pending = queue.iter().any(|item| item.mode == InterventionMode::Soft);
        let _ = reply.send(TokenFinish::TokenMismatch { has_pending });
        return;
    }
    if let Err(error) = super::policy_close::permit_ordinary_release(state) {
        tracing::warn!(%channel_id, %error, "native control retained its turn");
        let _ = reply.send(TokenFinish::Unavailable);
        return;
    }
    state.last_persistence = Some(persistence.clone());
    let finished_user_message_id = state.active_user_message_id;
    let finished = finalize_turn_state(state, channel_id, Some(&persistence), false);
    let _ = reply.send(match finished.removed_token {
        Some(_) => TokenFinish::Finished(finished),
        None => TokenFinish::NoActiveTurn(finished),
    });
    if let Some(user_message_id) = finished_user_message_id {
        let reason = "finish_turn_if_token";
        consume_pending_dispatch_marker_if_matches(state, channel_id, user_message_id, reason);
    }
    mark_turn_finished_signal_done(channel_id);
}

impl ChannelMailboxState {
    pub(super) fn snapshot(&self) -> ChannelMailboxSnapshot {
        ChannelMailboxSnapshot {
            cancel_token: self.cancel_token.clone(),
            active_request_owner: self.active_request_owner,
            active_user_message_id: self.active_user_message_id,
            active_turn_nonce: self.active_turn_nonce.clone(),
            active_turn_kind: self.active_turn_kind,
            intervention_queue: self.intervention_queue.clone(),
            v2_queue: self.v2_queue(),
            pending_user_dispatch: self.pending_user_dispatch,
            pending_user_dispatch_source_ids: self.pending_user_dispatch_source_ids.clone(),
            active_absorbed_source_ids: self.active_absorbed_source_ids.clone(),
            clear_takes_injection_reservation: super::injected_inputs::clear_discards_reservation(
                self,
                &super::clear_channel::running_turn_ids(
                    self.active_user_message_id,
                    &self.active_absorbed_source_ids,
                ),
            ),
            claim_observation: self.claim_log.observation(),
            pending_user_dispatch_since: self.pending_user_dispatch_since,
            pending_user_dispatch_lease_held_by_caller: self
                .pending_user_dispatch_lease
                .as_ref()
                .is_some_and(|lease| Arc::strong_count(lease) > 1),
            recently_valve_cleared_dispatch: self.recently_valve_cleared_dispatch,
            recovery_started_at: self.recovery_started_at,
            turn_started_at: self.turn_started_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use poise::serenity_prelude::{ChannelId, UserId};

    use super::*;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, Intervention, InterventionMode,
    };

    use std::sync::atomic::Ordering::Relaxed;

    struct CancelOwnerFixture {
        old: Arc<CancelToken>,
        current: Arc<CancelToken>,
        handle: ChannelMailboxHandle,
    }

    async fn cancel_owner_successor(case: u64, nonce: Option<&str>) -> CancelOwnerFixture {
        let channel = ChannelId::new(9_000_000_505_601_000 + case);
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(channel);
        let token = || {
            Arc::new(CancelToken::from_persisted_turn_nonce(
                nonce.map(str::to_owned),
            ))
        };
        let old = token();
        assert!(
            handle
                .try_start_turn(old.clone(), UserId::new(51), MessageId::new(51))
                .await
        );
        let captured = handle.cancel_token().await.unwrap().unwrap();
        assert!(Arc::ptr_eq(&captured, &old));
        old.cancelled.store(true, Relaxed);
        assert!(Arc::ptr_eq(
            &handle.finish_cancelled_turn().await.removed_token.unwrap(),
            &old
        ));
        let current = token();
        assert!(!Arc::ptr_eq(&captured, &current));
        assert!(
            handle
                .try_start_turn(current.clone(), UserId::new(51), MessageId::new(51))
                .await
        );
        CancelOwnerFixture {
            old: captured,
            current,
            handle,
        }
    }

    #[tokio::test]
    async fn stale_cancel_cannot_target_same_nonce_successor() {
        for (case, reasoned) in [(6, false), (7, true)] {
            let f = cancel_owner_successor(case, Some("same-episode")).await;
            let cancel = async |token| {
                if reasoned {
                    f.handle
                        .cancel_active_turn_if_current_with_reason(token, "5056 test".to_owned())
                        .await
                } else {
                    f.handle.cancel_current_without_reason_for_test(token).await
                }
            };
            let stale = cancel(f.old.clone()).await;
            assert!(stale.token.is_none());
            assert!(!f.current.cancelled.load(Relaxed));
            let current = cancel(f.current.clone()).await;
            assert!(Arc::ptr_eq(&current.token.unwrap(), &f.current));
            assert!(f.current.cancelled.load(Relaxed));
            assert_eq!(
                f.current.cancel_source().as_deref(),
                reasoned.then_some("5056 test")
            );
        }
    }

    fn persistence(label: &str) -> QueuePersistenceContext {
        QueuePersistenceContext::new(&ProviderKind::Claude, label, None)
    }

    #[tokio::test]
    async fn conditional_finishes_report_a_closed_mailbox() {
        let (sender, receiver) = mpsc::unbounded_channel();
        drop(receiver);
        let handle = ChannelMailboxHandle {
            sender,
            recovery_done: Arc::new(RecoveryDoneSignal::new()),
        };
        let id = MessageId::new(51);
        for result in [
            handle
                .finish_turn_if_matches(id, persistence("plain"))
                .await,
            handle
                .finish_turn_if_matches_started_before(id, Instant::now(), persistence("cutoff"))
                .await,
        ] {
            assert!(result.removed_token.is_none());
            assert!(!result.has_pending);
            assert!(!result.mailbox_online);
            assert!(result.queue_exit_events.is_empty());
            assert!(result.persistence_error.is_none());
        }
    }

    fn pending_intervention(message_id: u64) -> Intervention {
        Intervention {
            author_id: UserId::new(99),
            author_is_bot: false,
            message_id: MessageId::new(message_id),
            queued_generation: crate::services::discord::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(message_id)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: "queued successor work".to_string(),
            mode: InterventionMode::Soft,
            created_at: Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        }
    }

    #[tokio::test]
    async fn stale_episode_cannot_release_pre_cutoff_same_id_successor() {
        let tmp = tempfile::tempdir().expect("isolated persistence root");
        let _root_guard = crate::config::set_agentdesk_root_for_test(tmp.path());
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(4_595_001));
        let user_msg_id = MessageId::new(9_595);
        let stale_token = Arc::new(CancelToken::new());
        let stale_nonce = stale_token.turn_nonce().map(str::to_owned);

        assert!(
            handle
                .try_start_turn(stale_token, UserId::new(7), user_msg_id)
                .await
        );
        let released = handle.finish_turn(persistence("episode-a-release")).await;
        assert!(released.removed_token.is_some());

        let successor_token = Arc::new(CancelToken::new());
        assert!(
            handle
                .try_start_turn(successor_token.clone(), UserId::new(8), user_msg_id)
                .await
        );
        handle
            .replace_queue(
                vec![pending_intervention(9_596)],
                persistence("successor-queue"),
            )
            .await;
        let sweep_started_before = Instant::now();
        let stale_cleanup = handle
            .finish_turn_if_matches_episode_started_before(
                user_msg_id,
                stale_nonce,
                sweep_started_before,
                persistence("stale-episode-a-cleanup"),
            )
            .await;

        assert!(stale_cleanup.removed_token.is_none());
        let snapshot = handle.snapshot().await;
        assert_eq!(snapshot.active_request_owner, Some(UserId::new(8)));
        assert_eq!(snapshot.active_user_message_id, Some(user_msg_id));
        assert_eq!(
            snapshot.active_turn_nonce.as_deref(),
            successor_token.turn_nonce()
        );
        assert!(
            snapshot
                .cancel_token
                .as_ref()
                .is_some_and(|token| Arc::ptr_eq(token, &successor_token))
        );
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert_eq!(
            snapshot.intervention_queue[0].message_id,
            MessageId::new(9_596)
        );

        let matching_cleanup = handle
            .finish_turn_if_matches_episode_started_before(
                user_msg_id,
                successor_token.turn_nonce().map(str::to_owned),
                sweep_started_before,
                persistence("matching-episode-b-cleanup"),
            )
            .await;
        assert!(matching_cleanup.removed_token.is_some());
    }
}

pub(super) fn finish_cancelled(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    reply: oneshot::Sender<FinishTurnResult>,
) {
    let should_finish = state
        .cancel_token
        .as_ref()
        .is_some_and(|token| token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
    if should_finish && let Err(error) = super::policy_close::permit_ordinary_release(state) {
        let _ = reply.send(FinishTurnResult {
            removed_token: None,
            has_pending: false,
            mailbox_online: true,
            queue_exit_events: vec![],
            persistence_error: Some(error),
        });
        return;
    }
    if should_finish {
        let persistence = state.last_persistence.clone();
        let _ = reply.send(finalize_turn_state(
            state,
            channel_id,
            persistence.as_ref(),
            false,
        ));
        mark_turn_finished_signal_done(channel_id);
    } else {
        let _ = reply.send(FinishTurnResult {
            removed_token: None,
            has_pending: state
                .intervention_queue
                .iter()
                .any(|item| item.mode == InterventionMode::Soft),
            mailbox_online: true,
            queue_exit_events: Vec::new(),
            persistence_error: None,
        });
    }
}
