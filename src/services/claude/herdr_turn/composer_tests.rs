use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, KEY, NODE, PANE, PROVIDER, SESSION,
};
use crate::services::session_host::{self, herdr_endpoints};

const NONCE: &str = "00112233445566778899aabbccddee01";
const PERMISSION_WINDOW: &str =
    "Bash command\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";

fn bound_target(rig: &HerdrRig, logical: &str) -> (HostedExecution, HerdrTarget) {
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: logical.into(),
        owner_node: NODE.into(),
        runtime_root: "test".into(),
    };
    let record = HostedExecution {
        ownership: Default::default(),
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: NONCE.into(),
        owner,
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(NONCE)),
        source_ref: SourceRef {
            runtime_root: "test".into(),
            channel: "1".into(),
            provider: "claude".into(),
            logical_key: logical.into(),
            execution_nonce: NONCE.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
    };
    let target = herdr_endpoints().target(&record).unwrap();
    (record, target)
}

fn tell_session_state(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    payload: &serde_json::Value,
) {
    use crate::services::claude_tui::hook_server::{HookServerState, relay_receipts};
    use crate::services::tui_prompt_dedupe::binding_context::{
        BINDING_HEADER, CapturedContext, HookBindingEnvelope,
    };
    use tower::ServiceExt;

    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(context.clone().into()),
        observed: Default::default(),
    };
    let now = chrono::Utc::now();
    let request = axum::http::Request::post("/hooks/claude/SessionState?session_id=launch")
        .header("content-type", "application/json")
        .header(BINDING_HEADER, envelope.encode().unwrap())
        .header(
            relay_receipts::RELAY_REQUEST_ID_HEADER,
            uuid::Uuid::new_v4().to_string(),
        )
        .header(relay_receipts::RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339())
        .header(
            relay_receipts::RELAY_DEADLINE_HEADER,
            (now + chrono::Duration::minutes(30)).to_rfc3339(),
        )
        .body(axum::body::Body::from(payload.to_string()))
        .unwrap();
    let router = crate::services::claude_tui::hook_server::hook_receiver_router_with_state(
        HookServerState::new(),
    );
    let response = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(router.oneshot(request))
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);
}

#[test]
fn a_started_or_live_session_takes_each_message_once_without_reading_the_pane() {
    use crate::services::claude_tui::hook_server::HookEventKind;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    use serde_json::json;

    for live in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        readiness::initialize();
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("i8081-no-screen-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let context: BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":chrono::Utc::now(),"execution_nonce":NONCE,
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,"launch_mode":"fresh","provider_root":projects
        }))
        .unwrap();
        let launch = PreparedIncarnation::create(context.clone()).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            std::fs::write(session_host::session_temp_path(&logical, marker), value).unwrap();
        }
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        readiness::note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &logical,
            &json!({"session_id":native,"transcript_path":path,"source":"startup"}),
            Some(&context),
            Some(chrono::Utc::now()),
            false,
        );
        if live {
            let running = json!({"type":"assistant","sessionId":native,"message":{
                "role":"assistant","content":[{"type":"text","text":"running"}]}});
            std::fs::write(&path, format!("{running}\n")).unwrap();
        }
        rig.answer(
            "pane.read",
            json!({"type":"pane_read","read":{"pane_id":PANE,"source":"recent_unwrapped",
                "text":PERMISSION_WINDOW,"revision":1,"truncated":false}}),
        );
        let (_, target) = bound_target(&rig, &logical);
        let menu = |context: &BindingContext, status: &str, waiting_for: Option<&str>| {
            tell_session_state(context, &json!({"status":status,"waiting_for":waiting_for}));
        };
        menu(&context, "waiting", Some("dialog open"));
        let mut stranger = context.clone();
        stranger.execution_nonce = "ffeeddccbbaa99887766554433221100".into();
        menu(&stranger, "idle", None);
        READY_WAIT_FOR_TESTS.set(Some(Duration::from_millis(50)));
        let submit = if live { run_followup } else { run_ready };
        let blocked = submit(&logical, &path, &target, &[TuiInputAction::Enter], None);
        READY_WAIT_FOR_TESTS.set(None);
        assert!(
            matches!(
                blocked,
                InputRun::Refused(InputRefusal::Unknown | InputRefusal::Waits(_))
            ),
            "live={live}: {blocked:?}"
        );
        assert!(rig.sends().is_empty(), "live={live}");
        menu(&context, "waiting", Some("permission prompt"));
        let attached =
            super::super::Attached::for_test(NONCE.into(), native, path, target, live, false, None);
        let (sender, _receiver) = std::sync::mpsc::channel();
        let submitted = super::super::first_input::write_for_test(
            &logical,
            None,
            attached,
            "one message",
            &sender,
            None,
        );
        assert!(
            matches!(submitted, Ok(Some(_))),
            "live={live}: {:?}",
            submitted.err()
        );
        let sends = rig.sends();
        assert_eq!(sends.len(), 2, "live={live}: {sends:?}");
        assert_eq!(sends[0]["text"], "\u{1b}[200~one message\u{1b}[201~");
        assert_eq!(sends[1]["keys"], json!(["enter"]));
        assert!(!rig.requests().iter().any(|r| r["method"] == "pane.read"));
        assert!(super::super::not_held(NONCE).is_ok());
    }
}

