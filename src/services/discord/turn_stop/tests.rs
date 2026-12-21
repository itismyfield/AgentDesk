use super::*;



#[cfg(unix)]
#[test]
fn issue_3169_process_backend_anonymous_teardown_is_noop() {
    let _guard = SIGINT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    super::stop_host::tests::run(async {
        let _ = process_table::take_sigint_test_events();
        let token = std::sync::Arc::new(CancelToken::new());
        token.store_child_pid(43169);

        let outcome = interrupt_process_backend_turn(
            &ProviderKind::Claude,
            token.child_pid_value(),
            ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON,
        );

        assert!(process_table::take_sigint_test_events().is_empty());
        assert_eq!(outcome.tmux_session, None);
        assert_eq!(outcome.fallback_sigint_pid, None);
        assert!(!outcome.sigint_target_missing);
    });
}
