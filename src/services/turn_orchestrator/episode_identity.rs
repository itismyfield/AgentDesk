use std::time::Instant;

use crate::domain::ids::MessageId;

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

pub(super) enum ReleaseCommit {
    EndedMailbox(String),
    #[cfg(unix)]
    Native(
        Box<(
            native_settlement::EffectClaim,
            native_settlement::OriginalGroup,
        )>,
        bool,
    ),
}

impl ChannelMailboxState {
    pub(super) fn permit_ordinary_release(&self) -> Result<(), String> {
        #[cfg(unix)]
        if self
            .active_user_message_id
            .zip(self.active_turn_nonce.as_deref())
            .is_some_and(|(message, nonce)| {
                self.queued_head.holds_native_primary(message, nonce, None)
            })
        {
            return Err("native lease requires its committed release effect".into());
        }
        Ok(())
    }
}

impl ChannelMailboxHandle {
    async fn request_finish_if_matches(&self, request: FinishIfMatches) -> FinishTurnResult {
        self.request(|reply| ChannelMailboxMsg::FinishTurnIfMatches {
            request: Box::new(request),
            reply,
        })
        .await
        .unwrap_or_default()
    }

    #[cfg(unix)]
    pub async fn finish_native_primary(
        &self,
        claim: native_settlement::EffectClaim,
        original: native_settlement::OriginalGroup,
        pending_notice: bool,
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
            commit: Some(ReleaseCommit::Native(
                Box::new((claim, original)),
                pending_notice,
            )),
            persistence,
        };
        Some(self.request_finish_if_matches(request).await)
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
            commit: None,
            persistence,
        })
        .await
    }

    pub async fn finish_ended_mailbox(
        &self,
        actor: Arc<CancelToken>,
        message: MessageId,
        session: String,
        persistence: QueuePersistenceContext,
    ) -> FinishTurnResult {
        self.request_finish_if_matches(FinishIfMatches {
            turn_nonce_guard: TurnNonceGuard::exact(actor.turn_nonce().map(str::to_owned)),
            expected_actor: Some(actor),
            expected_user_message_id: message,
            active_started_before: None,
            commit: Some(ReleaseCommit::EndedMailbox(session)),
            persistence,
        })
        .await
    }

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
            commit: None,
            persistence,
        })
        .await
    }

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
            commit: None,
            persistence,
        })
        .await
    }
}

pub(super) struct FinishIfMatches {
    pub(super) expected_actor: Option<Arc<CancelToken>>,
    pub(super) commit: Option<ReleaseCommit>,
    pub(super) expected_user_message_id: MessageId,
    pub(super) active_started_before: Option<Instant>,
    pub(super) turn_nonce_guard: TurnNonceGuard,
    pub(super) persistence: QueuePersistenceContext,
}

