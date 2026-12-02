use super::*;

fn tui_direct_bridge_uncommitted_delivery_error(
    provider: &ProviderKind,
    channel_id: ChannelId,
    user_msg_id: MessageId,
    current_msg_id: MessageId,
) -> Option<String> {
    let state = super::super::inflight::load_inflight_state(provider, channel_id.get())?;
    if state.user_msg_id != user_msg_id.get() || state.current_msg_id != current_msg_id.get() {
        return None;
    }
    if state.terminal_delivery_committed {
        return None;
    }
    if !state.full_response.trim().is_empty()
        && state.response_sent_offset >= state.full_response.len()
    {
        return None;
    }

    Some(format!(
        "TUI-direct bridge finished without committed terminal delivery for provider {} channel {} user_msg_id {} current_msg_id {}",
        provider.as_str(),
        channel_id.get(),
        user_msg_id.get(),
        current_msg_id.get()
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ensure_tui_direct_bridge_delivery_committed(
    provider: &ProviderKind,
    channel_id: ChannelId,
    user_msg_id: MessageId,
    current_msg_id: MessageId,
    tmux_session_name: &str,
    lease: &ExternalInputRelayLease,
    prompt_anchor_message_id: Option<u64>,
    streamed: bool,
) -> Result<(), String> {
    let Some(error) = tui_direct_bridge_uncommitted_delivery_error(
        provider,
        channel_id,
        user_msg_id,
        current_msg_id,
    ) else {
        return Ok(());
    };

    if streamed {
        tracing::warn!(
            channel_id = channel_id.get(),
            tmux_session_name = %tmux_session_name,
            provider = %provider.as_str(),
            turn_id = lease.turn_id.as_deref().unwrap_or(""),
            session_key = lease.session_key.as_deref().unwrap_or(""),
            relay_owner = lease.relay_owner.as_str(),
            runtime_kind = lease.runtime_kind.map(|kind| kind.as_str()).unwrap_or("unknown"),
            current_msg_id = current_msg_id.get(),
            prompt_anchor_message_id,
            error = %error,
            "TUI-direct bridge adapter finished without committed streamed response relay"
        );
    } else {
        tracing::warn!(
            channel_id = channel_id.get(),
            tmux_session_name = %tmux_session_name,
            provider = %provider.as_str(),
            turn_id = lease.turn_id.as_deref().unwrap_or(""),
            session_key = lease.session_key.as_deref().unwrap_or(""),
            relay_owner = lease.relay_owner.as_str(),
            runtime_kind = lease.runtime_kind.map(|kind| kind.as_str()).unwrap_or("unknown"),
            current_msg_id = current_msg_id.get(),
            prompt_anchor_message_id,
            error = %error,
            "TUI-direct bridge adapter finished without committed response relay"
        );
    }
    Err(error)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn tui_direct_bridge_completion_rejects_uncommitted_matching_inflight() {
        use crate::services::discord::gateway::HeadlessGateway;
        use crate::services::discord::turn_bridge::BridgeCompletionSignal;
        use crate::services::tui_prompt_dedupe::{
            prompt_anchor_for_response, record_prompt_anchor,
        };

        let temp = tempfile::tempdir().expect("temp runtime root");
        let _root = crate::config::set_agentdesk_root_for_test(temp.path());
        // Match s3_completion_fixture's environment -> dedupe lock order. Keep
        // both guards across block_on so other tests cannot reset this anchor.
        let _dedupe_guard = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let provider = ProviderKind::Codex;
        let channel_id = ChannelId::new(88_001);
        let user_msg_id = MessageId::new(88_002);
        let current_msg_id = MessageId::new(88_003);
        let mut lease = ExternalInputRelayLease::unassigned(Some(channel_id.get()));
        lease.relay_owner = ExternalInputRelayOwner::BridgeAdapter;
        let output_path = temp.path().join("out.jsonl");
        let state = super::super::build_tui_direct_bridge_inflight_state(
            provider.clone(),
            channel_id,
            user_msg_id,
            current_msg_id,
            "prompt",
            "AgentDesk-codex-test",
            output_path.as_path(),
            0,
            &lease,
        );
        super::super::super::inflight::save_inflight_state(&state).expect("save inflight");

        let error = tui_direct_bridge_uncommitted_delivery_error(
            &provider,
            channel_id,
            user_msg_id,
            current_msg_id,
        )
        .expect("matching uncommitted inflight must be an error");
        assert!(error.contains("without committed terminal delivery"));

        let mut fallback_delivered = state.clone();
        fallback_delivered.full_response = "fallback already delivered".to_string();
        fallback_delivered.response_sent_offset = fallback_delivered.full_response.len();
        super::super::super::inflight::save_inflight_state(&fallback_delivered)
            .expect("save fallback-delivered inflight");
        assert!(
            tui_direct_bridge_uncommitted_delivery_error(
                &provider,
                channel_id,
                user_msg_id,
                current_msg_id,
            )
            .is_none(),
            "fallback delivery that advanced response_sent_offset must not be retried"
        );

        let mut committed = fallback_delivered;
        committed.terminal_delivery_committed = true;
        super::super::super::inflight::save_inflight_state(&committed)
            .expect("save committed inflight");
        assert!(
            tui_direct_bridge_uncommitted_delivery_error(
                &provider,
                channel_id,
                user_msg_id,
                current_msg_id,
            )
            .is_none(),
            "committed terminal delivery must not be reported as placeholder-only failure"
        );

        // #5898: Finalized plus OUR uncommitted row must preserve the anchor.
        // Call the real completion adapter with real on-disk state and the
        // prompt-anchor store; a predicate-only check cannot catch X6 (clear
        // the anchor before the delivery check). No Discord transport is used.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("completion fixture runtime");
        let tmux = "AgentDesk-codex-test";
        let root =
            super::super::super::inflight::inflight_runtime_root().expect("test inflight root");
        let path =
            super::super::super::inflight::inflight_state_path(&root, &provider, channel_id.get());
        let delivered = "fallback already delivered";
        for streamed in [false, true] {
            for (label, body, sent, terminal_committed, accepted) in [
                ("empty uncommitted", "", 0, false, false),
                (
                    "partly delivered UTF-8",
                    "배달된 접두사\n미배달 본문",
                    "배달된 접두사\n".len(),
                    false,
                    false,
                ),
                (
                    "fallback delivered",
                    delivered,
                    delivered.len(),
                    false,
                    true,
                ),
                ("committed fallback", delivered, delivered.len(), true, true),
                ("committed empty", "", 0, true, true),
            ] {
                // Each case is an independent initial state, not a rewind of
                // the preceding turn's durable delivery progress. Reset only
                // this test-owned row; keep production monotonicity checks.
                std::fs::remove_file(&path).expect("reset independent completion fixture");
                let mut row = state.clone();
                row.full_response = body.to_string();
                row.response_sent_offset = sent;
                row.terminal_delivery_committed = terminal_committed;
                super::super::super::inflight::save_inflight_state(&row)
                    .expect("save matching inflight");
                let before = std::fs::read(&path).expect("read seeded inflight");
                record_prompt_anchor(provider.as_str(), tmux, channel_id.get(), user_msg_id.get());
                let anchor = prompt_anchor_for_response(provider.as_str(), tmux, channel_id.get())
                    .expect("premise: a real prompt anchor exists before completion");
                let result = runtime.block_on(
                    super::super::claude_idle_bridge::finish_idle_bridge_completion(
                        Ok(Ok(BridgeCompletionSignal::Finalized)),
                        &HeadlessGateway,
                        &provider,
                        (channel_id, user_msg_id, current_msg_id),
                        None,
                        (tmux, &lease, Some(anchor)),
                        streamed,
                    ),
                );
                assert_eq!(result.is_ok(), accepted, "{label}, streamed={streamed}");
                if let Err(error) = result {
                    assert!(error.contains("without committed terminal delivery"));
                }
                assert_eq!(
                    prompt_anchor_for_response(provider.as_str(), tmux, channel_id.get()),
                    if accepted { None } else { Some(anchor) },
                    "{label}: clear only after delivery validation; streamed={streamed}"
                );
                assert_eq!(
                    std::fs::read(&path).expect("read inflight after completion"),
                    before,
                    "{label}: completion must not mutate the durable delivery evidence"
                );
            }
        }
    }

    /// Delivery evidence belongs to the durable row for this turn (#5464, #5844).
    #[test]
    fn missing_durable_row_is_contracted_as_no_evidence_not_failure() {
        let temp = tempfile::tempdir().expect("temp runtime root");
        let _root = crate::config::set_agentdesk_root_for_test(temp.path());

        let provider = ProviderKind::Codex;
        let channel_id = ChannelId::new(88_201);
        let user_msg_id = MessageId::new(88_202);
        let current_msg_id = MessageId::new(88_203);
        let tmux = "AgentDesk-codex-s2-missing";
        let lease = ExternalInputRelayLease::unassigned(Some(channel_id.get()));
        let root = super::super::super::inflight::inflight_runtime_root()
            .expect("runtime root resolves under the test override");
        let path =
            super::super::super::inflight::inflight_state_path(&root, &provider, channel_id.get());

        // PREMISE (positive half): seed OUR row and prove the probe reaches this
        // root and testifies. Without it the `None` below is indistinguishable
        // from a probe that cannot resolve the runtime root at all.
        let state = super::super::build_tui_direct_bridge_inflight_state(
            provider.clone(),
            channel_id,
            user_msg_id,
            current_msg_id,
            "prompt",
            tmux,
            temp.path().join("out.jsonl").as_path(),
            0,
            &lease,
        );
        super::super::super::inflight::save_inflight_state(&state).expect("save inflight");
        assert!(
            tui_direct_bridge_uncommitted_delivery_error(
                &provider,
                channel_id,
                user_msg_id,
                current_msg_id,
            )
            .is_some(),
            "premise: with OUR uncommitted row present the probe must testify, \
             or the foreign and missing cases below prove nothing"
        );

        for (label, mismatched_user, mismatched_current) in [
            (
                "user_msg_id differs",
                MessageId::new(88_304),
                current_msg_id,
            ),
            (
                "current_msg_id differs",
                user_msg_id,
                MessageId::new(88_305),
            ),
            ("row is absent", user_msg_id, current_msg_id),
        ] {
            if mismatched_user == user_msg_id && mismatched_current == current_msg_id {
                std::fs::remove_file(&path).expect("remove the durable row");
                assert!(!path.exists());
            }
            assert!(
                tui_direct_bridge_uncommitted_delivery_error(
                    &provider,
                    channel_id,
                    mismatched_user,
                    mismatched_current,
                )
                .is_none(),
                "{label}: no delivery evidence for this turn"
            );
            assert_eq!(
                ensure_tui_direct_bridge_delivery_committed(
                    &provider,
                    channel_id,
                    mismatched_user,
                    mismatched_current,
                    tmux,
                    &lease,
                    None,
                    false,
                ),
                Ok(()),
                "{label}"
            );
        }
    }
}
