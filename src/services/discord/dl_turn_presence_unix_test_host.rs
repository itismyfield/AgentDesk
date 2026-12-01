//! DL `turn_presence` 시험 중 `all(test, unix)` 사슬인 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "turn_presence/activity_tests.rs"]
mod activity_tests;

#[cfg(test)]
mod tail_switch_unbound_tests {
    // The tail switch off keeps the Unbound admission contract of the routed entry tests.

    use std::process::Command;

    #[test]
    fn s1_tail_off_preserves_real_unbound_absence_and_live_holds_pg() {
        // Keep sibling PATH stubs out of both isolated entrypoint processes.
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        for test in [
            "services::discord::router::message_handler::session_strategy_lifecycle_tests::s1_entry_tests::s1_real_missing_namespace_reaches_selected_tmux_start_pg",
            "services::discord::router::message_handler::session_strategy_lifecycle_tests::s1_entry_tests::s1_fallback_only_and_restored_owner_only_live_hold_real_effects_pg",
        ] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env("ADK_TURN_PRESENCE_TAIL", "0")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "Tail off changed Unbound contract {test}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "zero test selection: {test}"
            );
        }
    }
}
