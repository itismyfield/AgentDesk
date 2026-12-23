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
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("done");
    r.terminal();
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
}

#[test]
fn compact_does_not_submit_a_replaced_composer_after_literal() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.assistant("done");
    r.terminal();
    let tmux = pane();
    fs::write(
        tmux.directory().join("control"),
        view("/compact foreign draft", false),
    )
    .unwrap();
    let mut pending = Pending::capture(&r.session).unwrap();
    assert_eq!(poll(&mut pending, &r.session), Outcome::Ambiguous);
    assert_eq!(poll(&mut pending, &r.session), Outcome::Obsolete);
    assert_eq!(tmux.sends(), ["/compact"]);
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

#[test]
fn unknown_rows_do_not_complete_a_compact_or_mask_the_next_turn() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.terminal();
    let floor = evidence::Stamp::read(&r.path).unwrap();
    let native = r.ctx.expected_native_session_id.as_deref().unwrap();
    let read = |idle_only| compact::completion::read(&r.path, &floor, native, idle_only);
    r.append(json!({"type":"future-bookkeeping-row"}));
    assert_eq!(read(false), None);
    compact_records(&r, false);
    for line in
        include_str!("../../../../tests/fixtures/claude_closed_bookkeeping_suffix.jsonl").lines()
    {
        r.append(serde_json::from_str(line).unwrap());
    }
    assert_eq!(read(true), Some(true));
    r.append(json!({"type":"api-request"}));
    r.append(json!({"type":"bridge-session"}));
    assert_eq!(read(true), None);
    assert_eq!(read(false), Some(true));
}
