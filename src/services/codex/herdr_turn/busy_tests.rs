//! The busy Codex Herdr composer is empty only as a dimmed placeholder on the colored capture;
//! any other screen, or a failed read before the owner's ready, sends no key and asks no ready.
use super::*;
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::session_host;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, IdleCodex, PANE};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The open model turn of the captured rollout's first eleven records.
const T: &str = "01a11d88-ef31-7860-9d48-88926c4b1809";

fn fixture(name: &str) -> String {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    std::fs::read_to_string(dir.join(name)).unwrap()
}

fn read(text: &str, truncated: bool) -> Value {
    json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1",
        "source":"recent_unwrapped","format":"ansi","text":text,"revision":1,"truncated":truncated}})
}

struct Rig {
    rig: HerdrRig,
    target: HerdrTarget,
    rollout: std::path::PathBuf,
    idle: IdleCodex,
}

fn rig() -> Rig {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let target = {
        let _registry = rig.registry_on_this_thread();
        session_host::herdr_endpoints().target(&idle.row).unwrap()
    };
    let rollout = idle.rollout.clone();
    let records: String = fixture("model_turn.jsonl")
        .lines()
        .take(11)
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&rollout, records).unwrap();
    Rig {
        rig,
        target,
        rollout,
        idle,
    }
}

/// Registers the nonce; `then` runs while it registers, as a person typing meanwhile would.
struct Typing<'a>(Option<Box<dyn Fn() + 'a>>);
impl crate::services::codex_tui::busy_inject::Ledger for Typing<'_> {
    fn register(&self) -> bool {
        if let Some(then) = &self.0 {
            then();
        }
        true
    }
    fn withdraw(&self) {}
}

/// One adapter attempt under an owner scope whose pin, asked by every ready, only counts itself.
fn attempt(
    rig: &Rig,
    case: usize,
    ledger: &dyn crate::services::codex_tui::busy_inject::Ledger,
) -> (Outcome, usize) {
    let _registry = rig.rig.registry_on_this_thread();
    let _admission = force_for_test(Admission::new(
        true,
        Some(rig.idle.root.path().join("absent-admission-stop")),
    ));
    let nonce = format!("{case:032x}");
    let request = Request {
        session: &rig.idle.row.owner.logical_key,
        rollout: &rig.rollout,
        source: "discord",
        author: "7",
        name: "tester",
        nonce: &nonce,
        text: "busy herdr question",
        target_turn: T,
    };
    let readies = Arc::new(Mutex::new(0));
    let seen = readies.clone();
    let outcome = crate::services::claude_tui::owner_input::with_scope(
        "codex".into(),
        json!({
            "host":"herdr", "owner":rig.idle.row.owner.logical_key,
            "root":rig.rig.socket().display().to_string(),
            "execution_nonce":rig.idle.row.execution_nonce,
        }),
        rig.idle.row.owner.channel_id.parse().unwrap(),
        Arc::new(|_| Ok(())),
        Arc::new(move |_, _| {
            *seen.lock().unwrap() += 1;
            Ok(())
        }),
        Arc::new(|_| Ok(())),
        || inject(&rig.target, &request, ledger),
    );
    let readies = *readies.lock().unwrap();
    (outcome, readies)
}

#[test]
fn a_draft_typed_before_the_ready_is_delivered_once() {
    let rig = rig();
    let empty = fixture("busy_empty.ansi");
    rig.rig.answer("pane.read", read(&empty, false));
    let typing = Typing(Some(Box::new(|| {
        rig.rig
            .answer("pane.read", read(&fixture("busy_draft.ansi"), false));
    })));
    let (outcome, readies) = attempt(&rig, 200, &typing);
    assert_eq!(outcome, Outcome::Injected);
    assert!(
        readies > 0,
        "the owner's ready still fences the draft delivery"
    );
    assert_eq!(rig.rig.sends().len(), 2);
}

#[test]
fn completion_or_pane_replacement_during_preparation_cannot_open_a_new_turn() {
    use crate::services::codex_tui::busy_inject::Ledger;
    use std::cell::Cell;
    use std::io::Write;

    struct Change<'a> {
        change: &'a dyn Fn(),
        withdrawn: Cell<usize>,
    }
    impl Ledger for Change<'_> {
        fn register(&self) -> bool {
            (self.change)();
            true
        }
        fn withdraw(&self) {
            self.withdrawn.set(self.withdrawn.get() + 1);
        }
    }

    for (index, replaced) in [false, true].into_iter().enumerate() {
        let rig = rig();
        rig.rig
            .answer("pane.read", read(&fixture("busy_empty.ansi"), false));
        let ledger = Change {
            change: &|| {
                if replaced {
                    rig.rig.show_panes(&["replacement"]);
                } else {
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&rig.rollout)
                        .unwrap();
                    writeln!(
                        file,
                        "{}",
                        json!({"type":"event_msg","payload":{
                            "type":"task_complete","turn_id":T,"last_agent_message":"finished",
                        }})
                    )
                    .unwrap();
                }
            },
            withdrawn: Cell::new(0),
        };
        let (outcome, _) = attempt(&rig, 220 + index, &ledger);
        let expected = if replaced {
            Veto::PaneUnavailable
        } else {
            Veto::NotBusy
        };
        assert_eq!(outcome, Outcome::NotSent(expected));
        assert!(rig.rig.sends().is_empty());
        assert_eq!(ledger.withdrawn.get(), 1);
    }
}