pub(super) fn finish_turn_if_matches(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    request: FinishIfMatches,
    reply: oneshot::Sender<FinishTurnResult>,
) {
    let FinishIfMatches {
        expected_actor,
        commit,
        expected_user_message_id,
        active_started_before,
        turn_nonce_guard,
        persistence,
    } = request;
    let matches = finish_turn_identity_matches(
        state,
        expected_user_message_id,
        &expected_actor,
        active_started_before,
        &turn_nonce_guard,
    );
    if !matches || (commit.is_some() && state.cancel_token.is_none()) {
        let _ = reply.send(state.finish_status());
        return;
    }
    let allowed = match commit {
        Some(ReleaseCommit::EndedMailbox(session)) => {
            if state.active_turn_kind.is_background()
                || state.recovery_started_at.is_some()
                || state.v2_queue().is_some_and(|(n, held)| n != 0 || held)
                || state
                    .queued_head
                    .v2
                    .as_ref()
                    .is_some_and(|owner| owner.pending.is_some())
                || state
                    .cancel_token
                    .as_ref()
                    .and_then(|token| token.tmux_session_name())
                    != Some(session)
            {
                let _ = reply.send(state.finish_status());
                return;
            }
            state.permit_ordinary_release()
        }
        #[cfg(unix)]
        Some(ReleaseCommit::Native(release, pending_notice)) => {
            let (claim, (key, originals)) = *release;
            if let Some(episode) = claim.episode().filter(|episode| {
                claim.step() == native_settlement::EffectStep::ReleaseLease
                    && claim.channel() == channel_id.get()
                    && episode.user_message_id == expected_user_message_id.get()
                    && turn_nonce_guard.named_nonce() == Some(episode.turn_nonce.as_str())
            }) {
                state.queued_head.settle_native_release(
                    expected_user_message_id,
                    &episode.turn_nonce,
                    (&claim.attempt().namespace, &claim.attempt().key),
                    &key,
                    &originals,
                    pending_notice,
                )
            } else {
                Err("native lease release claim changed".into())
            }
        }
        None => state.permit_ordinary_release(),
    };
    if let Err(error) = allowed {
        let _ = reply.send(FinishTurnResult {
            persistence_error: Some(error),
            ..state.finish_status()
        });
        return;
    }
    state.last_persistence = Some(persistence.clone());
    let finished = finalize_turn_state(state, channel_id, Some(&persistence));
    if finished.removed_token.is_some()
        && let Some(nonce) = turn_nonce_guard.named_nonce()
    {
        state
            .remint_fence
            .note_exact_release(expected_user_message_id, nonce);
    }
    let _ = reply.send(finished);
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

pub(super) fn matching_cancel_token(
    state: &ChannelMailboxState,
    expected: &Arc<CancelToken>,
) -> Option<Arc<CancelToken>> {
    state
        .cancel_token
        .clone()
        .filter(|token| Arc::ptr_eq(token, expected))
}

pub enum TokenFinish {
    Finished(FinishTurnResult),
    NoActiveTurn(FinishTurnResult),
    TokenMismatch { has_pending: bool },
    Unavailable,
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
        let has_pending = state.finish_status().has_pending;
        let _ = reply.send(TokenFinish::TokenMismatch { has_pending });
        return;
    }
    if let Err(error) = state.permit_ordinary_release() {
        tracing::warn!(%channel_id, %error, "native control retained its turn");
        let _ = reply.send(TokenFinish::Unavailable);
        return;
    }
    state.last_persistence = Some(persistence.clone());
    let finished = finalize_turn_state(state, channel_id, Some(&persistence));
    let _ = reply.send(match finished.removed_token {
        Some(_) => TokenFinish::Finished(finished),
        None => TokenFinish::NoActiveTurn(finished),
    });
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
            v2_queue: self.v2_queue(),
            owed_setup_cleanup: self
                .queued_head
                .v2
                .as_ref()
                .is_some_and(|owner| owner.has_delivered_setup_notice()),
            queued_message: self.queued_head.v2.as_ref().is_some_and(|owner| {
                owner
                    .snapshot
                    .items
                    .iter()
                    .rev()
                    .take(owner.waiting())
                    .any(|item| item.is_message())
            }),
            v2_front: self.v2_front(),
            active_absorbed_source_ids: self.active_absorbed_source_ids.clone(),
            claim_observation: self.claim_log.observation(),
            recovery_started_at: self.recovery_started_at,
            turn_started_at: self.turn_started_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::domain::ids::{ChannelId, UserId};

    use super::*;
    use crate::domain::provider::ProviderKind;
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, Intervention};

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

    fn pending_intervention(message_id: u64) -> Intervention {
        Intervention {
            queued_generation: 1,
            source_message_queued_generations: Vec::new(),
            merge_consecutive: false,
            ..crate::services::turn_orchestrator::queued_head::root_test_support::human(
                message_id,
                99,
                "queued successor work",
            )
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
        let context = persistence("successor-queue");
        let channel = ChannelId::new(4_595_001);
        handle.v2_ensure_channel(&context, channel).await.unwrap();
        let item = pending_intervention(9_596);
        let original = pending_queue_persistence::pending_queue_item_from_intervention(
            &item,
            channel,
            None,
            std::time::SystemTime::now(),
            Instant::now(),
        );
        assert!(
            handle
                .v2_admit_ticket(original, "successor".into())
                .await
                .is_ok()
        );
        let sweep_started_before = Instant::now();
        let stale_cleanup = handle
            .finish_turn_if_matches_episode_and_actor_started_before(
                user_msg_id,
                stale_nonce,
                sweep_started_before,
                None,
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
        assert_eq!(snapshot.queue_depth(), 1);
        assert_eq!(
            handle
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].message_id))
                .await
                .unwrap(),
            9_596
        );

        let matching_cleanup = handle
            .finish_turn_if_matches_episode_and_actor_started_before(
                user_msg_id,
                successor_token.turn_nonce().map(str::to_owned),
                sweep_started_before,
                None,
                persistence("matching-episode-b-cleanup"),
            )
            .await;
        assert!(matching_cleanup.removed_token.is_some());
    }
}

pub(super) fn finish_turn(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    persistence: Option<QueuePersistenceContext>,
    reply: oneshot::Sender<FinishTurnResult>,
) {
    if persistence.is_none() && !state.active_cancelled() {
        let _ = reply.send(state.finish_status());
        return;
    }
    if let Err(error) = state.permit_ordinary_release() {
        let _ = reply.send(FinishTurnResult {
            mailbox_online: true,
            persistence_error: Some(error),
            ..Default::default()
        });
        return;
    }
    if let Some(context) = persistence {
        state.last_persistence = Some(context);
    }
    let persistence = state.last_persistence.clone();
    let _ = reply.send(finalize_turn_state(state, channel_id, persistence.as_ref()));
    mark_turn_finished_signal_done(channel_id);
}
