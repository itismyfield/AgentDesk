//! A pane that outlived the daemon restart, a turn's trailing session metadata, and a resumed run
//! proving its own turn.
#[cfg(test)]
use super::*;

#[cfg(test)]
fn finished(r: &Rig) {
    r.append(json!({"type":"user","timestamp":Utc::now(),
        "message":{"role":"user","content":"earlier prompt"}}));
    r.assistant("earlier answer");
    r.append(json!({"type":"system","subtype":"stop_hook_summary"}));
    r.terminal();
}
#[cfg(test)]
fn old_launch() -> Rig {
    initialize();
    Rig::launched(None, *STARTED - chrono::Duration::hours(1))
}
#[cfg(test)]
fn restored(r: &Rig) -> Option<bool> {
    observe_restored(&r.session, Some(&r.path)).map(|proof| {
        matches!(
            proof.origin,
            ProofOrigin::RestoredHard | ProofOrigin::RestoredReply
        )
    })
}

#[test]
fn a_launch_older_than_the_restart_is_ready_on_its_last_hard_terminal() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = old_launch();
    finished(&r);
    daemon_restart(&r.session);
    assert!(!r.ready(), "the shared observe keeps the restart floor");
    assert_eq!(restored(&r), Some(true));
    let reservation = reserve(observe_restored(&r.session, Some(&r.path)).unwrap()).unwrap();
    assert!(reservation.current());
    assert_eq!(restored(&r), None, "one reservation at a time");
    reservation.not_sent();
    assert_eq!(
        restored(&r),
        Some(true),
        "a known pre-key refusal releases it"
    );
    let reservation = reserve(observe_restored(&r.session, Some(&r.path)).unwrap()).unwrap();
    reservation.sent();
    r.append(json!({"type":"user","timestamp":Utc::now(),
        "message":{"role":"user","content":"one original"}}));
    assert_eq!(restored(&r), None, "our turn runs");
    r.assistant("its answer");
    r.terminal();
    assert!(r.ready(), "our turn's terminal passes the floor");
}

#[cfg(test)]
/// What Claude 2.1.330+ writes after a turn's end; a long idle adds the away recap.
fn data_flow(r: &Rig) {
    r.append(json!({"type":"data-flow-records","records":[{"response_id":"r1"}],"v":1}));
}
#[cfg(test)]
fn recap(r: &Rig) {
    data_flow(r);
    r.append(json!({"type":"system","subtype":"away_summary","content":"recap"}));
}

#[test]
fn an_away_recap_after_the_turn_keeps_its_hard_terminal() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    finished(&r);
    recap(&r);
    assert!(r.ready(), "the recap is no turn record");
    let r = old_launch();
    finished(&r);
    recap(&r);
    daemon_restart(&r.session);
    assert!(restored(&r) == Some(true), "the restart floor rests on it");
}

#[test]
fn local_control_first_start_and_restored_idle_require_no_busy_or_draft_chrome() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let fresh = Rig::new();
    assert!(control_ready(
        &fresh.session,
        Some(&fresh.ctx.execution_nonce)
    ));
    let r = old_launch();
    finished(&r);
    daemon_restart(&r.session);
    assert!(!r.ready());
    assert!(!control_ready(&r.session, Some("another-execution")));
    assert!(control_ready(&r.session, Some(&r.ctx.execution_nonce)));

    let border = "─".repeat(20);
    let capture =
        format!("{border}\n❯\u{a0}\n{border}\n  ⏵⏵ bypass permissions\n  on (shift+tab to cycle)");
    assert!(control_composer_clear(&capture));
    assert!(!control_composer_clear(
        &capture.replace("❯\u{a0}", "❯ draft")
    ));
    assert!(!control_composer_clear(&format!(
        "{capture}\n  Enter to confirm · Esc to cancel"
    )));
    assert!(control_composer_clear(
        &capture.replace("❯\u{a0}", "❯\u{a0}\x1b[2mTry a question\x1b[0m")
    ));
    r.append(json!({"type":"user","timestamp":Utc::now(),
        "message":{"role":"user","content":"still working"}}));
    assert!(!control_ready(&r.session, Some(&r.ctx.execution_nonce)));
}
