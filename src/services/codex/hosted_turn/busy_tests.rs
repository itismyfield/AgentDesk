use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, test_support,
};
use crate::services::hosted_admission::{Admission, force_for_test};
use crate::services::session_host::{
    HostKind,
    registry::{CoreExecution, session_core_rig_tests::FakeCore},
};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

const T: &str = "01a11d88-ef31-7860-9d48-88926c4b1809";

fn fixture(name: &str) -> String {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    std::fs::read_to_string(dir.join(name)).unwrap()
}

struct Rig {
    rig: FakeCore,
    target: CoreExecution,
    rollout: std::path::PathBuf,
    row: HostedExecution,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _env: crate::config::TestEnvVarGuard,
    root: tempfile::TempDir,
}

fn rig() -> Rig {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = FakeCore::start(HostKind::HerdrCore);
    let mut owner = test_support::owner("75832241");
    owner.provider = "codex".into();
    owner.logical_key = format!("AgentDesk-codex-{}", uuid::Uuid::new_v4());
    let launch = crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::prepare(
        "codex",
        &owner.logical_key,
        Some(75832241),
        None,
        false,
    )
    .unwrap();
    let mut row = test_support::record(&owner, &launch.context.execution_nonce, HostedState::Bound);
    let hosts = rig.take_over(&mut row, &[]);
    let target = CoreExecution::of(&row).unwrap();
    let rollout = root.path().join("rollout.jsonl");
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
        row,
        _hosts: hosts,
        _env,
        root,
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
    let _admission = force_for_test(Admission::new(
        true,
        Some(rig.root.path().join("absent-admission-stop")),
    ));
    let nonce = format!("{case:032x}");
    let request = Request {
        session: &rig.row.owner.logical_key,
        rollout: &rig.rollout,
        source: "discord",
        author: "7",
        name: "tester",
        nonce: &nonce,
        text: "busy question",
        target_turn: T,
    };
    let readies = Arc::new(Mutex::new(0));
    let seen = readies.clone();
    let outcome = crate::services::claude_tui::owner_input::with_scope(
        "codex".into(),
        json!({
            "host":rig.rig.kind().as_str(), "owner":rig.row.owner.logical_key,
            "root":rig.rig.socket().display().to_string(),
            "execution_nonce":rig.row.execution_nonce,
        }),
        rig.row.owner.channel_id.parse().unwrap(),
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
fn a_codex_question_accepts_input_only_when_approvals_are_skipped() {
    use crate::services::claude_tui::hook_server::HookEventKind;
    use crate::services::codex::CodexLaunchOptions;
    use crate::services::tui_prompt_dedupe::binding_context::execution_context;

    for (case, (readonly, kind, hook, sends)) in [
        (false, "question", false, true),
        (true, "question", false, false),
        (false, "permission", false, false),
        (false, "auth", false, false),
        (false, "unknown", false, false),
        (false, "", false, false),
        (false, "question", true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let rig = rig();
        let logical = &rig.row.owner.logical_key;
        super::super::record_launch_for_test(
            logical,
            &rig.row.execution_nonce,
            CodexLaunchOptions::new("").with_readonly_mode(readonly),
        )
        .unwrap();
        if kind.is_empty() {
            rig.rig.world().sessions[0].report("blocked");
        } else {
            rig.rig.world().sessions[0].ask(kind, "Continue?");
        }
        if hook {
            crate::services::codex_tui::readiness::note_hook(
                true,
                "codex",
                &HookEventKind::PermissionRequest,
                &json!({"turn_id":"asking","transcript_path":rig.rollout}),
                Some(&execution_context("codex", &rig.row.execution_nonce).unwrap()),
                Some(chrono::Utc::now()),
            );
        }
        let expected = if sends {
            Outcome::Injected
        } else {
            Outcome::NotSent(Veto::Modal)
        };
        assert_eq!(attempt(&rig, 270 + case, &Registered).0, expected);
        assert_eq!(rig.rig.world().sessions[0].typed.len(), usize::from(sends));
    }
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
                    rig.rig.world().sessions[0].end(None);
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
        assert!(rig.rig.world().sessions[0].typed.is_empty());
        assert_eq!(ledger.withdrawn.get(), 1);
    }
}

#[test]
fn native_busy_full_ledger_refuses_without_sending() {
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

    let rig = rig();
    let full = Full::default();
    let (outcome, readies) = attempt(&rig, 240, &full);
    assert_eq!(outcome, Outcome::NotSent(Veto::LedgerFull));
    assert_eq!(readies, 0);
    assert!(rig.rig.world().sessions[0].typed.is_empty());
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
    assert_eq!(rig.rig.world().sessions[0].typed.len(), 1);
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
        std::fs::write(&rig.rollout, format!("{records}\n")).unwrap();
        let request = Request {
            session: &rig.row.owner.logical_key,
            rollout: &rig.rollout,
            source: "discord",
            author: "7",
            name: "tester",
            nonce: "2233445566778899",
            text: "busy question",
            target_turn: T,
        };
        let ledger = Count::default();
        let result = inject(&rig.target, &request, &ledger);
        assert_eq!(result, Outcome::NotSent(veto));
        assert_eq!(ledger.0.get(), 0);
        assert!(rig.rig.world().sessions[0].typed.is_empty());
    }
}
