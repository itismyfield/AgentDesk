use super::super::turn_finalizer::{FinalizeContext, TurnKey};
#[cfg(test)]
use super::inflight::RelayOwnerKind;
use super::*;
use crate::services::discord::turn_context::BridgeCompletionSignal;

// Guard: ensure completion_tx fires even if the task panics or
// exits early, preventing the parent from hanging on completion_rx.
//
// #2448: also publish an explicit `InflightSignal::Completed`
// broadcast on drop so any per-turn relay tasks (currently the
// standby JSONL relay) can exit immediately instead of polling
// against a wall-clock deadline. The broadcast send is best-effort
// — if no subscriber is registered, `send` returns Err and we
// ignore it.
pub(in crate::services::discord) struct CompletionGuard {
    tx: Option<tokio::sync::oneshot::Sender<BridgeCompletionSignal>>,
    shared: Arc<SharedData>,
    turn_key: TurnKey,
    publish_completed_on_drop: bool,
    completion_signal: BridgeCompletionSignal,
}

impl CompletionGuard {
    pub(super) fn note_completion_signal(&mut self, signal: BridgeCompletionSignal) {
        self.completion_signal = signal;
    }

    pub(super) fn completion_signal(&self) -> BridgeCompletionSignal {
        self.completion_signal
    }

    pub(in crate::services::discord) fn note_terminal_projection_settled(&self, allow_queue: bool) {
        self.shared.turn_finalizer.note_terminal_projection_settled(
            self.turn_key,
            allow_queue,
            self.shared.clone(),
        );
    }

    pub(in crate::services::discord) fn note_terminal_disposition_settled(
        &self,
        allow_queue: bool,
    ) {
        self.shared
            .turn_finalizer
            .note_terminal_disposition_settled(self.turn_key, allow_queue, self.shared.clone());
    }

    /// Signals the bridge waiter without publishing a terminal event after
    /// durable authority moved to another relay. Publishing `Completed` here
    /// would stop the relay that just became authoritative for the same turn.
    pub(super) fn relinquish_bridge_authority(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(self.completion_signal);
        }
        self.publish_completed_on_drop = false;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::services::discord) fn for_completion_test(
        shared: Arc<SharedData>,
        channel_id: ChannelId,
        turn_id: u64,
    ) -> Self {
        let (tx, _rx) = tokio::sync::oneshot::channel();
        Self {
            tx: Some(tx),
            turn_key: TurnKey::new(channel_id, turn_id, shared.restart.current_generation),
            shared,
            publish_completed_on_drop: true,
            completion_signal: BridgeCompletionSignal::Unresolved,
        }
    }
}

impl Drop for CompletionGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(self.completion_signal);
        }
        if !self.publish_completed_on_drop {
            return;
        }
        self.note_terminal_projection_settled(true);
        self.note_terminal_disposition_settled(true);
        if self.completion_signal == BridgeCompletionSignal::Finalized {
            let _ = self.shared.inflight_signals.send(
                super::super::inflight::InflightSignal::Completed {
                    channel_id: self.turn_key.channel_id.get(),
                    turn_id: self.turn_key.user_msg_id,
                },
            );
        }
    }
}

// Guard: ensure inflight state file is cleaned up even if the task
// panics or exits early.  On the normal path we defuse the guard
// after the explicit clear_inflight_state() call.
//
// #3161 (codex P2): the Drop runs on ANY abnormal exit (panic / early
// return after the mailbox release but before the explicit defuse). A
// plain unconditional `clear_inflight_state` here is identity-blind and
// can delete a row this turn does NOT own — e.g. a NEWER turn already
// re-wrote the channel's inflight after this turn released the mailbox.
// Capture the complete episode at admission. A matching user id (including 0)
// is insufficient: retries and successor actors can share it. A changed pin
// preserves the durable row for its current owner or existing recovery.
pub(super) struct InflightCleanupGuard {
    pub(super) provider: Option<ProviderKind>,
    channel_id: u64,
    episode: super::super::inflight::InflightEpisodePin,
    token_hash: String,
    finalizer: Option<(Arc<SharedData>, TurnKey, Option<String>)>,
}

impl InflightCleanupGuard {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn for_completion_test(state: &InflightTurnState, token_hash: String) -> Self {
        Self {
            provider: state.provider_kind(),
            channel_id: state.channel_id,
            episode: super::super::inflight::InflightEpisodePin::from_state(state),
            token_hash,
            finalizer: None,
        }
    }

