//! DL `turn_presence` 시험 중 `all(test, unix)` 사슬인 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "turn_presence/activity_tests.rs"]
mod activity_tests;

mod tail_switch_unbound_tests {
    use std::process::Command;

    #[test]
    fn s1_tail_off_keeps_unconfigured_tui_closed_and_process_available_pg() {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let test = "services::discord::router::message_handler::session_strategy_lifecycle_tests::s1_entry_tests::s1_unconfigured_tui_refuses_and_process_remains_nonterminal_pg";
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
