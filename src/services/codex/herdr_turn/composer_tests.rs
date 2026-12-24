use super::*;
use crate::services::claude::herdr_turn::input_held;
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::codex_tui::host_input::run_herdr;
use crate::services::codex_tui::readiness::note_hook;
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, IdleCodex, KEY, NODE, PANE, SESSION,
};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub(super) fn ask_permission(idle: &IdleCodex) {
    let context = execution_context("codex", &idle.row.execution_nonce).unwrap();
    note_hook(
        true,
        "codex",
        &HookEventKind::PermissionRequest,
        &serde_json::json!({"turn_id": "asking", "transcript_path": idle.rollout}),
        Some(&context),
        Some(chrono::Utc::now()),
    );
}

#[test]
fn a_followup_is_typed_only_outside_an_approval_and_held_until_recorded() {
    const PROMPT: &str = "[User: 시험 (ID: 7)] next question";
    let mut seen = Vec::new();
    for (title, asked) in [
        ("[ ! ] Action Required | work", false),
        ("[ . ] Action Required | work", false),
        ("⠋ work", true),
        ("work", false),
    ] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = force_for_test(Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ));
        rig.show_titles(&[Some(title)]);
        if asked {
            ask_permission(&idle);
        }
        let nonce = idle.row.execution_nonce.as_str();
        let written = followup_write(
            (
                &idle.row.owner.logical_key,
                idle.row.owner.channel_id.parse().unwrap(),
                nonce,
            ),
            None,
            (
                &idle.rollout,
                std::fs::metadata(&idle.rollout).unwrap().len(),
            ),
            &gate(&idle.row).unwrap(),
            (PROMPT, &plan_prompt_submit(PROMPT).unwrap()),
        );
        seen.push((written.is_ok(), rig.sends().len(), input_held(nonce)));
    }
    let refused = || (false, 0usize, Ok::<bool, String>(false));
    assert_eq!(seen, [refused(), refused(), refused(), (true, 2, Ok(true))]);
}

#[test]
fn a_first_prompt_without_a_start_signal_names_the_folder_and_types_nothing() {
    const FOLDER: &str = "/fixture/workspace";
    let short = Duration::from_millis(200);
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let target = gate(&idle.row).unwrap();
    let cancelled = CancelToken::new();
    cancelled
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let asked = rig.requests().len();
    assert_eq!(
        await_start(&target, Some(&cancelled), short, FOLDER).unwrap_err(),
        PROMPT_READY_CANCELLED_ERROR
    );
    assert_eq!(rig.requests().len(), asked);
    for title in [None, Some("[ ! ] Action Required | work")] {
        rig.show_titles(&[title]);
        let error = await_start(&target, None, short, FOLDER).unwrap_err();
        assert!(error.contains(FOLDER), "{error}");
    }
    assert!(rig.sends().is_empty());
    assert!(rig.requests().iter().all(|request| {
        request["method"]
            .as_str()
            .is_some_and(|method| !method.ends_with(".close"))
    }));
}

#[test]
fn both_native_input_plans_stop_on_possibly_landed_keys_without_retrying() {
    use crate::services::claude_tui::{
        host_input as claude, input::TuiInputAction as ClaudeAction,
    };
    use crate::services::codex_tui::{host_input as codex, input::TuiInputAction as CodexAction};
    for (claude, answered) in [(true, 0), (true, 1), (false, 0), (false, 1)] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(idle.root.path().join("absent-admission-stop")),
            ),
        );
        let target = crate::services::session_host::herdr_endpoints()
            .target(&idle.row)
            .unwrap();
        rig.answer_sends_then_leave_unanswered(answered);
        let run = if claude {
            claude::run_herdr(
                &target,
                &[
                    ClaudeAction::Literal("one payload".into()),
                    ClaudeAction::Enter,
                    ClaudeAction::Escape,
                ],
                None,
            )
        } else {
            codex::run_herdr(
                &target,
                &[
                    CodexAction::Literal("one payload".into()),
                    CodexAction::Enter,
                    CodexAction::Escape,
                ],
                None,
            )
            .run
        };
        assert!(
            matches!(&run, InputRun::Indeterminate {
            confirmed,
            cause: claude::StopCause::Send(_),
        } if *confirmed == answered),
            "{run:?}"
        );
        assert!(!run.unsent());
        let sends = rig.sends();
        assert_eq!(sends.len(), answered + 1, "{sends:?}");
        assert_eq!(sends[0]["text"], "one payload");
        if answered == 1 {
            assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
        }
    }
}

