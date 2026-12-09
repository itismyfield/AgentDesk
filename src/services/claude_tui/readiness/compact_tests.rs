use super::*;
use crate::services::claude_tui::input::submission::tests::{ScriptedTmux, view};
#[cfg(test)]
use crate::services::claude_tui::readiness::compact::{Outcome, Pending};

#[cfg(test)]
fn poll(pending: &mut Pending, session: &str) -> Outcome {
    crate::services::claude_tui::composer_lock::with_composer_permit(session, |permit| {
        pending.poll(permit, |publish| publish())
    })
}

pub fn pane() -> ScriptedTmux {
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    fs::write(tmux.directory().join("control"), view("/compact", false)).unwrap();
    fs::write(
        tmux.directory().join("on_key"),
        format!(
            "if [ \"$1\" = /compact ]; then cp '{}' '{}'; fi\n",
            tmux.directory().join("control").display(),
            tmux.directory().join("screen").display()
        ),
    )
    .unwrap();
    tmux
}

// Redacted record kinds/order from the coordinator's isolated 2.1.322 capture, rows 46..64.
pub fn compact_records(r: &Rig, failed: bool) {
    if failed {
        r.append(
            json!({"type":"user","message":{"content":"<command-name>/compact</command-name>"}}),
        );
        r.append(json!({"type":"user","message":{"content":"<local-command-stderr>Error: unable to compact</local-command-stderr>"}}));
    } else {
        for line in
            include_str!("../../../../tests/fixtures/claude_compact/local-command-2.1.322.jsonl")
                .lines()
        {
            r.append(serde_json::from_str(line).unwrap());
        }
    }
}

// Code Mode's `repl-mode` and the link, tool and notice rows after a compact output are metadata.
#[test]
fn compact_completion_reads_past_idle_metadata_after_its_output() {
    use crate::services::claude::herdr_turn::composer;
    use crate::services::claude_tui::host_input::InputRun;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.append(json!({"type":"system","subtype":"init"}));
    let _tmux = pane();
    let mut pending = Pending::capture(&r.session).unwrap();
    assert_eq!(poll(&mut pending, &r.session), Outcome::Submitted);
    compact_records(&r, false);
    for kind in ["repl-mode", "tools-used", "pr-link", "frame-link"] {
        r.append(json!({"type":kind}));
    }
    r.append(json!({"type":"system","subtype":"informational"}));
    assert_eq!(poll(&mut pending, &r.session), Outcome::Completed);
    assert!(r.ready());
    assert!(!observe_terminal_completion(&r.session, &r.path));
    composer::READY_WAIT_FOR_TESTS
        .with(|wait| wait.set(Some(std::time::Duration::from_millis(300))));
    let mut submissions = 0;
    let result = composer::when_idle(
        &r.session,
        &r.path,
        || None,
        None,
        || {
            submissions += 1;
            InputRun::Applied
        },
    );
    composer::READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
    assert_eq!((result, submissions), (InputRun::Applied, 1));
}

#[test]
fn compact_completed_prefix_cannot_hide_a_new_native_turn_or_require_its_submit_hook() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("done");
    r.terminal();
    let tmux = pane();
    let mut pending = Pending::capture(&r.session).unwrap();
    assert_eq!(poll(&mut pending, &r.session), Outcome::Submitted);
    compact_records(&r, false);
    r.append(json!({"type":"user","message":{"content":"a new busy original"}}));
    r.assistant("new turn still running");
    assert_eq!(poll(&mut pending, &r.session), Outcome::Completed);
    assert!(!r.ready());
    assert_eq!(tmux.sends(), ["/compact", "Enter"]);
    r.terminal();
    tmux.show(&view("", false));
    assert_eq!(r.send(), Ok(()));
    assert_eq!(
        tmux.sends(),
        ["/compact", "Enter", "load", "paste", "Enter"]
    );
}
