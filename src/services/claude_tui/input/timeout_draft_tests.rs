//! A follow-up readiness timeout on a pane whose composer holds text AgentDesk did not type.

use super::*;
use crate::services::claude_tui::composer_lock::draft_guarded;
use crate::services::claude_tui::host_input::{SpyGuard, SpyState};

/// An idle pane whose two-row draft says "running", which the plain reader calls a draft.
fn two_row_draft() -> String {
    let border = "\u{2500}".repeat(60);
    let footer = "  \u{23f5}\u{23f5} bypass permissions on (shift+tab to cycle)";
    let rows = "\u{276f}\u{a0}Review this task\n  The job keeps running forever";
    format!("\u{23fa} Done.\n\n\n{border}\n{rows}\n{border}\n{footer}\n")
}

/// Runs `send` on a fresh session over `pane` with a zero follow-up timeout; returns its result,
/// the pane writes and the session.
fn timed_out(
    pane: &str,
    send: impl FnOnce(&str, &CancelToken) -> Result<(), String>,
) -> (Result<(), String>, Vec<String>, String) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let session = format!("timeout-draft-{}", uuid::Uuid::new_v4().simple());
    FOLLOWUP_TIMEOUT_FOR_TESTS.with(|timeout| timeout.set(Some(Duration::ZERO)));
    let spy = SpyGuard::install(SpyState {
        captures: std::iter::repeat_n(Some(pane.to_string()), 40).collect(),
        ..SpyState::default()
    });
    let result = send(&session, &CancelToken::new());
    let log = crate::config::runtime_root()
        .unwrap()
        .join("debug/claude_tui.log");
    assert!(std::fs::read_to_string(log).unwrap().contains(&session));
    FOLLOWUP_TIMEOUT_FOR_TESTS.with(|timeout| timeout.set(None));
    let write = |call: &String| {
        ["keys:", "literal:", "load:", "paste:", "retire:"]
            .iter()
            .any(|kind| call.starts_with(kind))
    };
    let writes = spy.calls().into_iter().filter(write).collect();
    (result, writes, session)
}

/// A follow-up that times out behind a person's draft sends no key, leaves the draft, protects the
/// pane and returns the hold the turn bridge requeues.
#[test]
fn a_follow_up_timing_out_on_a_person_draft_keeps_every_key() {
    let pane = two_row_draft();
    assert!(prompt_readiness_snapshot_from_capture(Some(&pane), true).prompt_draft_detected);
    let plain = |session: &str, token: &CancelToken| {
        send_prompt_with_readiness(session, "/cost", PromptReadinessKind::Followup, Some(token))
            .map_err(SubmissionError::into_legacy)
    };
    type Send<'a> = &'a dyn Fn(&str, &CancelToken) -> Result<(), String>;
    let sends: [(&str, Send); 1] = [("follow-up", &plain)];
    for (name, send) in sends {
        let (ended, writes, session) = timed_out(&pane, send);
        assert_eq!(writes, Vec::<String>::new(), "{name}");
        let error = ended.expect_err(name);
        assert!(is_prompt_ready_timeout_error(&error), "{name}: {error}");
        assert!(
            error.contains("reason=draft_recovery_hold"),
            "{name}: {error}"
        );
        assert!(draft_guarded(&session), "{name}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn claude_idle_renderer_exits_after_test_parent_is_killed() {
    use super::submission::tests::renderer;
    use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use std::fs;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;

    // Keep the cleanup guard in the observer so a failed assertion also removes the pane.
    let fixture = Fixture::new();
    let session = "idle-renderer-lifetime";
    let root = renderer(&fixture, session, "normal");
    let target = format!("={session}:");
    let pane = fixture.tmux(&["display-message", "-pt", &target, "#{pane_id}"]);
    let socket = fixture.tmux(&["display-message", "-pt", &pane, "#{socket_path}"]);
    let ready = root.join("ready");
    fs::remove_file(&ready).unwrap();

    // The launcher stays alive on its stdin pipe after starting the renderer in tmux.
    let mut test_parent = tokio::process::Command::new("sh")
        .args(["-ec", "\"$@\"\nread -r hold", "renderer-test-parent"])
        .arg(&fixture.real)
        .args(["-S", &socket, "respawn-pane", "-kt", &pane, "python3"])
        .arg(fixture.root.path().join("idle-renderer.py"))
        .arg(&root)
        .arg("5")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    poll_within(
        async || {
            ready
                .exists()
                .then_some(())
                .ok_or_else(|| "renderer has not signaled readiness".into())
        },
        WAIT_CAP,
        "short-lived renderer startup",
    )
    .await
    .unwrap();
    let pid: libc::pid_t = fixture
        .tmux(&["display-message", "-pt", &pane, "#{pane_pid}"])
        .parse()
        .unwrap();
    assert!(pid > 0);
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "renderer must be alive");

    test_parent.start_kill().unwrap();
    let status = await_within(test_parent.wait(), WAIT_CAP).await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));

    poll_within(
        async || {
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return Ok(());
            }
            Err(format!(
                "renderer PID {pid} survived after its test parent was killed"
            ))
        },
        Duration::from_secs(8),
        "idle renderer exit",
    )
    .await
    .unwrap();
}