#[test]
fn codex_compact_is_typed_only_between_turns_and_outside_an_approval() {
    use crate::services::claude_tui::input::compact::Outcome;
    use crate::services::session_host::herdr_socket_rig_tests::codex_turn_event;
    use std::io::Write;
    for (title, open, typed) in [
        ("⠋ work", true, 0),
        ("[ ! ] Action Required | work", false, 0),
        ("work", false, 2),
    ] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(idle.root.path().join("absent-admission-stop")),
            ),
        );
        let target = gate(&idle.row).unwrap();
        rig.show_titles(&[Some(title)]);
        if open {
            let started = codex_turn_event("task_started", chrono::Utc::now());
            std::fs::OpenOptions::new()
                .append(true)
                .open(&idle.rollout)
                .unwrap()
                .write_all(started.as_bytes())
                .unwrap();
        }
        let result = crate::services::codex_tui::input::compact::send(
            &target,
            &idle.row.owner.logical_key,
            &|| true,
        );
        assert!(
            matches!(
                (typed, &result),
                (0, Outcome::Refused(_)) | (2, Outcome::Sent)
            ),
            "{title}: {result:?}"
        );
        let sends = rig.sends();
        assert_eq!(sends.len(), typed, "{sends:?}");
        if typed == 2 {
            assert_eq!(sends[0]["text"], "\x1b[200~/compact\x1b[201~");
            assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
        }
    }
}

#[test]
fn shared_plan_reports_the_write_boundary_before_running_a_hook() {
    use crate::services::claude_tui::host_input::{Protocol, StopCause, writer};
    use crate::services::codex_tui::input::TuiInputAction;
    use crate::services::session_host::AuthorizedHostTarget;

    for fail_send in [false, true] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(idle.root.path().join("absent-admission-stop")),
            ),
        );
        let target = crate::services::session_host::herdr_endpoints()
            .target(&idle.row)
            .unwrap();
        rig.leave_sends_unanswered(fail_send);
        let actions = [TuiInputAction::Literal("x".into()), TuiInputAction::Enter];
        let plan = writer(
            target.pane_id(),
            &target,
            AuthorizedHostTarget::herdr(&target),
            None,
            Protocol::Codex,
        )
        .run(&actions, |action, next, confirmed| {
            assert!(!fail_send);
            assert_eq!(action, &actions[0]);
            assert_eq!(next, Some(&actions[1]));
            assert_eq!(confirmed, 1);
            assert_eq!(rig.sends()[0]["text"], "x");
            Err(InputRun::Cancelled { confirmed })
        });
        if fail_send {
            assert!(matches!(
                plan.run,
                InputRun::Indeterminate {
                    confirmed: 0,
                    cause: StopCause::Send(_),
                }
            ));
        } else {
            assert_eq!(plan.run, InputRun::Cancelled { confirmed: 1 });
        }
        assert_eq!(plan.composer_mutated, !fail_send);
        assert!(!plan.enter_attempted);
        assert_eq!(rig.sends().len(), 1);
    }
}