#[test]
fn herdr_claude_composer_waits_from_busy_to_ready_before_exactly_one_submit() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let context = rig.context(NONCE);
    rig.run_provider(&context, false);
    let logical = "i7309-claude-composer";
    std::fs::write(
        session_host::session_temp_path(logical, "host_kind"),
        "herdr",
    )
    .unwrap();
    let (_owner, target) = bound_target(&rig, logical);
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(true, Some(root.path().join("no-stop"))),
    );
    let plan = [
        TuiInputAction::PasteBuffer("cold start input".into()),
        TuiInputAction::Enter,
    ];
    let path = root.path().join("live-turn.jsonl");
    crate::services::claude_tui::readiness::test_support::pre_source(logical, &path);
    std::fs::write(
        &path,
        "{\"type\":\"assistant\",\"message\":{\"content\":\"running\"}}\n",
    )
    .unwrap();
    let cancel = CancelToken::new();
    cancel
        .cancelled
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(
        run_ready(logical, &path, &target, &plan, Some(&cancel)),
        InputRun::Cancelled { confirmed: 0 }
    );
    assert!(rig.requests().is_empty());
    cancel
        .cancelled
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = writes.clone();
    rig.on_send(move |_| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    let completed = path.clone();
    let finish = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
        std::fs::write(completed, "{\"type\":\"assistant\",\"message\":{\"content\":\"done\"}}\n{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n").unwrap();
    });
    assert_eq!(
        run_ready(logical, &path, &target, &plan, Some(&cancel)),
        InputRun::Applied
    );
    assert_eq!(rig.sends().len(), 2);
    crate::test_support::wait::join_within(finish, Duration::from_secs(5));
    assert!(!rig.requests().iter().any(|r| r["method"] == "pane.read"));
}

// A Herdr execution relaunched with `--resume` idles at its composer over whatever its old
// transcript ends with; its own SessionStart admits the first queued input before any new turn.
#[test]
fn a_resumed_execution_takes_its_first_input_before_any_new_turn_ends() {
    use crate::services::claude_tui::{hook_server::HookEventKind, readiness};
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding, binding_context};
    use serde_json::json;
    let old = chrono::Utc::now() - chrono::Duration::hours(1);
    let said = |text: &str| json!({"type":"assistant","timestamp":old,"message":{"role":"assistant","content":[{"type":"text","text":text}]}});
    let exit = [json!({"type":"last-prompt"}), json!({"type":"cost-state"})];
    let finished = [
        said("earlier answer"),
        json!({"type":"system","subtype":"stop_hook_summary","timestamp":old}),
        json!({"type":"system","subtype":"turn_duration","timestamp":old}),
    ];
    let cut_short = [
        json!({"type":"user","timestamp":old,"message":{"role":"user","content":"earlier prompt"}}),
        json!({"type":"assistant","timestamp":old,"message":{"role":"assistant","content":[{"type":"tool_use","id":"t","name":"Read","input":{}}]}}),
        json!({"type":"permission-mode","permissionMode":"bypassPermissions"}),
    ];
    for (name, history) in [("finished", &finished[..]), ("cut short", &cut_short[..])] {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        readiness::initialize();
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("i8161-resumed-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rows = |rows: &[serde_json::Value]| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            for row in rows {
                let mut row = row.clone();
                row["sessionId"] = json!(native);
                writeln!(file, "{row}").unwrap();
            }
        };
        rows(history);
        rows(&exit);
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":chrono::Utc::now(),"execution_nonce":NONCE,
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,"launch_mode":"resume","provider_root":projects
        }))
        .unwrap();
        let launch = binding_context::PreparedIncarnation::create(context.clone()).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            let marker = session_host::session_temp_path(&logical, marker);
            std::fs::write(marker, value).unwrap();
        }
        let (_owner, target) = bound_target(&rig, &logical);
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        readiness::note_hook(
            "claude",
            &HookEventKind::SessionStart,
            &logical,
            &json!({"session_id":native,"transcript_path":path,"source":"resume"}),
            Some(&context),
            Some(chrono::Utc::now()),
            false,
        );
        // The launch's attach names the resumed transcript; the resume then adds its own metadata.
        tui_prompt_dedupe::register_tmux_runtime_binding(
            &logical,
            TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(native.clone()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        rows(&[json!({"type":"tools-used"})]);
        let plan = [
            TuiInputAction::PasteBuffer("queued while it resumed".into()),
            TuiInputAction::Enter,
        ];
        assert_eq!(
            run_ready(&logical, &path, &target, &plan, None),
            InputRun::Applied,
            "{name}: a resumed idle execution takes the queued input"
        );
        assert_eq!(rig.sends().len(), 2, "{name}: one paste and one Enter");
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
    }
}

