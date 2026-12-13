#![cfg(unix)]

use super::*;
use crate::services::provider_teardown::test_support::{
    FakeTmux, cleared, refusals, take_exit_reason,
};
use crate::services::session_host;

fn called(calls: &[String], command: &str) -> bool {
    calls.iter().any(|call| call.starts_with(command))
}

// Pre-submit refusals and uncertain payloads keep the current pane and owner marker.
#[test]
fn a_fresh_refusal_or_uncertain_payload_keeps_its_session_and_owner_marker() {
    use crate::services::claude_tui::host_input::{SpyGuard, SpyState};
    use crate::services::claude_tui::submission_fence::{
        self, SubmissionFence, test_support::RefusingFence,
    };
    use std::sync::Arc;
    const NAME: &str = "adk-zp1-claude-held";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let tmux = FakeTmux::install(NAME);
    // In front of the fake: the submission's pane read and load succeed, and its paste fails.
    let front = tempfile::tempdir().unwrap();
    let fake = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .next()
        .unwrap();
    let script = front.path().join("tmux");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$2\" in\ndisplay-message) case \"$*\" in *'#{{pane_id}}'*) echo %1; exit 0;; esac ;;\n\
             load-buffer) echo load >> '{sends}'; exit 0 ;;\npaste-buffer) echo paste >> '{sends}'; exit 1 ;;\n\
             esac\nexec '{fake}/tmux' \"$@\"\n",
            sends = front.path().join("sends").display(),
            fake = fake.display()
        ),
    )
    .unwrap();
    let executable = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&script, executable).unwrap();
    let _front =
        crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(front.path());
    let dir = tempfile::tempdir().unwrap();
    let (owner, transcript) = (dir.path().join("owner"), dir.path().join("t.jsonl"));
    crate::services::claude_tui::readiness::test_support::pre_source(NAME, &transcript);
    let rule = "─".repeat(80);
    let ready = format!("Claude Code v2.1.289\n\n{rule}\n\u{276f} \n{rule}\n  MCP: 2");
    for (label, fence, held) in [
        (
            "held",
            Some(Arc::new(RefusingFence::default()) as Arc<dyn SubmissionFence>),
            true,
        ),
        ("sent then failed", None, false),
    ] {
        std::fs::write(&owner, "owner").unwrap();
        let _spy = SpyGuard::install(SpyState {
            captures: std::iter::repeat_n(Some(ready.clone()), 30).collect(),
            ..SpyState::default()
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        let result = submission_fence::with_scope(fence, || {
            run_claude_tui_fresh_turn_and_finalize(
                &transcript,
                &transcript.display().to_string(),
                tx,
                None,
                NAME,
                Some(&TeardownClearance::unkeyed(None)),
                "sid",
                None,
                "hello",
                &owner.display().to_string(),
            )
        });
        let error = result.expect_err(label);
        assert_eq!(error.contains("SubmissionFence"), held, "{label}: {error}");
        let sends = std::fs::read_to_string(front.path().join("sends")).unwrap_or_default();
        let _ = std::fs::remove_file(front.path().join("sends"));
        let expected = if held { "" } else { "load\npaste\n" };
        assert_eq!(sends, expected, "{label}: {error}");
        let calls = tmux.take_calls();
        assert!(!called(&calls, "kill-session"), "{label}: {calls:?}");
        assert!(!take_exit_reason(NAME), "{label}");
        assert!(owner.exists(), "{label}: owner marker");
    }
}

// A stale session is killed, its files swept and a new one launched only under its own
// clearance; a refusal ends the turn with no audit, kill, sweep or relaunch.
#[test]
fn a_stale_session_is_recreated_only_under_its_clearance() {
    const NAME: &str = "adk-w2a-claude-stale";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = FakeTmux::install(NAME);
    let leftover = session_host::session_temp_path(NAME, "prompt");
    let cases = std::iter::once(("cleared", Some(cleared(NAME)), true));
    let cases = cases.chain(
        refusals(NAME)
            .into_iter()
            .map(|(label, c)| (label, c, false)),
    );
    for (label, clearance, recreated) in cases {
        crate::services::tmux_common::cleanup_session_temp_files(NAME);
        std::fs::create_dir_all(std::path::Path::new(&leftover).parent().unwrap()).unwrap();
        std::fs::write(&leftover, "stale").unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let result = execute_streaming_local_tmux(
            &[],
            "hello",
            None,
            "/tmp",
            tx,
            None,
            NAME,
            clearance.as_ref(),
            None,
            None,
            LaunchEffort::default(),
        );
        let error = result.expect_err(label);
        assert_eq!(
            error.contains("host guard kept"),
            !recreated,
            "{label}: {error}"
        );
        let calls = tmux.take_calls();
        assert_eq!(
            called(&calls, "capture-pane"),
            recreated,
            "{label}: {calls:?}"
        );
        assert_eq!(called(&calls, "kill-session"), recreated, "{label}");
        assert!(
            !called(&calls, "new-session"),
            "{label}: the CLI never resolves"
        );
        assert_eq!(called(&calls, "reason-before-kill"), recreated, "{label}");
        assert!(recreated || !take_exit_reason(NAME), "{label}");
        let kept = std::fs::read_to_string(&leftover).is_ok_and(|text| text == "stale");
        assert_eq!(kept, !recreated, "{label}: the stale prompt is swept");
    }
}
