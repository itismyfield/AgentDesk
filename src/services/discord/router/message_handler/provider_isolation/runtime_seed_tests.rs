use adk_discord::services::discord::turn_stop::tmux_runtime_paths;
use adk_runtime::config::{TestEnvVarGuard, test_env_lock};
use adk_runtime::services::agent_protocol::RuntimeHandoffKind;
use agentdesk::router_test_support::{
    prelaunch_inflight_runtime_seed_from_paths, prelaunch_watcher_output_path,
};

#[test]
fn prelaunch_claude_tui_seed_omits_wrapper_output_but_preserves_fifo() {
    let seed = prelaunch_inflight_runtime_seed_from_paths(
        "AgentDesk-claude-seed",
        "/runtime/wrapper-stream.log".to_string(),
        "/runtime/input.fifo".to_string(),
        true,
        Some(RuntimeHandoffKind::ClaudeTui),
        None,
    );
    assert_eq!(seed.0.as_deref(), Some("AgentDesk-claude-seed"));
    assert_eq!(
        seed.1, None,
        "ClaudeTui must wait for RuntimeReady transcript binding"
    );
    assert_eq!(seed.2.as_deref(), Some("/runtime/input.fifo"));
    assert_eq!(seed.3, 0);
}

// #5264 PR-B: absent exact raw-seed evidence, a CodexTui prelaunch must still seed the
// wrapper transcript's end offset under the same `session_exists` gate the general
// branch applies. Seeding 0 for a live session makes the whole existing transcript look
// unrelayed, and the watcher replays it to Discord. The sibling test above cannot catch
// this: it passes a path that does not exist, where both 0 and the file length agree.
#[test]
fn codex_tui_prelaunch_without_raw_seed_keeps_the_wrapper_end_offset() {
    let _env_lock = test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root =
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    let session = "AgentDesk-codex-fallback";
    let wrapper_path = tmux_runtime_paths(session).0;
    std::fs::create_dir_all(std::path::Path::new(&wrapper_path).parent().unwrap()).unwrap();
    std::fs::write(&wrapper_path, b"0123456789").unwrap();
    let seed = |session_exists| {
        prelaunch_inflight_runtime_seed_from_paths(
            session,
            wrapper_path.clone(),
            "/runtime/input".into(),
            session_exists,
            Some(RuntimeHandoffKind::CodexTui),
            None,
        )
    };
    let live = seed(true);
    assert_eq!(
        (live.1.as_deref(), live.3),
        (Some(wrapper_path.as_str()), 10),
        "a live session must keep the wrapper end offset, not restart from 0"
    );
    let dead = seed(false);
    assert_eq!((dead.1.as_deref(), dead.3), (None, 0));
    assert_eq!(
        prelaunch_watcher_output_path(
            dead.0.as_deref(),
            dead.1.as_deref(),
            Some(RuntimeHandoffKind::CodexTui),
        ),
        Some(wrapper_path),
        "the dead-row watcher fallback must reconstruct exactly the prelaunch wrapper path",
    );
}
