use super::*;

async fn interrupt_provider_cli_turn(
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    reason: &str,
) -> ProviderTurnInterruptOutcome {
    interrupt_on(&StopTarget::for_token(token), provider, token, reason, None).await
}

#[cfg(unix)]
#[test]
fn provider_interrupt_on_keeps_the_session_and_uses_only_the_planned_key() {
    use super::stop_host::tests::{Fixture, bound_token, run};
    use crate::services::session_host::TmuxHost;

    let fixture = Fixture::new();
    let name = "stop-fixture";
    let token = bound_token(&ProviderKind::Codex, name);
    run(async {
        let outcome = interrupt_provider_cli_turn(&ProviderKind::Codex, &token, "cancel").await;
        assert!(outcome.sent_keys, "{outcome:?}");
        assert!(TmuxHost.legacy_has_session_for_test(name));
        let calls = fixture.take_calls();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.starts_with("send-keys "))
                .count(),
            1
        );
        assert!(
            calls
                .iter()
                .any(|call| call == "send-keys -t =stop-fixture: Escape"),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("kill-")),
            "{calls:?}"
        );
    });
}

#[cfg(unix)]
#[test]
fn issue_3169_process_backend_anonymous_teardown_is_noop() {
    let _guard = SIGINT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    super::stop_host::tests::run(async {
        let _ = process_table::take_sigint_test_events();
        let token = std::sync::Arc::new(CancelToken::new());
        token.store_child_pid(43169);

        let outcome = interrupt_provider_cli_turn(
            &ProviderKind::Claude,
            &token,
            ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON,
        )
        .await;

        assert!(process_table::take_sigint_test_events().is_empty());
        assert_eq!(outcome.tmux_session, None);
        assert_eq!(outcome.fallback_sigint_pid, None);
        assert!(!outcome.sigint_target_missing);
    });
}

#[tokio::test]
async fn delegation_execution_fence_keeps_replacement_even_if_message_id_matches() {
    use poise::serenity_prelude::{MessageId, UserId};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(7_340_309);
    let message = MessageId::new(12);
    let token = Arc::new(CancelToken::new());
    shared
        .mailbox(channel)
        .try_start_turn(token.clone(), UserId::new(1), message)
        .await;
    let stale = ChannelStop::stop_execution(&shared, channel, message, "rotated-execution").await;
    assert!(matches!(stale, Err("execution_mismatch")));
    assert!(!token.cancelled.load(std::sync::atomic::Ordering::Acquire));

    let wrong_message = ChannelStop::stop_execution(
        &shared,
        channel,
        MessageId::new(13),
        token.turn_nonce().unwrap(),
    )
    .await;
    assert!(matches!(wrong_message, Err("execution_mismatch")));
    assert!(!token.cancelled.load(std::sync::atomic::Ordering::Acquire));

    let exact =
        ChannelStop::stop_execution(&shared, channel, message, token.turn_nonce().unwrap()).await;
    assert!(matches!(exact, Ok(CommandStop::Observed(true))));
    assert!(token.cancelled.load(std::sync::atomic::Ordering::Acquire));
}