#[test]
fn a_current_terminal_authorizes_one_input_without_a_capture() {
    use crate::services::claude_tui::readiness;
    let root = crate::config::TestRuntimeRootGuard::new();
    let session = "herdr-current-terminal-no-capture";
    let path = root.path().join("current-terminal.jsonl");
    readiness::test_support::pre_source(session, &path);
    std::fs::write(
        &path,
        concat!(
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"stop_reason\":\"end_turn\",",
            "\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}\n",
            "{\"type\":\"system\",\"subtype\":\"turn_duration\",\"durationMs\":17}\n"
        ),
    )
    .unwrap();
    assert!(readiness::observe_terminal_completion(session, &path));
    let mut submissions = 0;
    READY_WAIT_FOR_TESTS.with(|wait| wait.set(Some(Duration::from_millis(300))));
    let result = when_idle(session, &path, None, || {
        submissions += 1;
        InputRun::Applied
    });
    READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
    assert_eq!((result, submissions), (InputRun::Applied, 1));
}

// The daemon restarted under a pane launched before it; nothing after the last hard
// terminal and no Start of this run. The transcript supplies readiness.
#[test]
fn a_pane_that_outlived_the_restart_takes_one_input_with_readiness_evidence() {
    use crate::services::claude_tui::readiness;
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding, binding_context};
    use serde_json::json;
    let old = chrono::Utc::now() - chrono::Duration::hours(6);
    let finished = [
        json!({"type":"user","timestamp":old,"message":{"role":"user","content":"earlier prompt"}}),
        json!({"type":"assistant","timestamp":old,"message":{"role":"assistant","content":[{"type":"text","text":"earlier answer"}]}}),
        json!({"type":"system","subtype":"stop_hook_summary","timestamp":old}),
        json!({"type":"system","subtype":"turn_duration","timestamp":old}),
    ];
    use crate::services::claude_tui::host_input::InputRefusal::Unproven;
    let retained = Unproven(readiness::Unproven::Retained);
    let cases = [
        ("older than this run", true, None),
        ("new incarnation", false, Some(retained)),
    ];
    for (name, older, refused) in cases {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        readiness::initialize();
        // Stamped after the clock starts, as the daemon boots before any launch.
        let created_at = if older { old } else { chrono::Utc::now() };
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("i8161-restored-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        {
            use std::io::Write;
            let mut file = std::fs::File::create(&path).unwrap();
            for row in &finished {
                let mut row = row.clone();
                row["sessionId"] = json!(native);
                writeln!(file, "{row}").unwrap();
            }
        }
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":created_at,"execution_nonce":NONCE,
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,"launch_mode":"resume","provider_root":projects
        }))
        .unwrap();
        let launch = binding_context::PreparedIncarnation::create(context).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            let marker = session_host::session_temp_path(&logical, marker);
            std::fs::write(marker, value).unwrap();
        }
        let (record, target) = bound_target(&rig, &logical);
        tui_prompt_dedupe::register_tmux_runtime_binding(
            &logical,
            TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(native.clone()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        readiness::test_support::daemon_restart(&logical);
        assert!(
            readiness::observe(&logical, Some(&path)).is_none(),
            "{name}: the shared observe keeps the restart floor"
        );
        rig.provider_seen(&launch.path, true);
        rig.foreground(&[PROVIDER, PROVIDER + 1]);
        assert!(!target.closed_episode_process_idle(&record), "{name}");
        rig.foreground(&[PROVIDER]);
        assert_eq!(target.closed_episode_process_idle(&record), older, "{name}");
        let plan = [
            TuiInputAction::PasteBuffer("one original".into()),
            TuiInputAction::Enter,
        ];
        READY_WAIT_FOR_TESTS.with(|wait| wait.set(Some(Duration::from_millis(600))));
        let result = run_ready(&logical, &path, &target, &plan, None);
        READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
        match refused {
            None => {
                assert_eq!(result, InputRun::Applied, "{name}");
                assert_eq!(rig.sends().len(), 2, "{name}: one paste and one Enter");
            }
            Some(kind) => {
                assert_eq!(result, InputRun::Refused(kind), "{name}");
                assert!(rig.sends().is_empty(), "{name}: no key");
            }
        }
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
    }
}

