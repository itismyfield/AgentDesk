use super::*;
use std::sync::{LazyLock, Mutex};

pub(super) fn worker_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
    LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn record(provider: &str, channel_id: u64, anchor: u64) -> TuiDirectPendingStart {
    TuiDirectPendingStart {
        hosted_source: None,
        hosted_source_checked: false,
        provider: provider.to_string(),
        channel_id,
        tmux_session_name: format!("tmux-{channel_id}"),
        prompt_text: "/loop tick".to_string(),
        anchor_message_id: anchor,
        lease_relay_owner: "bridge_adapter".to_string(),
        lease_runtime_kind: Some("claude_tui".to_string()),
        lease_turn_id: None,
        lease_session_key: None,
        generation: 0,
        created_at_ms: 0,
        observed_at_ms: 0,
        state: PendingStartState::Waiting,
        attempt_count: 0,
        captured_source: None,
        native_turn_id: None,
    }
}

#[test]
fn durable_restore_roundtrip_loads_fifo_order() {
    let _guard = worker_test_lock();
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    struct EnvReset(Option<std::ffi::OsString>);
    impl Drop for EnvReset {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
        }
    }
    let _env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
    let temp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    std::fs::create_dir_all(root().expect("durable root configured under temp")).unwrap();

    reset_present_for_tests();

    // Persist three same-channel records whose observed_at order is the
    // REVERSE of their filesystem-key order, so an unsorted read_dir would
    // not yield FIFO by accident.
    let mut first = record("claude", 50, 9003);
    first.observed_at_ms = 100;
    first.created_at_ms = 100;
    let mut second = record("claude", 50, 9002);
    second.observed_at_ms = 200;
    second.created_at_ms = 200;
    let mut third = record("claude", 50, 9001);
    third.observed_at_ms = 300;
    third.created_at_ms = 300;
    // Persist in a scrambled order.
    persist(&second).unwrap();
    persist(&third).unwrap();
    persist(&first).unwrap();

    let loaded = load_all();
    let same_channel: Vec<u64> = loaded
        .iter()
        .filter(|r| r.channel_id == 50)
        .map(|r| r.observed_at_ms)
        .collect();
    assert_eq!(
        same_channel,
        vec![100, 200, 300],
        "load_all must return same-channel records in FIFO (observed_at) order \
         so respawned workers drain in submission order — RED if the sort is \
         removed (filesystem order would scramble them)."
    );

    // The roundtrip preserves field fidelity (no resubmit-losing the prompt).
    let restored_first = loaded
        .iter()
        .find(|r| r.anchor_message_id == 9003)
        .expect("first record survives the durable roundtrip");
    assert_eq!(restored_first.prompt_text, first.prompt_text);
    assert_eq!(restored_first.channel_id, 50);

    reset_present_for_tests();
}
