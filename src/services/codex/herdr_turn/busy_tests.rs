//! The busy Codex Herdr composer is empty only as a dimmed placeholder on the colored capture;
//! any other screen, or a failed read before the owner's ready, sends no key and asks no ready.
use super::*;
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, IdleCodex, PANE};
use crate::services::session_host::{self, HerdrTarget};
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
                    rig.rig.run_provider(&rig.idle.context, true);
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

#[test]
fn native_busy_modal_and_full_ledger_refuse_without_sending() {
    use crate::services::codex_tui::busy_inject::Ledger;
    use std::cell::Cell;

    #[derive(Default)]
    struct Full(Cell<usize>);
    impl Ledger for Full {
        fn register(&self) -> bool {
            self.0.set(self.0.get() + 1);
            false
        }
        fn withdraw(&self) {
            panic!("a refused reservation must not be withdrawn");
        }
    }

    for (index, (screen, veto, reservations)) in [
        ("overlay.ansi", Veto::Modal, 0),
        ("review_picker.ansi", Veto::Modal, 0),
        ("busy_empty.ansi", Veto::LedgerFull, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = rig();
        rig.rig.answer("pane.read", read(&fixture(screen), false));
        let full = Full::default();
        let (outcome, readies) = attempt(&rig, 240 + index, &full);
        assert_eq!(outcome, Outcome::NotSent(veto), "{screen}");
        assert_eq!(readies, 0);
        assert_eq!(full.0.get(), reservations);
        assert!(rig.rig.sends().is_empty(), "{screen}");
    }

    let update = "Update available · 0.160.0 → 9.9.9\n› 1. Update now (runs npm install)\n  2. Skip\n  3. Skip until next version\nenter continue · esc skip";
    for (index, shown) in [
        update.to_string(),
        format!("{update}\n›\ngpt-5.4 xhigh · /tmp"),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = rig();
        rig.rig.answer("pane.read", read(&shown, false));
        let full = Full::default();
        let (outcome, readies) = attempt(&rig, 244 + index, &full);
        assert_eq!(outcome, Outcome::NotSent(Veto::Modal));
        assert_eq!(readies, 0);
        assert_eq!(full.0.get(), 0);
        assert!(rig.rig.sends().is_empty());
    }
}

#[test]
fn native_busy_missing_receipt_and_unacknowledged_writes_never_repeat_enter() {
    use crate::services::codex_tui::busy_inject::{Ledger, Unconfirmed};
    use std::cell::Cell;

    #[derive(Default)]
    struct ReceiptPending {
        registered: Cell<usize>,
        admitted: Cell<usize>,
        withdrawn: Cell<usize>,
    }
    impl Ledger for ReceiptPending {
        fn register(&self) -> bool {
            self.registered.set(self.registered.get() + 1);
            true
        }
        fn withdraw(&self) {
            self.withdrawn.set(self.withdrawn.get() + 1);
        }
        fn admitted(&self) {
            self.admitted.set(self.admitted.get() + 1);
        }
    }

    for (index, (answered, expected, admits, writes, enters)) in [
        (2, Outcome::Injected, 1, 2, 1),
        (0, Outcome::Unconfirmed(Unconfirmed::PasteFailed), 0, 1, 0),
        (1, Outcome::Unconfirmed(Unconfirmed::EnterFailed), 0, 2, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = rig();
        let before = std::fs::read(&rig.rollout).unwrap();
        rig.rig
            .answer("pane.read", read(&fixture("busy_empty.ansi"), false));
        rig.rig.answer_sends_then_leave_unanswered(answered);
        let ledger = ReceiptPending::default();
        let (outcome, _) = attempt(&rig, 250 + index, &ledger);
        assert_eq!(outcome, expected);
        assert_eq!(ledger.registered.get(), 1);
        assert_eq!(ledger.admitted.get(), admits);
        assert_eq!(ledger.withdrawn.get(), 0);
        let sends = rig.rig.sends();
        assert_eq!(sends.len(), writes);
        assert_eq!(
            sends
                .iter()
                .filter(|send| send["keys"] == json!(["enter"]))
                .count(),
            enters
        );
        assert_eq!(std::fs::read(&rig.rollout).unwrap(), before);
    }
}

#[test]
fn native_busy_model_turn_during_compaction_sends_one_prompt() {
    use std::io::Write;

    let rig = rig();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&rig.rollout)
        .unwrap();
    writeln!(file, "{}", json!({"type":"event_msg", "payload":{
        "type":"item_started", "turn_id":T, "item":{"type":"ContextCompaction","id":"compacting"}
    }})).unwrap();
    drop(file);
    assert_eq!(
        crate::services::codex_tui::busy_inject::read_turn(&rig.rollout),
        Some(crate::services::codex_tui::busy_inject::TurnVerdict::KnownModelTurn(T.into())),
    );
    let capture = format!("• Compacting context\n{}", fixture("busy_empty.ansi"));
    rig.rig.answer("pane.read", read(&capture, false));
    let (outcome, readies) = attempt(&rig, 260, &Typing(None));
    assert_eq!(outcome, Outcome::Injected);
    assert!(readies > 0);
    let sends = rig.rig.sends();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[1]["keys"], json!(["enter"]));
}

#[test]
fn native_busy_unowned_reader_refuses_non_model_and_changed_turns_before_reservation() {
    use crate::services::codex_tui::busy_inject::Ledger;
    use std::cell::Cell;

    #[derive(Default)]
    struct Count(Cell<usize>);
    impl Ledger for Count {
        fn register(&self) -> bool {
            self.0.set(self.0.get() + 1);
            true
        }
        fn withdraw(&self) {}
    }

    for (veto, records) in [
        (
            Veto::NotBusy,
            fixture("model_turn.jsonl")
                .lines()
                .take(20)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        (
            Veto::NotSteerable,
            fixture("shell_turn.jsonl")
                .lines()
                .take(2)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        (
            Veto::TurnChanged,
            fixture("model_turn.jsonl")
                .lines()
                .take(11)
                .collect::<Vec<_>>()
                .join("\n")
                .replace(T, "another-turn"),
        ),
        (
            Veto::TurnUnknown,
            fixture("model_turn.jsonl")
                .lines()
                .take(3)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    ] {
        let rig = rig();
        let _registry = rig.rig.registry_on_this_thread();
        rig.rig
            .answer("pane.read", read(&fixture("busy_empty.ansi"), false));
        std::fs::write(&rig.rollout, format!("{records}\n")).unwrap();
        let request = Request {
            session: &rig.idle.row.owner.logical_key,
            rollout: &rig.rollout,
            source: "discord",
            author: "7",
            name: "tester",
            nonce: "2233445566778899",
            text: "busy herdr question",
            target_turn: T,
        };
        let ledger = Count::default();
        let result = inject(&rig.target, &request, &ledger);
        assert_eq!(result, Outcome::NotSent(veto));
        assert_eq!(ledger.0.get(), 0);
        assert!(rig.rig.sends().is_empty());
    }
}