#[test]
fn a_held_first_input_names_its_wait_and_a_lost_older_source_settles() {
    use crate::services::claude_tui::host_input::InputRefusal::{Unproven, Waits};
    use crate::services::claude_tui::readiness::{self, WaitCause};
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding, binding_context};
    use serde_json::json;
    let old = chrono::Utc::now() - chrono::Duration::hours(6);
    let cases = [
        ("a proven source", true, true, None),
        (
            "older launch lost its source",
            true,
            false,
            Some(Unproven(readiness::Unproven::Lost)),
        ),
        (
            "this run's launch has no source yet",
            false,
            false,
            Some(Waits(WaitCause::NoSource)),
        ),
    ];
    for (name, older, bound, refused) in cases {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        readiness::initialize();
        let created_at = if older { old } else { chrono::Utc::now() };
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("i8161-s0-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let write = |rows: &[serde_json::Value]| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap();
            for row in rows {
                let mut row = row.clone();
                row["sessionId"] = json!(native);
                writeln!(file, "{row}").unwrap();
            }
        };
        let turn = |at: chrono::DateTime<chrono::Utc>| {
            [
                json!({"type":"user","timestamp":at,"message":{"role":"user","content":"<task-notification>"}}),
                json!({"type":"assistant","timestamp":at,"message":{"role":"assistant","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}}),
                json!({"type":"system","subtype":"stop_hook_summary","timestamp":at}),
                json!({"type":"system","subtype":"turn_duration","timestamp":at}),
            ]
        };
        write(&turn(old));
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":created_at,"execution_nonce":NONCE,
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,"launch_mode":"resume","provider_root":projects
        }))
        .unwrap();
        let launch = binding_context::PreparedIncarnation::create(context).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            let marker = session_host::session_temp_path(&logical, marker);
            std::fs::write(marker, value).unwrap();
        }
        let (_owner, target) = bound_target(&rig, &logical);
        readiness::test_support::daemon_restart(&logical);
        if bound {
            tui_prompt_dedupe::register_tmux_runtime_binding(
                &logical,
                TuiRuntimeBinding {
                    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: Some(native.clone()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
            // The restart floor is set; an internal turn after it proves the source again.
            assert!(
                readiness::observe(&logical, Some(&path)).is_none(),
                "{name}: floor"
            );
            write(&turn(chrono::Utc::now()));
            assert!(
                readiness::observe(&logical, Some(&path)).is_some(),
                "{name}: proven"
            );
        }
        let plan = [
            TuiInputAction::PasteBuffer("one original".into()),
            TuiInputAction::Enter,
        ];
        READY_WAIT_FOR_TESTS.with(|wait| wait.set(Some(Duration::from_millis(600))));
        let result = run_ready(&logical, &path, &target, &plan, None);
        READY_WAIT_FOR_TESTS.with(|wait| wait.set(None));
        let Some(refused) = refused else {
            assert_eq!(result, InputRun::Applied, "{name}");
            assert_eq!(rig.sends().len(), 2, "{name}: one paste and one Enter");
            tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
            continue;
        };
        assert_eq!(result, InputRun::Refused(refused), "{name}");
        assert!(rig.sends().is_empty(), "{name}: no key");
        // The hold detail names the cause the operator log never could.
        if let InputRun::Refused(Waits(cause)) = result {
            assert!(
                format!("{result:?}").contains(&format!("{cause:?}")),
                "{name}"
            );
        }
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
    }
}

#[test]
fn idle_compaction_actual_preparation_submits_one_original() {
    use crate::services::claude_tui::readiness::tests::Rig;
    use crate::services::tui_turn_state::idle_compaction_tests::{end_turn, tail};
    use std::io::Write;

    let root = crate::config::TestRuntimeRootGuard::new();
    let ready = Rig::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    rig.run_provider(&rig.context(NONCE), false);
    std::fs::write(
        session_host::session_temp_path(&ready.session, "host_kind"),
        "herdr",
    )
    .unwrap();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(root.path().join("absent-admission-stop")),
        ),
    );
    let (_, target) = bound_target(&rig, &ready.session);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&ready.path)
        .unwrap();
    for mut record in std::iter::once(end_turn()).chain(tail()) {
        record["sessionId"] = serde_json::json!(ready.ctx.expected_native_session_id);
        writeln!(file, "{record}").unwrap();
    }
    drop(file);
    assert!(
        ready.ready(),
        "current compacted transcript authorizes the next input without a hook"
    );
    let plan = [
        TuiInputAction::PasteBuffer("one original".into()),
        TuiInputAction::Enter,
    ];
    assert_eq!(
        run_ready(&ready.session, &ready.path, &target, &plan, None),
        InputRun::Applied
    );
    let sends = rig.sends();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0]["text"], "\u{1b}[200~one original\u{1b}[201~");
    assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
    assert!(
        !ready.ready(),
        "the successful input consumed its current readiness"
    );
}