#[test]
fn run_actions_stops_between_literal_chunks_when_token_flips() {
    use crate::services::codex_tui::input::TuiInputAction;
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ),
    );
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    let token = std::sync::Arc::new(crate::services::provider::CancelToken::new());
    let stop = token.clone();
    rig.on_send(move |_| {
        stop.cancelled
            .store(true, std::sync::atomic::Ordering::Release)
    });
    let run = run_herdr(
        &target,
        &[
            TuiInputAction::Literal("first".into()),
            TuiInputAction::Literal("second".into()),
            TuiInputAction::Enter,
        ],
        Some(&token),
    );
    assert_eq!(run.run, InputRun::Cancelled { confirmed: 1 });
    assert!(run.composer_mutated);
    assert!(!run.enter_attempted);
    let sends = rig.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["text"], "first");
}

#[test]
fn a_text_ending_in_a_mention_closes_its_completion_before_enter() {
    use crate::services::codex_tui::input::TuiInputAction;
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ),
    );
    let target = gate(&idle.row).unwrap();
    for text in ["read @README.md", "echo $HOME", "ask @me now"] {
        let plan = [TuiInputAction::Literal(text.into()), TuiInputAction::Enter];
        assert_eq!(run_herdr(&target, &plan, None).run, InputRun::Applied);
    }
    let typed: Vec<_> = rig
        .sends()
        .iter()
        .filter_map(|send| send["text"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(typed, ["read @README.md ", "echo $HOME ", "ask @me now"]);
}

#[test]
fn bound_native_codex_writes_large_multiline_once_without_geometry_replay() {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ),
    );
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    let mut lines = vec!["x".repeat(73); 14];
    lines[0] = format!("-- '한글' {}", "x".repeat(62));
    let prompt = lines.join("\n");
    assert!(prompt.chars().count() > 1000);
    let plan = plan_prompt_submit(&prompt).unwrap();
    let path = &idle.rollout;
    let at = std::fs::metadata(path).unwrap().len();
    let written = followup_write(
        (
            &idle.row.owner.logical_key,
            idle.row.owner.channel_id.parse().unwrap(),
            &idle.row.execution_nonce,
        ),
        None,
        (path, at),
        &target,
        (&prompt, &plan),
    )
    .unwrap();
    assert!(written.is_some());
    let sends = rig.sends();
    assert_eq!(sends.len(), 2);
    let wire = sends[0]["text"].as_str().unwrap();
    let exact = wire
        .strip_prefix("\u{1b}[200~")
        .unwrap()
        .strip_suffix("\u{1b}[201~")
        .unwrap();
    assert_eq!(exact.as_bytes(), prompt.as_bytes());
    assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
    assert!(rig.requests().iter().all(|request| {
        request["method"]
            .as_str()
            .is_some_and(|method| method != "workspace.create" && !method.ends_with(".close"))
    }));
}

#[tokio::test]
async fn attached_rollout_completes_without_reinterpreting_startup_screen() {
    use std::io::Write;
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    let offset = std::fs::metadata(&idle.rollout).unwrap().len();
    let started = serde_json::json!({"type":"event_msg", "payload":{
        "type":"task_started", "turn_id":"fresh-native-turn",
    }});
    let terminal = serde_json::json!({"type":"event_msg", "payload":{
        "type":"task_complete", "turn_id":"fresh-native-turn", "last_agent_message":"native result",
    }});
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&idle.rollout)
        .unwrap();
    writeln!(file, "{started}\n{terminal}").unwrap();
    drop(file);
    rig.answer("pane.read", serde_json::json!({"type":"pane_read", "read":{
        "pane_id":PANE, "source":"recent_unwrapped", "revision":1, "truncated":false,
        "text":"Do you trust this folder?\n› 1. Yes, proceed\n  2. No, exit\nPress enter to continue",
    }}));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1/unused")
        .unwrap();
    let token = Arc::new(CancelToken::new());
    token.prepare_herdr_interrupt(ProviderKind::Codex, &idle.row.owner);
    let turn = CodexHerdrTurn {
        pool: &pool,
        owner: idle.row.owner.clone(),
        channel_id: idle.row.owner.channel_id.parse().unwrap(),
        endpoint: HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        },
        row: None,
        prompt: "fixture follow-up",
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: None,
        fast_mode: None,
        compact_token_limit: None,
        cancel: Some(token),
        bootstrap: false,
    };
    let session_id = "81280700-0000-0000-0000-000000000001";
    let (sender, receiver) = std::sync::mpsc::channel();
    read_reply(
        &turn,
        &target,
        &idle.rollout,
        offset,
        session_id.into(),
        None,
        sender,
    )
    .unwrap();
    let message = receiver.try_iter().find_map(|message| match message {
        StreamMessage::RuntimeReady {
            handoff:
                RuntimeHandoff::CodexTui {
                    rollout_path,
                    thread_id,
                    last_offset,
                    ..
                },
        } => Some((rollout_path, thread_id, last_offset)),
        _ => None,
    });
    assert_eq!(
        message,
        Some((
            idle.rollout.display().to_string(),
            Some(session_id.into()),
            std::fs::metadata(&idle.rollout).unwrap().len(),
        ))
    );
    assert!(
        rig.requests()
            .iter()
            .all(|request| request["method"] != "pane.read")
    );
    assert!(rig.sends().is_empty());
}

