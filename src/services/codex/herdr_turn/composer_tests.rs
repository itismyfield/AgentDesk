use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedLocation, SourceRef};
use crate::services::codex_tui::host_input::run_herdr;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};

#[test]
fn codex_actual_composer_entry_preserves_modal_busy_and_capture_failure() {
    assert_eq!(
        (COMPOSER_READY_WAIT, SOURCE_WAIT),
        (Duration::from_secs(15), Duration::from_secs(60))
    );
    let short = Duration::from_millis(200);
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let nonce = "e-codex-composer";
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: "e-codex-composer".into(),
        owner_node: NODE.into(),
        runtime_root: "test".into(),
    };
    let record = HostedExecution {
        ownership: Default::default(),
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
        owner,
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(nonce)),
        source_ref: SourceRef {
            runtime_root: "test".into(),
            channel: "1".into(),
            provider: "claude".into(),
            logical_key: "e-codex-composer".into(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
    };
    let target = crate::services::session_host::herdr_endpoints()
        .target(&record)
        .unwrap();
    let cancelled = CancelToken::new();
    cancelled
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let requests_before = rig.requests().len();
    assert_eq!(
        composer_ready(&target, Some(&cancelled), short, "/fixture/workspace").unwrap_err(),
        PROMPT_READY_CANCELLED_ERROR
    );
    assert_eq!(rig.requests().len(), requests_before);
    for (name, screen) in [
        (
            "modal",
            Some("Approval required\n› 1. Yes\ngpt-5.4 xhigh · /tmp"),
        ),
        (
            "busy",
            Some("• Working (1s • esc to interrupt)\n\n› \ngpt-5.4 xhigh · /tmp"),
        ),
        (
            "startup update",
            Some(
                "Update available · 0.160.0 → 9.9.9\n› 1. Update now\n  2. Skip\n  3. Skip until next version\nenter continue · esc skip\n›\ngpt-5.4 xhigh · /tmp",
            ),
        ),
        ("capture failure", None),
    ] {
        rig.answer("pane.read", screen.map_or_else(|| serde_json::json!({"type":"ok"}), |text| serde_json::json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped", "text":text, "revision":1, "truncated":false}})));
        assert!(
            composer_ready(&target, None, short, "/fixture/workspace").is_err(),
            "codex_composer_preserves_input_contract: {name}"
        );
        assert!(
            rig.sends().is_empty(),
            "codex_composer_zero_mutation_contract: {name}"
        );
    }
    rig.answer("pane.read", serde_json::json!({"type":"pane_read", "read":{"pane_id":PANE, "source":"recent_unwrapped", "text":"\n› human draft\ngpt-5.4 xhigh · /tmp", "revision":2, "truncated":false}}));
    assert!(
        composer_ready(&target, None, short, "/fixture/workspace").is_ok(),
        "codex_human_finished_composer_progress_contract"
    );
    assert!(rig.sends().is_empty());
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
fn codex_compact_checks_the_composer_before_paste_and_enter() {
    use crate::services::claude_tui::input::compact::Outcome;
    let ready = "› \n\n  gpt-5.4 · Fast off · Context 100% left";
    let staged = "› /compact\n\n  gpt-5.4 · Fast off · Context 100% left";
    let active =
        "• Working (1s • esc to interrupt)\n› \n\n  gpt-5.4 · Fast off · Context 100% left";
    let modal = "Approval required\n› 1. Yes\n\n  gpt-5.4 · Fast off · Context 100% left";
    for (first, after, expected_writes) in [
        (active, staged, 0),
        (modal, staged, 0),
        (ready, active, 1),
        (ready, modal, 1),
        (ready, staged, 2),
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
        let target = crate::services::session_host::herdr_endpoints()
            .target(&idle.row)
            .unwrap();
        let reply = |screen: &str| {
            serde_json::json!({"type":"pane_read", "read":{
                "pane_id":PANE, "source":"recent_unwrapped", "text":screen,
                "revision":2, "truncated":false,
            }})
        };
        rig.answer("pane.read", reply(first));
        rig.answer_after_send("pane.read", reply(after));
        let result = crate::services::codex_tui::input::compact::send(
            &target,
            &idle.row.owner.logical_key,
            &|| true,
        );
        assert!(
            matches!(
                (expected_writes, &result),
                (0, Outcome::Refused(_)) | (1, Outcome::Indeterminate(_)) | (2, Outcome::Sent)
            ),
            "{first:?} → {after:?}: {result:?}"
        );
        let sends = rig.sends();
        assert_eq!(sends.len(), expected_writes, "{sends:?}");
        if expected_writes > 0 {
            assert_eq!(sends[0]["text"], "\x1b[200~/compact\x1b[201~");
        }
        if expected_writes == 2 {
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
            Protocol::GuardedCodex,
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
        assert!(plan.composer_mutated);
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
    rig.answer(
        "pane.read",
        composer_reply(include_str!(
            "../../../../tests/fixtures/tui_input/codex-0.160.0-idle.ansi"
        )),
    );
    let mut lines = vec!["x".repeat(73); 14];
    lines[0] = format!("-- '한글' {}", "x".repeat(62));
    let prompt = lines.join("\n");
    assert!(prompt.chars().count() > 1000);
    let plan = plan_prompt_submit(&prompt).unwrap();
    let path = &idle.rollout;
    let at = std::fs::metadata(path).unwrap().len();
    let written = followup_write(
        &idle.row.owner.logical_key,
        &idle.row.execution_nonce,
        None,
        (path, at),
        &target,
        (&prompt, &plan),
    )
    .unwrap();
    assert!(written);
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

#[test]
fn native_followup_submits_once_across_cut_and_generalized_footers() {
    const CUT: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-status-astra-113-idle.ansi");
    const NARROW: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-status-sol-46-idle.ansi");
    const GENERAL: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-0.160.0-idle.ansi");
    const FAST_FIRST: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-idle-dim.ansi");
    let mut screens = vec![
        NARROW.into(),
        CUT.into(),
        FAST_FIRST.replace(
            "\u{1b}[0;1m›",
            "Approval required: this is answer prose.\n\n\u{1b}[0;1m›",
        ),
    ];
    screens.extend(
        [
            "o3 none",
            "codex-next balanced",
            "local/model",
            "custom:tag auto",
            "approval required",
            "Fast off",
        ]
        .into_iter()
        .map(|footer| {
            GENERAL.replace("GPT-6.1-Sol xhigh", footer).replace(
                "FIXTURE_READY",
                "Fixture answer\nApproval required: this is answer prose.",
            )
        }),
    );
    for screen in screens {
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
        let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(&screen);
        rig.answer_sequence(
            "pane.read",
            [composer_reply(&plain), composer_reply(&screen)],
        );
        composer_ready(
            &target,
            None,
            Duration::from_millis(200),
            "/fixture/workspace",
        )
        .unwrap();
        let at = std::fs::metadata(&idle.rollout).unwrap().len();
        let plan = plan_prompt_submit("fixture follow-up").unwrap();
        assert!(
            followup_write(
                &idle.row.owner.logical_key,
                &idle.row.execution_nonce,
                None,
                (&idle.rollout, at),
                &target,
                ("fixture follow-up", &plan),
            )
            .unwrap()
        );
        let sends = rig.sends();
        assert_eq!(sends.len(), 2);
        assert!(
            sends[0]["text"]
                .as_str()
                .unwrap()
                .contains("fixture follow-up")
        );
        assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
        assert!(rig.requests().iter().all(|request| {
            request["method"]
                .as_str()
                .is_some_and(|method| method != "workspace.create" && !method.ends_with(".close"))
        }));
    }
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
        cancel: None,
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

fn composer_reply(screen: &str) -> serde_json::Value {
    serde_json::json!({"type":"pane_read", "read":{
        "pane_id":PANE, "source":"recent_unwrapped", "text":screen, "revision":1, "truncated":false,
    }})
}

#[test]
fn native_guarded_followup_dismisses_inline_security_once_before_digit_payload() {
    use crate::services::codex_tui::input::strip_ansi_escape_sequences;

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
    let banner =
        include_str!("../../../../tests/fixtures/tui_input/codex-0.160.0-security-banner.ansi");
    let clean = strip_ansi_escape_sequences(banner);
    let start = clean.find("  Set up security for Daybreak mode").unwrap();
    let end = clean.find("› Ask Codex to do anything").unwrap();
    let after = format!("{}{}", &clean[..start], &clean[end..]);
    rig.answer_sequence(
        "pane.read",
        [
            composer_reply(banner),
            composer_reply(&after),
            composer_reply(&after.replace("Ask Codex to do anything", "1 fixture follow-up")),
        ],
    );
    let plan = plan_prompt_submit("1 fixture follow-up").unwrap();
    let run = run_guarded_herdr(&target, &plan, None);
    assert_eq!(run.run, InputRun::Applied);
    let sends = rig.sends();
    assert_eq!(sends.len(), 3);
    assert_eq!(sends[0]["keys"], serde_json::json!(["esc"]));
    assert_eq!(sends[1]["text"], "1 fixture follow-up");
    assert_eq!(sends[2]["keys"], serde_json::json!(["enter"]));
}

#[test]
fn native_guarded_followup_withholds_enter_after_lost_or_changed_composer() {
    use crate::services::codex_tui::host_input::{InputRefusal, StopCause};
    use crate::services::tui_input::submission::Refusal;

    let ready = "╭────────────────────╮\n│ ▌                  │\n╰────────────────────╯\n  Esc to interrupt   Ctrl+J newline   ⏎ send";
    let draft = ready.replace("▌  ", "x ▌");
    for (late, wanted) in [
        (Some(draft.replace('─', "──")), Refusal::GeometryChanged),
        (
            Some(format!(
                "Do you trust this folder?\n› 1. Yes, proceed\n  2. No, exit\nPress enter to continue\n{draft}"
            )),
            Refusal::NotReady,
        ),
        (Some(format!("Sign in\n{draft}")), Refusal::NotReady),
        (
            Some(format!("Approval required: Allow command `echo`\n{draft}")),
            Refusal::NotReady,
        ),
        (
            Some(format!("• Working (1s • esc to interrupt)\n{draft}")),
            Refusal::NotReady,
        ),
        (None, Refusal::CaptureUnavailable),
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
        let target = crate::services::session_host::herdr_endpoints()
            .target(&idle.row)
            .unwrap();
        rig.answer_sequence(
            "pane.read",
            [
                composer_reply(ready),
                late.as_deref()
                    .map_or_else(|| serde_json::json!({"type":"ok"}), composer_reply),
            ],
        );
        let run = run_guarded_herdr(&target, &plan_prompt_submit("x").unwrap(), None);
        assert_eq!(
            run.run,
            InputRun::Indeterminate {
                confirmed: 1,
                cause: StopCause::Refused(InputRefusal::Composer(wanted)),
            }
        );
        assert!(!run.composer_untouched());
        let sends = rig.sends();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0]["text"], "x");
    }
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
    let codex = plan(Protocol::GuardedCodex).run(&[CodexAction::Escape], |_, _, _| Ok(()));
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

#[test]
fn native_composer_reports_startup_reason_and_workdir_without_input() {
    let rig = HerdrRig::start();
    let idle = rig.idle_codex();
    let _registry = rig.registry_on_this_thread();
    let target = crate::services::session_host::herdr_endpoints()
        .target(&idle.row)
        .unwrap();
    let cwd = "/fixture/work";
    for (screen, reason) in [
        (
            "Do you trust this folder?\n› 1. Yes, proceed\n  2. No, exit\nPress enter to continue",
            "folder trust",
        ),
        (
            "Trust this folder? Codex can read and edit files.\n\u{1b}[32m›\u{1b}[0m 1. Trust and continue\n  2. Quit\nenter continue · esc quit",
            "folder trust",
        ),
        (
            "Welcome to Codex\n› 1. Sign in with ChatGPT\n  2. Use an API key\nPress Enter to continue",
            "sign-in",
        ),
        (
            "Update available\n› 1. Update now (runs npm install)\n  2. Skip until next version\nPress enter to continue",
            "update",
        ),
    ] {
        rig.answer("pane.read", composer_reply(screen));
        let error = composer_ready(&target, None, Duration::from_millis(200), cwd).unwrap_err();
        assert!(error.contains(reason) && error.contains(cwd), "{error}");
        let error = owned_composer(&target, None, cwd)
            .unwrap_err()
            .into_legacy();
        assert!(error.contains(reason) && error.contains(cwd), "{error}");
        assert!(rig.sends().is_empty());
        assert!(rig.requests().iter().all(|request| {
            request["method"]
                .as_str()
                .is_some_and(|method| !method.ends_with(".close"))
        }));
    }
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
    rig.answer(
        "pane.read",
        composer_reply("\n› \n\n  gpt-5.4 · Fast off · Context 100% left"),
    );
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
        cancel: None,
        bootstrap: false,
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    followup(
        &turn,
        &target,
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
