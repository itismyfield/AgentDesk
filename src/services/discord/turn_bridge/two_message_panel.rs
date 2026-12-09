//! #3805 P2 (PR-B): two-message status-panel SINK creation order.
//!
//! Under the default-OFF single-message path the bridge keeps one message per
//! turn (`AGENTDESK_SINGLE_MESSAGE_PANEL` footer) or swaps a separate status
//! panel ABOVE the answer (the legacy `status_panel_v2` separate path, panel
//! anchored at the original placeholder, answer swapped into a fresh message
//! BELOW it — see `single_message_footer::maybe_create_bridge_separate_status_panel_response`).
//!
//! When `placeholder.two_message_panel_enabled` (PR-A scaffolding) is ON the
//! layout is INVERTED: the answer message (`current_msg_id`) stays put — first,
//! highest — and the status panel is created as a NEW message BELOW it. Only the
//! panel handle (`status_message_id`) and the per-turn generation epoch
//! (`status_panel_generation`) change; the answer anchor, its committed offset,
//! and the bridge-created placeholder handle are all left untouched.
//!
//! Everything downstream (the live panel-refresh edits and the terminal
//! completion edit) already targets `status_message_id`, so this module only has
//! to reverse the CREATION order and open the generation epoch. The re-anchor
//! (rollover) and recovery/orphan sequences that lean on the generation guard
//! are later stages (PR-D/E); this module also exposes the pure generation
//! staleness predicate they build on.
//!
//! Isolation: the two-message logic lives here (a `turn_bridge/**`-uncapped
//! sibling) so the EXTREME `turn_bridge/mod.rs` giant and the 700-capped
//! `turn_bridge/status_panel.rs` stay lean. The parent's call sites are thin.

use super::*;
// Two-message panel creation is retired; the legacy panel path removal drops this gate.
pub(super) fn bridge_should_create_two_message_status_panel(
    _two_message_panel_enabled: bool,
    _single_message_panel_footer_mode: bool,
    _status_panel_msg_id: Option<MessageId>,
    _current_msg_id: MessageId,
) -> bool {
    false
}