#[test]
fn uncertain_paste_or_enter_never_retries_or_claims_the_prompt_was_not_sent() {
    use crate::services::claude_tui::{
        host_input::{InputRun, StopCause, run_herdr},
        input::TuiInputAction,
    };
    for answered in [0, 1] {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let owner = rig.context(NONCE);
        rig.run_provider(&owner, false);
        let (_, target) = bound_target(&rig, "uncertain-claude-paste");
        std::fs::write(
            session_host::session_temp_path("uncertain-claude-paste", "host_kind"),
            "herdr",
        )
        .unwrap();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("unrequested-stop")),
            ),
        );
        let frame = "reader stays with its first\ninput";
        rig.answer_sends_then_leave_unanswered(answered);
        let run = run_herdr(
            &target,
            &[
                TuiInputAction::PasteBuffer(frame.into()),
                TuiInputAction::Enter,
            ],
            None,
        );
        assert!(
            matches!(run, InputRun::Indeterminate { confirmed, cause: StopCause::Send(_) } if confirmed == answered)
        );
        let sends = rig.sends();
        assert_eq!(sends.len(), answered + 1);
        assert_eq!(sends[0]["text"], format!("\u{1b}[200~{frame}\u{1b}[201~"));
        if answered == 1 {
            assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
        }
    }
}

#[test]
fn owner_changed_after_an_acknowledged_paste_never_claims_unsent_or_enters() {
    use crate::services::claude_tui::host_input::{
        InputRefusal, InputTarget, MutationGate, StopCause, run_plan,
    };
    use crate::services::claude_tui::input::TuiInputAction;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Owner<'a>(&'a HerdrTarget, Arc<AtomicBool>);
    impl MutationGate for Owner<'_> {
        fn admit(&self, session: &str) -> Result<(), InputRefusal> {
            if self.1.load(Ordering::Acquire) {
                Err(InputRefusal::IdentityMismatch)
            } else {
                self.0.admit(session)
            }
        }
    }

    let root = crate::config::TestRuntimeRootGuard::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    rig.run_provider(&rig.context(NONCE), false);
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(root.path().join("absent-admission-stop")),
        ),
    );
    let (_, target) = bound_target(&rig, "changed-after-paste");
    std::fs::write(
        session_host::session_temp_path("changed-after-paste", "host_kind"),
        "herdr",
    )
    .unwrap();
    let moved = Arc::new(AtomicBool::new(false));
    let writer = moved.clone();
    rig.on_send(move |_| writer.store(true, Ordering::Release));
    let run = run_plan(
        &InputTarget::Herdr(target.clone()),
        &Owner(&target, moved),
        &[
            TuiInputAction::PasteBuffer("one draft".into()),
            TuiInputAction::Enter,
        ],
        None,
    );
    assert_eq!(
        run,
        InputRun::Indeterminate {
            confirmed: 1,
            cause: StopCause::Refused(InputRefusal::IdentityMismatch),
        }
    );
    assert!(!run.unsent());
    let sends = rig.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0]["text"], "\x1b[200~one draft\x1b[201~");
}