    /// Disarms abnormal-exit cleanup after the caller explicitly handled or
    /// deliberately preserved the durable row.
    pub(super) fn defuse(&mut self) {
        self.provider.take();
    }
}

pub(super) fn make_bridge_guards(
    bridge: &mut TurnBridgeContext,
    authoritative_state: &InflightTurnState,
    shared_owned: &Arc<SharedData>,
    provider: &ProviderKind,
) -> (CompletionGuard, InflightCleanupGuard) {
    let key = TurnKey::for_inflight(authoritative_state, shared_owned.restart.current_generation);
    shared_owned
        .turn_finalizer
        .register_start_with_completion_admission(
            key,
            provider.clone(),
            authoritative_state.effective_relay_owner_kind(),
            super::super::turn_finalizer::CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
            shared_owned,
        );
    let completion_guard = CompletionGuard {
        tx: bridge.completion_tx.take(),
        shared: shared_owned.clone(),
        turn_key: key,
        publish_completed_on_drop: true,
        completion_signal: BridgeCompletionSignal::Unresolved,
    };
    let inflight_guard = InflightCleanupGuard {
        provider: Some(provider.clone()),
        channel_id: key.channel_id.get(),
        episode: super::super::inflight::InflightEpisodePin::from_state(authoritative_state),
        token_hash: shared_owned.token_hash.clone(),
        finalizer: Some((
            shared_owned.clone(),
            key,
            authoritative_state.turn_nonce.clone(),
        )),
    };
    (completion_guard, inflight_guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn inflight_cleanup_guard_drop_submits_terminal_and_emits_queue_eligible() {
        use crate::services::discord::{
            self, inflight,
            turn_bridge::bridge_entry_persist::entry_abort_mailbox_tests::seed_context,
            turn_completion_events::{TurnCompletionEvent, subscribe_turn_completion_events},
            turn_finalizer::test_support::with_isolated_runtime_root,
        };
        use ::serenity::model::id::{MessageId, UserId};

        with_isolated_runtime_root(|| async {
            for (id_base, restart, replaced) in [
                (8_997_451, false, false),
                (8_997_481, true, false),
                (8_997_491, false, true),
            ] {
                let shared = discord::make_shared_data_for_tests_with_storage(None);
                let channel = ChannelId::new(id_base);
                let id = channel.get() + 1;
                let provider = ProviderKind::Codex;
                let token = Arc::new(crate::services::provider::CancelToken::new());
                assert!(
                    discord::mailbox_try_start_turn(
                        &shared,
                        channel,
                        token.clone(),
                        UserId::new(7),
                        MessageId::new(id),
                    )
                    .await
                );
                shared
                    .restart
                    .global_active
                    .store(1, std::sync::atomic::Ordering::Relaxed);
                let mut row = InflightTurnState::new(
                    provider.clone(),
                    channel.get(),
                    None,
                    7,
                    id,
                    0,
                    "held".into(),
                    None,
                    None,
                    None,
                    None,
                    0,
                );
                row.turn_nonce = token.turn_nonce().map(str::to_owned);
                if restart {
                    row.restart_mode =
                        Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
                }
                inflight::save_inflight_state(&row).unwrap();
                let row = inflight::load_inflight_state(&provider, channel.get()).unwrap();
                let mut captured = row.clone();
                if replaced {
                    captured.user_msg_id = id - 1;
                }
                let mut bridge = seed_context("", captured.clone());
                let mut events = subscribe_turn_completion_events(&shared);
                let (completion, cleanup) =
                    make_bridge_guards(&mut bridge, &captured, &shared, &provider);
                drop(cleanup);
                drop(completion);
                if restart || replaced {
                    tokio::time::advance(std::time::Duration::from_millis(500)).await;
                    assert!(inflight::load_inflight_state(&provider, channel.get()).is_some());
                    let held = shared.mailbox(channel).snapshot().await;
                    assert!(Arc::ptr_eq(held.cancel_token.as_ref().unwrap(), &token));
                    assert!(events.try_recv().is_err());
                    continue;
                }
                assert!(inflight::load_inflight_state(&provider, channel.get()).is_none());
                let eligible = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                    loop {
                        let event = events.recv().await.unwrap();
                        if event.queue_is_eligible() {
                            break event;
                        }
                    }
                })
                .await
                .expect("abnormal bridge exit stranded the queue");
                assert_eq!(eligible, TurnCompletionEvent::for_turn(channel, id));
                assert!(
                    shared
                        .mailbox(channel)
                        .snapshot()
                        .await
                        .cancel_token
                        .is_none()
                );
                assert_eq!(
                    shared
                        .restart
                        .global_active
                        .load(std::sync::atomic::Ordering::Relaxed),
                    0
                );
                while let Ok(event) = events.try_recv() {
                    assert!(!event.queue_is_eligible());
                }
            }
        })
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn completion_guard_drop_requires_confirmed_terminal_before_completed() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let mut signals = shared.inflight_signals.subscribe();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut guard =
            CompletionGuard::for_completion_test(shared.clone(), ChannelId::new(58_330_201), 201);
        guard.tx = Some(tx);

        drop(guard);
        assert_eq!(rx.try_recv(), Ok(BridgeCompletionSignal::Unresolved));
        assert!(signals.try_recv().is_err());

        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut guard =
            CompletionGuard::for_completion_test(shared, ChannelId::new(58_330_201), 201);
        guard.tx = Some(tx);
        guard.note_completion_signal(BridgeCompletionSignal::Finalized);
        drop(guard);
        assert_eq!(rx.try_recv(), Ok(BridgeCompletionSignal::Finalized));
        assert!(matches!(
            signals.try_recv(),
            Ok(super::super::super::inflight::InflightSignal::Completed {
                channel_id: 58_330_201,
                turn_id: 201,
            })
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn completion_guard_relinquish_preserves_delivery_disposition_without_completed() {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let mut signals = shared.inflight_signals.subscribe();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut guard =
            CompletionGuard::for_completion_test(shared.clone(), ChannelId::new(58_330_202), 202);
        guard.tx = Some(tx);

        guard.note_completion_signal(BridgeCompletionSignal::DeferredToCustody);
        guard.relinquish_bridge_authority();

        assert!(guard.tx.is_none());
        assert_eq!(rx.try_recv(), Ok(BridgeCompletionSignal::DeferredToCustody));
        assert!(matches!(
            signals.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        guard.relinquish_bridge_authority();
        drop(guard);
        assert!(matches!(
            signals.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn merged_id_zero_state_drives_guard_key_owner_and_cleanup_identity() {
        let mut merged = InflightTurnState::new(
            ProviderKind::Codex,
            42_590_701,
            Some("adk-4259-r7".to_string()),
            1,
            0,
            901,
            "synthetic prompt".to_string(),
            Some("merged-session".to_string()),
            Some("AgentDesk-r7-guard".to_string()),
            Some("/tmp/r7-guard.jsonl".to_string()),
            Some("/tmp/r7-guard.input".to_string()),
            512,
        );
        merged.injected_prompt_message_id = Some(77_071);
        merged.set_relay_owner_kind(RelayOwnerKind::Watcher);

        let key = TurnKey::for_inflight(&merged, 1);
        assert_eq!(key.channel_id, ChannelId::new(42_590_701));
        assert_eq!(key.user_msg_id, 77_071);
        assert_eq!(merged.effective_relay_owner_kind(), RelayOwnerKind::Watcher);
    }
}

pub(super) fn resolve_guard_owner_channel(
    shared_owned: &SharedData,
    bridge: &TurnBridgeContext,
) -> ChannelId {
    resolve_bridge_owner_channel(
        &shared_owned.tmux_watchers,
        bridge.inflight_state.tmux_session_name.as_deref(),
        bridge.channel_id,
    )
}

impl Drop for InflightCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref provider) = self.provider {
            // #3859: this Drop runs on ANY abnormal exit (panic /
            // early-return) while the turn may still own a live
            // "🔄 처리 중" placeholder. Route through the abandon-request
            // helper — identical ownership guards to the plain guarded
            // clear, but it durably records the placeholder for the
            // placeholder sweeper to finalize to "중단됨" BEFORE deleting
            // the row (which still frees the channel immediately).
            use super::super::inflight::GuardedClearOutcome::{Cleared, Missing};
            let outcome = super::super::inflight::request_inflight_abandon_for_captured_episode(
                provider,
                self.channel_id,
                &self.episode,
                &self.token_hash,
            );
            if matches!(outcome, Cleared | Missing)
                && let Some((shared, key, nonce)) = self.finalizer.take()
            {
                shared.turn_finalizer.submit_cancel_detached(
                    key,
                    provider.clone(),
                    FinalizeContext {
                        expected_idempotent_guard_miss: true,
                        ..FinalizeContext::watcher()
                    },
                    nonce,
                    shared.clone(),
                );
            }
        }
    }
}