/// Create the #3805 P2 status panel as a NEW message BELOW the answer.
///
/// Invariants (contrast with the OFF `maybe_create_bridge_separate_status_panel_response`
/// swap, which reassigns `current_msg_id` to the freshly sent message and makes
/// the ORIGINAL message the panel above):
/// - `current_msg_id` (the answer, sent first / higher) is NOT touched.
/// - `last_edit_text`, `current_msg_len`, `response_sent_offset`, `full_response`,
///   and the bridge-created placeholder handle are NOT touched — the answer
///   message keeps its content and orphan-cleanup identity.
/// - The new message carries the processing status block and becomes the panel;
///   `status_message_id` is set to it.
/// - `status_panel_generation` is bumped once to OPEN this turn's panel epoch and
///   mirrored back to the caller-local so the terminal completion edit can prove
///   it against the on-disk epoch. The caller persists it via `save_inflight_state`.
///
/// This is pure msg-id / HTTP bookkeeping — it never tears down the
/// per-channel `StatusPanelState` (that would drop item4's `session_banner`
/// exactly-once claim), so the top session banner is unaffected.
#[allow(clippy::too_many_arguments)]
pub(super) async fn create_bridge_two_message_status_panel_below_answer<G: TurnGateway + ?Sized>(
    gateway: &G,
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    initial_indicator: &str,
    current_msg_id: MessageId,
    status_panel_msg_id: &mut Option<MessageId>,
    inflight_state: &mut InflightTurnState,
    status_panel_generation: &mut u64,
    status_panel_dirty: &mut bool,
) {
    let prior_binding = crate::services::discord::status_panel_singleton_store::load(
        provider,
        &shared.token_hash,
        channel_id.get(),
    );
    let panel_block = super::formatting::build_processing_status_block(initial_indicator);
    match gateway.send_message(channel_id, &panel_block).await {
        Ok(panel_msg_id) => {
            let next_generation = inflight_state
                .status_panel_generation
                .max(
                    prior_binding
                        .map(|binding| binding.generation)
                        .unwrap_or_default(),
                )
                .saturating_add(1);
            let identity = crate::services::discord::inflight::InflightTurnIdentity::from_state(
                inflight_state,
            );
            crate::services::discord::status_panel_orphan_store::enqueue_pending_bind(
                provider,
                &shared.token_hash,
                channel_id.get(),
                panel_msg_id.get(),
                Some(identity.clone()),
            );
            let bind_outcome = crate::services::discord::inflight::bind_status_panel(
                provider,
                channel_id.get(),
                panel_msg_id.get(),
                &crate::services::discord::inflight::StatusPanelBindGuard {
                    require_identity: Some(identity.clone()),
                    skip_if_panel_already_set: true,
                    bump_status_panel_generation: true,
                    ..Default::default()
                },
            );
            let bound_generation = match bind_outcome {
                crate::services::discord::inflight::StatusPanelBindOutcome::Bound {
                    status_panel_generation,
                } => status_panel_generation,
                crate::services::discord::inflight::StatusPanelBindOutcome::AlreadyBound => {
                    crate::services::discord::inflight::load_inflight_state(
                        provider,
                        channel_id.get(),
                    )
                    .filter(|state| state.status_message_id == Some(panel_msg_id.get()))
                    .map(|state| state.status_panel_generation)
                    .unwrap_or(inflight_state.status_panel_generation)
                }
                _ => {
                    if gateway
                        .delete_message(channel_id, panel_msg_id)
                        .await
                        .is_ok()
                    {
                        crate::services::discord::status_panel_orphan_store::remove(
                            provider,
                            &shared.token_hash,
                            channel_id.get(),
                            panel_msg_id.get(),
                        );
                    } else {
                        crate::services::discord::status_panel_orphan_store::enqueue(
                            provider,
                            &shared.token_hash,
                            channel_id.get(),
                            panel_msg_id.get(),
                        );
                    }
                    tracing::warn!(
                        "[turn_bridge] #4860 discarded unowned singleton status panel {} in channel {}: {:?}",
                        panel_msg_id,
                        channel_id,
                        bind_outcome
                    );
                    *status_panel_dirty = false;
                    return;
                }
            };
            let next_generation = next_generation.max(bound_generation);
            let singleton =
                match crate::services::discord::status_panel_singleton_store::bind_if_owned(
                    provider,
                    &shared.token_hash,
                    channel_id.get(),
                    panel_msg_id.get(),
                    Some(next_generation),
                ) {
                    Ok(binding) => binding,
                    Err(error) => {
                        tracing::warn!(
                            "[turn_bridge] #4860 failed to persist singleton panel {} in channel {}: {}",
                            panel_msg_id,
                            channel_id,
                            error
                        );
                        *status_panel_dirty = false;
                        return;
                    }
                };
            if crate::services::discord::status_panel_orphan_store::remove_pending_bind_if_owned(
                provider,
                &shared.token_hash,
                channel_id.get(),
                panel_msg_id.get(),
                &identity,
            ) == crate::services::discord::status_panel_orphan_store::PendingBindOwnedRemovalOutcome::OwnershipMismatch
            {
                if gateway
                    .delete_message(channel_id, panel_msg_id)
                    .await
                    .is_err()
                {
                    crate::services::discord::status_panel_orphan_store::enqueue(
                        provider,
                        &shared.token_hash,
                        channel_id.get(),
                        panel_msg_id.get(),
                    );
                }
                *status_panel_dirty = false;
                return;
            }
            let next_generation = singleton.generation;
            if let Some(old_panel_id) = prior_binding
                .map(|binding| MessageId::new(binding.panel_message_id))
                .filter(|old_panel_id| *old_panel_id != panel_msg_id)
                && gateway
                    .delete_message(channel_id, old_panel_id)
                    .await
                    .is_err()
            {
                crate::services::discord::status_panel_orphan_store::enqueue(
                    provider,
                    &shared.token_hash,
                    channel_id.get(),
                    old_panel_id.get(),
                );
            }
            *status_panel_msg_id = Some(panel_msg_id);
            inflight_state.status_message_id = Some(panel_msg_id.get());
            inflight_state.current_msg_id = current_msg_id.get();
            inflight_state.status_panel_generation = next_generation;
            *status_panel_generation = next_generation;
        }
        Err(error) => {
            tracing::warn!(
                "[turn_bridge] #3805 P2 failed to create two-message status panel below answer in channel {}: {}",
                channel_id,
                error
            );
            *status_panel_dirty = false;
        }
    }
}