fn native_pane(
    ready: &crate::services::claude_tui::readiness::tests::Rig,
    rig: &HerdrRig,
) -> (HerdrTarget, HerdrTarget) {
    use crate::services::tui_prompt_dedupe::binding_context::context_path;
    let nonce = &ready.ctx.execution_nonce;
    rig.run_provider(&context_path("claude", nonce).unwrap(), false);
    std::fs::write(
        session_host::session_temp_path(&ready.session, "host_kind"),
        "herdr",
    )
    .unwrap();
    let (mut record, unrelated) = bound_target(rig, &ready.session);
    record.execution_nonce.clone_from(nonce);
    record.source_ref.execution_nonce.clone_from(nonce);
    record.expected = Some(rig.expected(nonce));
    (herdr_endpoints().target(&record).unwrap(), unrelated)
}

#[test]
fn a_turn_that_starts_inside_compact_stops_its_next_key() {
    use crate::services::claude_tui::input::compact::{Outcome, Target};
    let root = crate::config::TestRuntimeRootGuard::new();
    let ready = crate::services::claude_tui::readiness::tests::Rig::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(root.path().join("absent-admission-stop")),
        ),
    );
    let (target, _) = native_pane(&ready, &rig);
    ready.assistant("done");
    ready.terminal();
    assert!(ready.ready());
    let outcome = Target::Herdr(target).send(&ready.session, &|| {
        if rig.sends().len() == 1 {
            ready.assistant("another turn runs");
        }
        true
    });
    assert_ne!(outcome, Outcome::Sent);
    let sends = rig.sends();
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0]["text"].is_null());
}

#[test]
fn auto_compact_sends_one_native_control_only_after_idle_and_never_reuses_it() {
    use crate::services::claude_tui::composer_lock::with_composer_permit;
    use crate::services::claude_tui::readiness::{
        compact::{Outcome, Pending},
        tests::Rig,
    };

    let root = crate::config::TestRuntimeRootGuard::new();
    let ready = Rig::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(
            true,
            Some(root.path().join("absent-admission-stop")),
        ),
    );
    let (target, unrelated) = native_pane(&ready, &rig);
    assert!(
        Pending::capture(
            &ready.session,
            crate::services::claude_tui::host_input::CompactPane(unrelated)
        )
        .is_none()
    );
    ready.assistant("checking the tally");
    let mut pending = Pending::capture(
        &ready.session,
        crate::services::claude_tui::host_input::CompactPane(target),
    )
    .unwrap();
    let mut poll = || {
        with_composer_permit(&ready.session, |permit| {
            pending.poll(permit, |publish| publish())
        })
    };
    assert_eq!(poll(), Outcome::Pending);
    assert!(rig.sends().is_empty());

    ready.terminal();
    assert!(ready.ready());
    assert_eq!(poll(), Outcome::Submitted);
    assert_eq!(poll(), Outcome::Pending);
    let sends = rig.sends();
    assert_eq!(sends.len(), 3);
    assert_eq!(sends[0]["keys"], serde_json::json!(["ctrl+s"]));
    assert_eq!(sends[1]["text"], "/compact");
    assert_eq!(sends[2]["keys"], serde_json::json!(["enter"]));
    assert!(!rig.requests().iter().any(|r| r["method"] == "pane.read"));

    std::fs::write(
        session_host::session_temp_path(&ready.session, "spawn_nonce"),
        NONCE,
    )
    .unwrap();
    assert_eq!(poll(), Outcome::Obsolete);
    assert_eq!(rig.sends().len(), 3);
}
