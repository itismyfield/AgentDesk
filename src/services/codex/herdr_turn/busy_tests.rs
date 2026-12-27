use super::*;
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, IdleCodex};
use crate::services::session_host::{self, HerdrTarget};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

const T: &str = "01a11d88-ef31-7860-9d48-88926c4b1809";

fn fixture(name: &str) -> String {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    std::fs::read_to_string(dir.join(name)).unwrap()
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

struct Registered;
impl crate::services::codex_tui::busy_inject::Ledger for Registered {
    fn register(&self) -> bool {
        true
    }
    fn withdraw(&self) {}
}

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
        || {
            let owner = ("codex", request.session, request.nonce, request.author);
            let frame = crate::services::claude_tui::busy_inject::frame(
                request.source,
                request.author,
                request.name,
                request.nonce,
                request.text,
            );
            let in_attempt = crate::services::tui_input::human_frame::history::v2::in_attempt;
            in_attempt(owner, &rig.rollout, 0, &frame, || {
                inject(&rig.target, &request, ledger)
            })
        },
    );
    let readies = *readies.lock().unwrap();
    (outcome, readies)
}

#[test]
fn codex_approval_holds_the_followup_until_work_resumes() {
    let rig = rig();
    rig.rig.world().sessions[0].ask("permission", "Approve?");
    assert_eq!(
        attempt(&rig, 210, &Registered).0,
        Outcome::NotSent(Veto::Modal)
    );
    assert!(rig.rig.world().sessions[0].typed.is_empty());

    rig.rig.world().sessions[0].report("working");
    assert_eq!(attempt(&rig, 210, &Registered).0, Outcome::Injected);
    assert_eq!(rig.rig.world().sessions[0].typed.len(), 1);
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

    for (index, (title, asked, veto, reservations)) in [
        ("[ ! ] Action Required | work", false, Veto::Modal, 0),
        ("⠋ work", true, Veto::Modal, 0),
        ("⠋ work", false, Veto::LedgerFull, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = rig();
        rig.rig.show_titles(&[Some(title)]);
        if asked {
            super::super::composer_tests::ask_permission(&rig.idle);
        }
        let full = Full::default();
        let (outcome, readies) = attempt(&rig, 240 + index, &full);
        assert_eq!(outcome, Outcome::NotSent(veto), "{title}");
        assert_eq!(readies, 0);
        assert_eq!(full.0.get(), reservations);
        assert!(rig.rig.sends().is_empty(), "{title}");
    }
}

#[test]
fn an_action_required_title_alone_holds_a_read_only_run_but_not_a_default_run() {
    use crate::services::codex::CodexLaunchOptions;

    for (index, (readonly, asked, outcome, sends)) in [
        (false, false, Outcome::Injected, 2),
        (false, true, Outcome::NotSent(Veto::Modal), 0),
        (true, false, Outcome::NotSent(Veto::Modal), 0),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = rig();
        super::super::record_launch_for_test(
            &rig.idle.row.owner.logical_key,
            &rig.idle.row.execution_nonce,
            CodexLaunchOptions::new("").with_readonly_mode(readonly),
        )
        .unwrap();
        rig.rig.show_titles(&[Some("[ ! ] Action Required | work")]);
        if asked {
            super::super::composer_tests::ask_permission(&rig.idle);
        }
        let (seen, _) = attempt(&rig, 270 + index, &Registered);
        assert_eq!(seen, outcome, "readonly={readonly} asked={asked}");
        assert_eq!(rig.rig.sends().len(), sends);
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
    let (outcome, readies) = attempt(&rig, 260, &Registered);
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