/// #3805 P2 generation guard (pure): is a status edit/completion tagged with
/// `this_turn_generation` superseded by a newer panel epoch on disk?
///
/// Ownership-scoped: only the panel THIS turn actually owns on disk
/// (`panel_owned_on_disk`) can supersede it, so an unrelated turn's epoch never
/// suppresses this completion. Inert on the default-OFF path where every
/// generation is `0` (`0 > 0 == false`) — the completion edit fires exactly as
/// today. The later re-anchor/recovery stages (PR-D/E) bump the epoch mid-turn
/// so a stale in-flight edit for the OLD generation is skipped here.
///
/// #3805 P2 (PR-C): visible to the whole `discord` module so the tmux WATCHER
/// completion guard reuses this exact predicate — the sink and watcher must
/// share ONE generation staleness rule (parity), not two divergent copies.
pub(in crate::services::discord) fn two_message_status_edit_generation_is_stale(
    this_turn_generation: u64,
    panel_owned_on_disk: bool,
    on_disk_generation: u64,
) -> bool {
    panel_owned_on_disk && on_disk_generation > this_turn_generation
}

/// Shared by the sink and watcher rollovers; re-anchoring is retired with the two-message panel.
pub(in crate::services::discord) fn two_message_should_reanchor_panel_on_rollover(
    _two_message_panel_enabled: bool,
    _status_panel_present: bool,
) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::formatting::ReplaceLongMessageOutcome;
    use crate::services::discord::gateway::GatewayFuture;
    use std::sync::Mutex;
    fn isolate_agentdesk_runtime_root() -> crate::config::TestRuntimeRootGuard {
        crate::config::TestRuntimeRootGuard::new()
    }

    #[test]
    fn runtime_root_guard_teardown_preserves_present_root() {
        crate::config::test_env::teardown_probe::assert_isolated(
            concat!(
                module_path!(),
                "::runtime_root_guard_teardown_preserves_present_root"
            ),
            isolate_agentdesk_runtime_root,
            true,
        );
    }

    #[test]
    fn runtime_root_guard_teardown_preserves_absent_root() {
        crate::config::test_env::teardown_probe::assert_isolated(
            concat!(
                module_path!(),
                "::runtime_root_guard_teardown_preserves_absent_root"
            ),
            isolate_agentdesk_runtime_root,
            false,
        );
    }

    fn test_inflight(current_msg_id: u64) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Claude,
            777,
            None,
            1,
            7_000_001,
            current_msg_id,
            "hello".to_string(),
            None,
            None,
            None,
            None,
            0,
        )
    }

    fn make_status_panel_v2_shared_for_tests() -> Arc<SharedData> {
        let shared = super::super::make_shared_data_for_tests();
        shared
    }

    #[derive(Default)]
    struct SendTrackingGateway {
        sent: Arc<Mutex<Vec<String>>>,
        deleted: Arc<Mutex<Vec<u64>>>,
        send_id: u64,
        fail_send: bool,
    }

    impl SendTrackingGateway {
        fn returning(send_id: u64) -> Self {
            Self {
                send_id,
                ..Self::default()
            }
        }

        fn failing() -> Self {
            Self {
                fail_send: true,
                ..Self::default()
            }
        }
    }

    impl TurnGateway for SendTrackingGateway {
        fn send_message<'a>(
            &'a self,
            _channel_id: ChannelId,
            content: &'a str,
        ) -> GatewayFuture<'a, Result<MessageId, String>> {
            let sent = self.sent.clone();
            let send_id = self.send_id;
            let fail_send = self.fail_send;
            Box::pin(async move {
                sent.lock().expect("sent lock").push(content.to_string());
                if fail_send {
                    Err("boom".to_string())
                } else {
                    Ok(MessageId::new(send_id))
                }
            })
        }

        fn edit_message<'a>(
            &'a self,
            _channel_id: ChannelId,
            _message_id: MessageId,
            _content: &'a str,
        ) -> GatewayFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn delete_message<'a>(
            &'a self,
            _channel_id: ChannelId,
            message_id: MessageId,
        ) -> GatewayFuture<'a, Result<(), String>> {
            let deleted = self.deleted.clone();
            Box::pin(async move {
                deleted.lock().expect("deleted lock").push(message_id.get());
                Ok(())
            })
        }

        fn replace_message_with_outcome<'a>(
            &'a self,
            _channel_id: ChannelId,
            _message_id: MessageId,
            _content: &'a str,
        ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
            Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
        }

        fn schedule_retry_with_history<'a>(
            &'a self,
            _channel_id: ChannelId,
            _user_message_id: MessageId,
            _user_text: &'a str,
        ) -> GatewayFuture<'a, ()> {
            Box::pin(async {})
        }

        fn dispatch_queued_turn<'a>(
            &'a self,
            _channel_id: ChannelId,
            _intervention: &'a super::super::Intervention,
            _request_owner_name: &'a str,
            _has_more_queued_turns: bool,
            _dispatch_lease: Option<
                std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>,
            >,
        ) -> GatewayFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn validate_live_routing<'a>(
            &'a self,
            _channel_id: ChannelId,
        ) -> GatewayFuture<'a, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn requester_mention(&self) -> Option<String> {
            None
        }

        fn can_chain_locally(&self) -> bool {
            true
        }

        fn bot_owner_provider(&self) -> Option<ProviderKind> {
            Some(ProviderKind::Claude)
        }
    }

    #[test]
    fn gate_rejects_synthetic_headless_answer_anchor() {
        // A synthetic-headless answer id is not a real Discord message, so there
        // is nothing to anchor a panel beneath — no two-message panel.
        let synthetic = MessageId::new(9_100_000_000_000_000_123);
        assert!(is_synthetic_headless_message_id(synthetic));
        assert!(!bridge_should_create_two_message_status_panel(
            true, false, None, synthetic,
        ));
    }

    #[tokio::test]
    async fn create_puts_panel_below_answer_and_opens_generation_epoch() {
        // The #3805 P2 ordering assertion: the ANSWER (`current_msg_id`) is sent
        // first and stays put; the panel is a NEW message created BELOW it. Only
        // the panel handle + generation epoch change.
        let _env = isolate_agentdesk_runtime_root();
        let answer = MessageId::new(10);
        let panel_id = 20;
        let gateway = SendTrackingGateway::returning(panel_id);
        let shared = make_status_panel_v2_shared_for_tests();
        let provider = ProviderKind::Claude;
        let mut inflight = test_inflight(answer.get());
        crate::services::discord::inflight::save_inflight_state(&inflight)
            .expect("persist creation owner");
        inflight.current_msg_len = 42;
        inflight.response_sent_offset = 7;
        inflight.full_response = "partial answer".to_string();
        let mut status_panel_msg_id: Option<MessageId> = None;
        let mut generation = inflight.status_panel_generation;
        let mut dirty = true;

        create_bridge_two_message_status_panel_below_answer(
            &gateway,
            shared.as_ref(),
            &provider,
            ChannelId::new(777),
            "⠸",
            answer,
            &mut status_panel_msg_id,
            &mut inflight,
            &mut generation,
            &mut dirty,
        )
        .await;

        // Panel is the NEW (below) message; the answer anchor is UNCHANGED.
        assert_eq!(status_panel_msg_id, Some(MessageId::new(panel_id)));
        assert_eq!(inflight.status_message_id, Some(panel_id));
        assert_eq!(inflight.current_msg_id, answer.get());
        // Answer content / offsets are untouched (not swapped like the OFF path).
        assert_eq!(inflight.current_msg_len, 42);
        assert_eq!(inflight.response_sent_offset, 7);
        assert_eq!(inflight.full_response, "partial answer");
        // Generation epoch opened (0 → 1) and mirrored back to the caller-local.
        assert_eq!(inflight.status_panel_generation, 1);
        assert_eq!(generation, 1);
        assert!(
            dirty,
            "a successful create must keep the panel dirty for edits"
        );
        let durable = crate::services::discord::status_panel_singleton_store::load(
            &provider,
            &shared.token_hash,
            777,
        )
        .expect("singleton binding must survive after this turn's inflight clears");
        assert_eq!(durable.panel_message_id, panel_id);
        assert_eq!(durable.generation, 1);
        // Exactly one message was sent — the panel, carrying the status block.
        let sent = gateway.sent.lock().expect("sent lock");
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains('⠸'));
    }

    /// #4860 (b): a NEW turn's create is the singleton re-anchor — the previous
    /// turn's completed panel (recorded in the durable singleton store) is
    /// retired AFTER the new binding is persisted, leaving exactly ONE panel.
    #[tokio::test]
    async fn create_on_new_turn_retires_prior_singleton_panel() {
        let _env = isolate_agentdesk_runtime_root();
        let channel = ChannelId::new(777);
        let answer = MessageId::new(10);
        let prior_panel = 900u64;
        let panel_id = 20;
        let gateway = SendTrackingGateway::returning(panel_id);
        let shared = make_status_panel_v2_shared_for_tests();
        let provider = ProviderKind::Claude;
        // The PREVIOUS turn left its completed panel bound in the durable store.
        let mut prior_owner = test_inflight(answer.get());
        prior_owner.status_message_id = Some(prior_panel);
        prior_owner.status_panel_generation = 3;
        crate::services::discord::inflight::save_inflight_state(&prior_owner)
            .expect("persist prior singleton owner");
        crate::services::discord::status_panel_singleton_store::bind_if_owned(
            &provider,
            &shared.token_hash,
            channel.get(),
            prior_panel,
            None,
        )
        .expect("seed prior singleton binding");
        let mut inflight = test_inflight(answer.get());
        crate::services::discord::inflight::save_inflight_state(&inflight)
            .expect("persist creation owner");
        let mut status_panel_msg_id: Option<MessageId> = None;
        let mut generation = inflight.status_panel_generation;
        let mut dirty = true;

        create_bridge_two_message_status_panel_below_answer(
            &gateway,
            shared.as_ref(),
            &provider,
            channel,
            "⠸",
            answer,
            &mut status_panel_msg_id,
            &mut inflight,
            &mut generation,
            &mut dirty,
        )
        .await;

        assert_eq!(status_panel_msg_id, Some(MessageId::new(panel_id)));
        // The prior completed panel was deleted; nothing else was.
        assert_eq!(
            *gateway.deleted.lock().expect("deleted lock"),
            vec![prior_panel],
            "the previous turn's completed singleton panel must be retired"
        );
        // Exactly one new panel was sent → exactly one panel remains live.
        assert_eq!(gateway.sent.lock().expect("sent lock").len(), 1);
        // The durable binding now points at the NEW panel with a generation
        // strictly above the prior binding's (monotonic across turns).
        let durable = crate::services::discord::status_panel_singleton_store::load(
            &provider,
            &shared.token_hash,
            channel.get(),
        )
        .expect("singleton binding after re-anchor");
        assert_eq!(durable.panel_message_id, panel_id);
        assert_eq!(durable.generation, 4);
        assert_eq!(generation, 4);
    }

    #[tokio::test]
    async fn create_failure_clears_dirty_and_leaves_answer_and_generation() {
        // A failed send must not bind a panel, must not bump the epoch, and must
        // clear the dirty flag so the loop does not keep retrying an edit against
        // a panel that was never created.
        let _env = isolate_agentdesk_runtime_root();
        let answer = MessageId::new(10);
        let gateway = SendTrackingGateway::failing();
        let shared = make_status_panel_v2_shared_for_tests();
        let provider = ProviderKind::Claude;
        let mut inflight = test_inflight(answer.get());
        let mut status_panel_msg_id: Option<MessageId> = None;
        let mut generation = inflight.status_panel_generation;
        let mut dirty = true;

        create_bridge_two_message_status_panel_below_answer(
            &gateway,
            shared.as_ref(),
            &provider,
            ChannelId::new(777),
            "⠸",
            answer,
            &mut status_panel_msg_id,
            &mut inflight,
            &mut generation,
            &mut dirty,
        )
        .await;

        assert_eq!(status_panel_msg_id, None);
        assert_eq!(inflight.status_message_id, None);
        assert_eq!(inflight.current_msg_id, answer.get());
        assert_eq!(inflight.status_panel_generation, 0);
        assert_eq!(generation, 0);
        assert!(!dirty, "a failed create must clear the dirty flag");
    }

    #[test]
    fn generation_guard_is_ownership_scoped_and_off_inert() {
        // Default-OFF / single-turn PR-B: this-turn generation equals the on-disk
        // epoch, so nothing is stale (0 == 0 and 1 == 1).
        assert!(!two_message_status_edit_generation_is_stale(0, true, 0));
        assert!(!two_message_status_edit_generation_is_stale(1, true, 1));
        // A newer on-disk epoch for the SAME (owned) panel supersedes the stale
        // edit — the re-anchor guard PR-D/E rely on.
        assert!(two_message_status_edit_generation_is_stale(1, true, 2));
        // Not owned on disk → never suppress, even if the epoch is higher (an
        // unrelated turn's epoch must not gate this completion).
        assert!(!two_message_status_edit_generation_is_stale(1, false, 9));
    }
}
