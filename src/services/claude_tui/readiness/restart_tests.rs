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

#[test]
fn an_open_dialog_outlives_the_restart_until_it_closes_or_another_execution_starts() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    let tell = |ctx: &BindingContext, waiting_for: Option<&str>| {
        note_session_state(
            Some(ctx),
            Some(Utc::now()),
            &json!({"waiting_for":waiting_for}),
        );
        daemon_restart(&r.session);
    };
    assert!(!dialog_open(&r.session), "nothing recorded holds nothing");
    tell(&r.ctx, Some("dialog open"));
    assert!(dialog_open(&r.session), "the restart keeps the open menu");
    tell(&r.ctx, None);
    assert!(!dialog_open(&r.session), "a closed menu stays closed");
    tell(&r.ctx, Some("dialog open"));
    let mut next = r.ctx.clone();
    next.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
    let marker = session_host::session_temp_path(&r.session, "spawn_nonce");
    fs::write(&marker, &next.execution_nonce).unwrap();
    assert!(!dialog_open(&r.session), "another execution never had it");
    tell(&next, None);
    fs::write(&marker, &r.ctx.execution_nonce).unwrap();
    assert!(!dialog_open(&r.session), "its first state drops the record");
}