#[test]
fn native_followup_enters_once_under_a_two_row_status_line() {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ),
    );
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    rig.answer(
        "pane.read",
        serde_json::json!({"type":"pane_read", "read":{
            "pane_id":PANE, "source":"recent_unwrapped", "revision":1, "truncated":false,
            "text":include_str!(
                "../../../../tests/fixtures/tui_input/codex-0.179.0-two-row-status-draft.txt"
            ),
        }}),
    );
    let prompt = "[User: 시험봇 (ID: 1000000000000000001)] 도구로 `date` 명령을 한 번 실행한 뒤, 마지막 줄에 T3CHK-codex-61046 만 써줘.";
    let plan = plan_prompt_submit(prompt).unwrap();
    let path = &idle.rollout;
    let at = std::fs::metadata(path).unwrap().len();
    let written = followup_write(
        (
            &idle.row.owner.logical_key,
            idle.row.owner.channel_id.parse().unwrap(),
            &idle.row.execution_nonce,
        ),
        None,
        (path, at),
        &target,
        (prompt, &plan),
    );
    let sends = rig.sends();
    assert_eq!(sends.len(), 2, "{written:?} {sends:?}");
    assert_eq!(sends[0]["text"], prompt);
    assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
    assert!(written.unwrap().is_some());
}

#[test]
fn native_plan_keeps_escape_authority_provider_specific() {
    use crate::services::claude_tui::host_input::{InputRefusal, MutationGate, Protocol, writer};
    use crate::services::claude_tui::input::TuiInputAction as ClaudeAction;
    use crate::services::codex_tui::input::TuiInputAction as CodexAction;
    use crate::services::session_host::AuthorizedHostTarget;

    struct CancelOnly<'a>(&'a HerdrTarget);
    impl MutationGate for CancelOnly<'_> {
        fn admit(&self, _: &str) -> Result<(), InputRefusal> {
            Err(InputRefusal::Unknown)
        }
        fn admit_cancel(&self, pane: &str) -> Result<(), InputRefusal> {
            self.0.admit_cancel(pane)
        }
        fn writes(&self) -> u64 {
            self.0.writes()
        }
    }

    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ),
    );
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    let gate = CancelOnly(&target);
    let plan = |protocol| {
        writer(
            target.pane_id(),
            &gate,
            AuthorizedHostTarget::herdr(&target),
            None,
            protocol,
        )
    };
    let codex = plan(Protocol::Codex).run(&[CodexAction::Escape], |_, _, _| Ok(()));
    assert_eq!(codex.run, InputRun::Refused(InputRefusal::Unknown));
    assert!(rig.sends().is_empty());
    let claude = plan(Protocol::Claude {
        post_paste_settle: Duration::ZERO,
    })
    .run(&[ClaudeAction::Escape], |_, _, _| Ok(()));
    assert_eq!(claude.run, InputRun::Applied);
    let sends = rig.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["keys"], serde_json::json!(["esc"]));
}

#[tokio::test]
async fn native_warm_owner_effect_is_single_use_and_does_not_seal_clear_evidence() {
    use crate::services::claude_tui::owner_input::{Lineage, install_launch, launch_hook};
    use crate::services::tui_o::store::codex_end::{self, CodexEnd, ContextSnapshot, EndBasis};
    use std::io::Write;

    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ),
    );
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1/unused")
        .unwrap();
    let owner = idle.row.owner.clone();
    let channel = owner.channel_id.parse().unwrap();
    let root = idle.root.path();
    let now = chrono::Utc::now();
    let previous = "a".repeat(32);
    let context = ContextSnapshot {
        schema: 1,
        provider: "codex".into(),
        created_at: now,
        execution_nonce: previous.clone(),
        tmux_session: owner.logical_key.clone(),
        channel_id: Some(channel),
        owner_runtime_root: root.display().to_string(),
        host: Some(NODE.into()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(root.join("sessions")),
        first_prompt_digest: None,
        source_policy: None,
    };
    let end = CodexEnd {
        end_id: "native-warm-clear-end".into(),
        channel,
        provider: "codex".into(),
        tmux_session: owner.logical_key.clone(),
        execution_nonce: previous,
        host: NODE.into(),
        owner_runtime_root: root.display().to_string(),
        provider_root: root.join("sessions"),
        source: crate::services::tui_prompt_dedupe::binding_events::SourceId {
            session_id: "previous-source".into(),
            path: root.join("sessions/previous.jsonl"),
            dev: 1,
            ino: 2,
        },
        binding_seq: 1,
        captured_at: now,
        ended_at: now,
        context,
        basis: EndBasis::HerdrClear,
        successor: None,
    };
    codex_end::append(root, &end).unwrap();
    let path = idle.rollout.clone();
    rig.on_send(move |params| {
        if params["keys"] == serde_json::json!(["enter"]) {
            let started = serde_json::json!({"type":"event_msg", "payload":{
                "type":"task_started", "turn_id":"native-warm-turn",
            }});
            let done = serde_json::json!({"type":"event_msg", "payload":{
                "type":"task_complete","turn_id":"native-warm-turn","last_agent_message":"done",
            }});
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap(),
                "{started}\n{done}"
            )
            .unwrap();
        }
    });
    let seen_nonce = idle.row.execution_nonce.clone();
    let seen_path = idle.rollout.display().to_string();
    let guard = install_launch(Box::new(move |lineage, target, source, _, submit| {
        assert_eq!(lineage, Lineage::Existing);
        assert_eq!(target["execution_nonce"], seen_nonce);
        assert_eq!(source["transcript"], seen_path);
        submit("native warm".into()).map_err(SubmissionError::into_legacy)
    }));
    let token = Arc::new(CancelToken::new());
    token.prepare_herdr_interrupt(ProviderKind::Codex, &idle.row.owner);
    let turn = CodexHerdrTurn {
        pool: &pool,
        owner,
        channel_id: channel,
        endpoint: HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        },
        row: None,
        prompt: "native warm",
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: None,
        fast_mode: None,
        compact_token_limit: None,
        cancel: Some(token),
        bootstrap: false,
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    followup(
        &turn,
        Arc::new(target.clone()),
        &idle.row,
        plan_prompt_submit(turn.prompt).unwrap(),
        sender,
    )
    .unwrap();
    assert!(
        receiver
            .try_iter()
            .any(|message| matches!(message, StreamMessage::RuntimeReady { .. }))
    );
    assert!(launch_hook().is_none());
    drop(guard);
    assert!(launch_hook().is_none());
    assert_eq!(codex_end::read(root, channel).unwrap(), [end]);
    let sends = rig.sends();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
    assert!(rig.requests().iter().all(|request| {
        request["method"]
            .as_str()
            .is_some_and(|method| method != "workspace.create" && !method.ends_with(".close"))
    }));
}
