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
fn pane(above: &str, input: &str) -> String {
    format!(
        "{above}\n\n────────────────────────────────────────────────────\n❯ {input}\n────────────────────────────────────────────────────\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
    )
}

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

#[test]
fn herdr_trust_only_opens_the_original_repository() {
    use crate::config::TestEnvVarGuard;
    use crate::services::claude_tui::host_input::HerdrTrust;
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let _home = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", root.path());
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(true, Some(root.path().join("no-stop"))),
    );
    let repo = root.path().join("main");
    let other = root.path().join("other");
    for path in [&repo, &other] {
        std::fs::create_dir(path).unwrap();
    }
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    rig.run_provider(&rig.context(NONCE), false);
    let logical = "trust-repository";
    std::fs::write(
        session_host::session_temp_path(logical, "host_kind"),
        "herdr",
    )
    .unwrap();
    let (_, target) = bound_target(&rig, logical);
    let screen = |text: String| {
        json!({"type":"pane_read","read":{
            "pane_id":PANE,"source":"recent_unwrapped","text":text,"revision":1,"truncated":false
        }})
    };
    rig.answer(
        "pane.read",
        screen("Trust this folder?\n /\n❯ No, exit\n  Unknown\nEnter to confirm".into()),
    );
    assert!(HerdrTrust::default().poll(&target, None).is_err());
    assert!(rig.sends().is_empty());
    for shown in [&other, &repo] {
        let prompt = |path: &Path, choices: &str| {
            screen(format!(
                "Trust this repository?\n {}\nOpened from /worktrees/topic\nFiles here can run code without asking. Learn more\n{choices}\nenter to confirm · esc to cancel",
                path.display()
            ))
        };
        rig.answer(
            "pane.read",
            prompt(&repo, "❯ No, exit\n  Yes, I trust this repository"),
        );
        rig.answer_after_key(
            "down",
            "pane.read",
            prompt(shown, "  No, exit\n❯ Yes, I trust this repository"),
        );
        let ready = pane("", "");
        rig.answer_after_key("enter", "pane.read", screen(ready.clone()));
        let mut trust = HerdrTrust::default();
        if shown == &repo {
            rig.foreground_then(&[], &[PROVIDER]);
            trust.poll(&target, None).unwrap();
        }
        let result = trust.poll(&target, None);
        let sends = rig.sends();
        assert!(sends.iter().any(|send| send["keys"] == json!(["down"])));
        assert_eq!(
            sends.iter().any(|send| send["keys"] == json!(["enter"])),
            shown == &repo
        );
        assert_eq!(result.is_ok(), shown == &repo, "{result:?}");
        assert_eq!(target.capture(-80) == Some(ready), shown == &repo);
    }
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
        run_ready(true, logical, &path, &target, &plan, Some(&cancel)),
        InputRun::Cancelled { confirmed: 0 },
        "cancel_before_composer_capture_contract"
    );
    assert!(
        rig.requests().is_empty(),
        "cancelled_composer_reads_zero_contract"
    );
    assert!(
        rig.sends().is_empty(),
        "cancelled_composer_sends_zero_contract"
    );
    cancel
        .cancelled
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let response = |text| {
        serde_json::json!({"type":"pane_read", "read":{
            "pane_id":PANE, "source":"recent_unwrapped", "text":text,
            "revision":1, "truncated":false
        }})
    };
    rig.answer(
        "pane.read",
        response(pane("✳ Architecting… (12s · esc to interrupt)", "")),
    );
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
        run_ready(true, logical, &path, &target, &plan, Some(&cancel)),
        InputRun::Applied,
        "busy_then_ready_composer_applies_contract"
    );
    assert_eq!(
        rig.sends().len(),
        2,
        "busy_then_ready_composer_sends_two_contract"
    );
    crate::test_support::wait::join_within(finish, Duration::from_secs(5));
    let reads = rig
        .requests()
        .iter()
        .filter(|request| request["method"] == "pane.read")
        .count();
    assert_eq!(
        reads, 1,
        "transcript completion leads to one pre-paste capture"
    );
}

#[test]
fn herdr_ready_revalidates_a_source_changed_by_the_capture_before_any_key() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let context = rig.context(NONCE);
    rig.run_provider(&context, false);
    let logical = "composer-source-flip";
    std::fs::write(
        session_host::session_temp_path(logical, "host_kind"),
        "herdr",
    )
    .unwrap();
    let (_, target) = bound_target(&rig, logical);
    let _admission = crate::services::herdr_admission::force_for_test(
        crate::services::herdr_admission::Admission::new(true, Some(root.path().join("no-stop"))),
    );
    let path = root.path().join("original.jsonl");
    crate::services::claude_tui::readiness::test_support::pre_source(logical, &path);
    let original = path.clone();
    std::fs::write(
        &path,
        "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
    )
    .unwrap();
    let replacement = root.path().join("replacement.jsonl");
    std::fs::write(
        &replacement,
        "{\"type\":\"assistant\",\"message\":{\"content\":\"new source is Running\"}}\n",
    )
    .unwrap();
    rig.answer("pane.read", serde_json::json!({"type":"pane_read", "read":{"pane_id":PANE,"source":"recent_unwrapped","text":pane("✻ Baked for 2s", ""),"revision":1,"truncated":false}}));
    let switched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = switched.clone();
    rig.on_reply(move |_| {
        if seen.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        std::fs::rename(&replacement, &original).unwrap();
    });
    let plan = [
        TuiInputAction::PasteBuffer("one original".into()),
        TuiInputAction::Enter,
    ];
    let result = run_ready(true, logical, &path, &target, &plan, None);
    eprintln!(
        "changed_source_got_keys={} outcome={result:?}",
        rig.sends().len()
    );
    assert!(
        switched.load(std::sync::atomic::Ordering::SeqCst),
        "must reach the real capture after current-source observation"
    );
    assert!(
        rig.sends().is_empty(),
        "source changed after observation must get zero keys"
    );
    assert!(matches!(result, InputRun::Refused(_)));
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
        rig.answer("pane.read", json!({"type":"pane_read", "read":{"pane_id":PANE,"source":"recent_unwrapped","text":pane("✻ Baked for 2s", ""),"revision":1,"truncated":false}}));
        let plan = [
            TuiInputAction::PasteBuffer("queued while it resumed".into()),
            TuiInputAction::Enter,
        ];
        assert_eq!(
            run_ready(true, &logical, &path, &target, &plan, None),
            InputRun::Applied,
            "{name}: a resumed idle execution takes the queued input"
        );
        assert_eq!(rig.sends().len(), 2, "{name}: one paste and one Enter");
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
    }
}

/// Q5, isolated Claude Code v2.1.325 pane: a UserPromptSubmit hook still running.
const HOOK_RUNNING: &str = "❯ reply with the single word pong\n✽ Marinating… (running UserPromptSubmit hooks… 1/2 · 2s)\n                                                    ● high · /effort";
/// Q5: the turn right after its prompt, before any transcript row can be read back.
const TURN_STARTING: &str = "❯ reply with the single word pong\n✽ Fiddle-faddling…";
/// Q6, 게임-cc 2026-11-15 17:22: the turn ended, one background shell still runs.
const BACKGROUND_SHELL: &str =
    "  그때 따로 처리할게요.\n\n✻ Worked for 2m 10s · done 5:19 PM · 1 shell\n  still running";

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
    let result = when_idle(
        true,
        session,
        &path,
        || None,
        None,
        || {
            submissions += 1;
            InputRun::Applied
        },
    );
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
    let mcp = "✻ Baked for 2s\n\n ⚠ 1 MCP server needs authentication · run /mcp";
    use crate::services::claude_tui::host_input::InputRefusal::Unproven;
    let cases = [
        ("idle", true, pane("✻ Baked for 2s", ""), None),
        ("stale MCP auth banner", true, pane(mcp, ""), None),
        ("background shell", true, pane(BACKGROUND_SHELL, ""), None),
        (
            "MCP banner + draft",
            true,
            pane(mcp, "a person's draft"),
            None,
        ),
        (
            "MCP banner + modal",
            true,
            pane(
                &format!("{mcp}\nDo you want to proceed?\n❯ 1. Yes\nEnter to confirm"),
                "",
            ),
            None,
        ),
        (
            "MCP banner + hook running",
            true,
            pane(&format!("{mcp}\n{HOOK_RUNNING}"), ""),
            None,
        ),
        (
            "MCP banner + turn starting",
            true,
            pane(&format!("{mcp}\n{TURN_STARTING}"), ""),
            None,
        ),
        (
            "new incarnation",
            false,
            pane("✻ Baked for 2s", ""),
            Some(Unproven(readiness::Unproven::Retained)),
        ),
    ];
    for (name, older, screen, refused) in cases {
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
        rig.answer("pane.read", json!({"type":"pane_read", "read":{"pane_id":PANE,"source":"recent_unwrapped","text":screen,"revision":1,"truncated":false}}));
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
        let result = run_ready(true, &logical, &path, &target, &plan, None);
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
    let dialog = "─────────────────────────────────────────────\n Bash command · from the adk-lane agent\n Recapture r3 shots on final build\n │ cd /tmp/dashboard && node capture.mjs\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend · ctrl+x ctrl+k twice to stop background agen…";
    let old = chrono::Utc::now() - chrono::Duration::hours(6);
    // (name, launched before this run, binding kept, screen, expected refusal)
    let cases = [
        (
            "dialog over a proven source",
            true,
            true,
            dialog.to_string(),
            None,
        ),
        (
            "an answer naming Esc to cancel over an empty composer",
            true,
            true,
            pane("Press \u{1b}[1mEsc\u{1b}[0m to cancel the operation.", ""),
            None,
        ),
        (
            "older launch lost its source",
            true,
            false,
            pane("✻ Baked for 2s", ""),
            Some(Unproven(readiness::Unproven::Lost)),
        ),
        (
            "this run's launch has no source yet",
            false,
            false,
            pane("✻ Baked for 2s", ""),
            Some(Waits(WaitCause::NoSource)),
        ),
    ];
    for (name, older, bound, screen, refused) in cases {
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
        rig.answer("pane.read", json!({"type":"pane_read", "read":{"pane_id":PANE,"source":"recent_unwrapped","text":screen,"revision":1,"truncated":false}}));
        let plan = [
            TuiInputAction::PasteBuffer("one original".into()),
            TuiInputAction::Enter,
        ];
        READY_WAIT_FOR_TESTS.with(|wait| wait.set(Some(Duration::from_millis(600))));
        let result = run_ready(true, &logical, &path, &target, &plan, None);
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

const EFFORT_SELECTOR: &str = "  Effort   low ─ medium ─ [high] ─ xhigh ─ max\n\n  ←/→ to adjust · Enter to confirm · Esc to cancel";

const WORKSPACE_TRUST: &str = "Quick safety check\nAccessing workspace:\n\n/tmp/untrusted\n\n❯ 1. Yes, I trust this folder\n  2. No, exit\n\nEnter to confirm";

#[test]
fn session_paused_screen_holds_the_first_key() {
    use crate::services::claude_tui::busy_inject::Screen;
    use crate::services::claude_tui::dialog::DialogKind;
    use crate::services::claude_tui::readiness::{self, WaitCause};
    use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding, binding_context};
    use serde_json::json;

    let paused = "Session paused

Sonnet 5.5's safeguards flagged this session.

❯ 1. Switch to Sonnet 4.6
  2. Edit prompt and retry with Sonnet 5.5";
    let permission = "Bash command\nDo you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel";
    let question = "Which language?\n❯ 1. Rust\n  2. Go\nEnter to select · Esc to cancel";
    let cases = [
        ("question", question.to_owned(), None),
        ("paused", paused.to_owned(), Some(DialogKind::SessionPaused)),
        ("permission", permission.to_owned(), None),
        ("workspace trust", WORKSPACE_TRUST.to_owned(), None),
        (
            "dismissed workspace trust in scrollback",
            pane(
                &format!("{WORKSPACE_TRUST}\n{}", "later output\n".repeat(37)),
                "",
            ),
            None,
        ),
        ("idle", pane("✻ Baked for 2s", ""), None),
        ("dismissed in scrollback", pane(paused, ""), None),
        (
            "chat",
            pane(
                "Session paused\nThe model's safeguards flagged this session.",
                "",
            ),
            None,
        ),
    ];

    let spinner = pane("✳ Architecting… (12s · esc to interrupt)", "");
    let hint = pane("✻ Baked for 2s", "\x1b[2mType anything\x1b[22m");
    let history = pane(&format!("{permission}\n✻ Baked for 2s"), "");
    let measured = [
        ("no capture", String::new(), None),
        ("old spinner", spinner, None),
        ("unmeasured hint", hint, None),
        ("permission in scrollback", history, None),
        ("live permission", permission.to_owned(), None),
    ];
    let cases = cases
        .into_iter()
        .map(|case| (false, case))
        .chain(measured.into_iter().map(|case| (true, case)));
    readiness::initialize();
    let old = chrono::Utc::now() - chrono::Duration::hours(6);
    for (measured, (name, screen, kind)) in cases {
        let root = crate::config::TestRuntimeRootGuard::new();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(root.path().join("no-stop")),
            ),
        );
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let logical = format!("i8888-{}", uuid::Uuid::new_v4().simple());
        let native = uuid::Uuid::new_v4().to_string();
        let projects = root.path().join("projects");
        let path = projects.join("workspace").join(format!("{native}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut end = json!({"type":"system", "subtype":"turn_duration", "sessionId":native, "timestamp":old});
        let close = if measured {
            end["durationMs"] = json!(2000);
            let marker =
                json!({"type":"permission-mode", "permissionMode":"default", "sessionId":native});
            format!("{end}\n{marker}")
        } else {
            end.to_string()
        };
        std::fs::write(&path, format!("{}\n{}\n{close}\n",
            json!({"type":"user", "sessionId":native, "timestamp":old, "message":{"role":"user", "content":"Earlier input"}}),
            json!({"type":"assistant", "sessionId":native, "timestamp":old, "message":{"role":"assistant", "content":[{"type":"text", "text":"Earlier answer"}]}}),
        )).unwrap();
        let context: binding_context::BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"claude","created_at":old,"execution_nonce":NONCE,
            "tmux_session":logical,"channel_id":1,"owner_runtime_root":"test","host":null,
            "expected_native_session_id":native,"launch_mode":"resume","provider_root":projects
        }))
        .unwrap();
        let launch = binding_context::PreparedIncarnation::create(context).unwrap();
        rig.run_provider(&launch.path, false);
        for (marker, value) in [("host_kind", "herdr"), ("spawn_nonce", NONCE)] {
            std::fs::write(session_host::session_temp_path(&logical, marker), value).unwrap();
        }
        let _events =
            measured.then(|| tui_prompt_dedupe::hosted_source::tests::BindingRoot::at(root.path()));
        tui_prompt_dedupe::register_tmux_runtime_binding(
            &logical,
            TuiRuntimeBinding {
                runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(native),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let settled = name == "workspace trust";
        if settled {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(&path).unwrap();
            crate::services::claude::herdr_unanswered_stop::record_settled(
                &path,
                (meta.dev(), meta.ino()),
                meta.len(),
                None,
            );
        }
        let (_, target) = bound_target(&rig, &logical);
        assert_eq!(
            readiness::observe_restored(&logical, Some(&path)).map(|proof| proof.restart()),
            Some(!settled),
            "{name}"
        );
        if measured {
            use crate::services::claude_tui::host_input::busy::{BusyState, observe_herdr};
            crate::services::claude_tui::activity::bind_source_for_tests(&logical);
            rig.show_panes(&[PANE]);
            let observed = observe_herdr(
                (1, &logical, NONCE),
                (target.clone(), "fixture".into(), json!({})),
                |_| false,
            );
            assert_eq!(observed.state(), BusyState::Idle, "{name}");
            assert!(rig.sends().is_empty());
        }
        let read = |source, text: &str| {
            json!({"type":"pane_read", "read":{
                "pane_id":PANE, "source":source, "text":text, "revision":1, "truncated":false
            }})
        };
        let capture = if screen.is_empty() {
            json!({"type":"ok"})
        } else {
            read("recent_unwrapped", &screen)
        };
        rig.answer("pane.read", capture);
        let captures = || {
            std::fs::read_dir(root.path().join("captures").join("session-paused"))
                .map(|dir| {
                    dir.map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let recheck = super::super::first_input::held_input_screen(
            true, &logical, &target, false, false, NONCE, &path,
        );
        let kept = if kind == Some(DialogKind::SessionPaused) {
            vec![screen.clone()]
        } else {
            Vec::new()
        };
        assert_eq!(captures(), kept, "{name}: kept screen");
        let result = run_ready(
            true,
            &logical,
            &path,
            &target,
            &[
                TuiInputAction::PasteBuffer("queued input".into()),
                TuiInputAction::Enter,
            ],
            None,
        );
        let sends = rig.sends();
        if kind == Some(DialogKind::SessionPaused) || settled {
            let held = InputRun::Refused(InputRefusal::Waits(WaitCause::Modal));
            assert_eq!(result, held, "{name}");
            let Screen::Modal {
                branch,
                matched_line,
            } = recheck
            else {
                panic!("{name}: no modal evidence");
            };
            let detail = take_modal_detail().unwrap();
            assert!(detail.contains(branch) && detail.contains(matched_line));
            assert!(detail.contains("capture_hash=") && !detail.contains("/tmp/untrusted"));
            assert!(sends.is_empty(), "{name}");
        } else {
            assert_eq!(
                (result, recheck),
                (InputRun::Applied, Screen::Ready),
                "{name}"
            );
            assert_eq!(sends.len(), 2, "{name}");
            assert_eq!(
                sends[0]["text"], "\u{1b}[200~queued input\u{1b}[201~",
                "{name}"
            );
            assert_eq!(sends[1]["keys"], json!(["enter"]), "{name}");
        }
        let requests = rig.requests();
        let reads = requests.iter().filter(|req| req["method"] == "pane.read");
        assert_eq!(reads.count(), 2, "{name}");
        assert_eq!(captures(), kept, "{name}: kept once while paused");
        if kind == Some(DialogKind::SessionPaused) {
            use std::os::unix::fs::MetadataExt;
            let meta = std::fs::metadata(&path).unwrap();
            let file = (meta.dev(), meta.ino());
            crate::services::claude::herdr_unanswered_stop::record_settled(
                &path,
                file,
                meta.len(),
                None,
            );
            for (screen, count) in [("✻ Baked for 2s", 1), (paused, 2)] {
                rig.answer("pane.read", read("recent_unwrapped", screen));
                super::super::first_input::held_input_screen(
                    true, &logical, &target, false, false, NONCE, &path,
                );
                assert_eq!(captures().len(), count, "{name}: re-entry after {screen:?}");
            }
        }
        tui_prompt_dedupe::clear_tmux_runtime_binding(&logical);
    }
}

// A modal that hides the box after a settled stop is no unread composer the input may pass.
#[test]
fn a_modal_over_a_settled_stop_keeps_the_composer_held() {
    use crate::services::claude::herdr_unanswered_stop::record_settled;
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("settled.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"user\",\"message\":{\"content\":\"stop me\"}}\n",
    )
    .unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    record_settled(&path, (meta.dev(), meta.ino()), meta.len(), None);
    let active = root.path().join("active.jsonl");
    let held = |matched_line| {
        Some(Screen::Modal {
            branch: "measured_controls",
            matched_line,
        })
    };
    let refusal = |clear: &std::path::Path, capture: &str| {
        screen_refusal(true, "held-stop", clear, Some(capture))
    };
    assert_eq!(screen_refusal(true, "held-stop", &path, None), None);
    assert_eq!(refusal(&path, "Press Enter to confirm"), None);
    assert_eq!(refusal(&active, "Press Enter to confirm"), None);
    assert_eq!(refusal(&path, EFFORT_SELECTOR), held("Effort"));
    assert_eq!(
        refusal(&path, WORKSPACE_TRUST),
        Some(Screen::Modal {
            branch: "startup_dialog_at_bottom",
            matched_line: "Quick safety check",
        })
    );
    for draft in ["my unsent draft", "[User: x] pending"] {
        assert_eq!(refusal(&path, &pane("done", draft)), None);
    }
}

#[test]
fn only_live_modal_controls_hold_the_first_key() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let path = root.path().join("idle.jsonl");
    let refusal = |capture: &str| screen_refusal(true, "composer", &path, Some(capture));
    let automatic = |capture: &str| screen_refusal(false, "composer", &path, Some(capture));
    for done in [
        "✻ Cogitated for 42s · done 7:49 AM",
        "✻ Worked for 2m 10s · done 5:19 PM · 1 shell",
    ] {
        let history = format!(
            "The allow and deny rules differ.\nEsc to cancel\n{done}\n● high · /effort\n→ adjust\n✔ Update installed · Restart to update\n✳ Architecting… (12s · esc to interrupt)\n1 background task · ↓ to manage"
        );
        assert_eq!(refusal(&pane(&history, "")), None);
        assert_eq!(refusal(&history), None);
        assert_eq!(automatic(&history), None);
    }
    assert_eq!(
        refusal("Allow and deny rules differ.\n● high · /effort\n→ adjust"),
        None
    );
    for capture in [
        "Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel",
        "❯ 1. Allow once\n  2. Deny",
        "Allow or Deny",
        "Which language?\n❯ 1. Rust\n  2. Go\nEnter to select",
    ] {
        assert_eq!(refusal(capture), None, "{capture}");
        assert!(
            matches!(automatic(capture), Some(Screen::Modal { .. })),
            "{capture}"
        );
    }
    let windows =
        include_str!("../../../../tests/fixtures/tui_input/claude-2.1.357-narrow-windows.txt");
    for name in ["w43-status", "w43-resume", "w76-status", "w76-resume"] {
        let pane = windows
            .split("=== ")
            .filter_map(|entry| entry.split_once('\n'))
            .find(|(key, _)| *key == name)
            .unwrap()
            .1;
        assert!(
            matches!(refusal(pane), Some(Screen::Modal { .. })),
            "{name}"
        );
    }
    for (capture, branch, matched_line) in [
        (
            WORKSPACE_TRUST,
            "startup_dialog_at_bottom",
            "Quick safety check",
        ),
        (EFFORT_SELECTOR, "measured_controls", "Effort"),
    ] {
        assert_eq!(
            refusal(capture),
            Some(Screen::Modal {
                branch,
                matched_line
            })
        );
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
    rig.answer(
        "pane.read",
        serde_json::json!({"type":"pane_read", "read":{
            "pane_id":PANE, "source":"recent_unwrapped", "text":pane("✻ Baked for 2s", ""),
            "revision":1, "truncated":false,
        }}),
    );
    let plan = [
        TuiInputAction::PasteBuffer("one original".into()),
        TuiInputAction::Enter,
    ];
    assert_eq!(
        run_ready(true, &ready.session, &ready.path, &target, &plan, None),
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

#[test]
fn auto_compact_sends_one_native_control_only_after_idle_and_never_reuses_it() {
    use crate::services::claude_tui::composer_lock::with_composer_permit;
    use crate::services::claude_tui::readiness::{
        compact::{Outcome, Pending},
        tests::Rig,
    };
    use crate::services::tui_prompt_dedupe::binding_context::context_path;

    let root = crate::config::TestRuntimeRootGuard::new();
    let ready = Rig::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let nonce = &ready.ctx.execution_nonce;
    rig.run_provider(&context_path("claude", nonce).unwrap(), false);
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
    let (mut record, unrelated) = bound_target(&rig, &ready.session);
    assert!(
        Pending::capture(
            &ready.session,
            crate::services::claude_tui::host_input::CompactPane(unrelated)
        )
        .is_none()
    );
    record.execution_nonce.clone_from(nonce);
    record.source_ref.execution_nonce.clone_from(nonce);
    record.expected = Some(rig.expected(nonce));
    let target = herdr_endpoints().target(&record).unwrap();
    ready.assistant("checking the tally");
    let capture = |screen: &str| {
        serde_json::json!({"type":"pane_read", "read":{
            "pane_id":PANE, "source":"recent_unwrapped", "text":screen, "revision":1, "truncated":false,
        }})
    };
    rig.answer_sequence(
        "pane.read",
        [
            capture(&pane("✻ Baked for 2s", "")),
            capture(&pane("✻ Baked for 2s", "/compact")),
        ],
    );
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
    assert!(!rig.requests().iter().any(|r| r["method"] == "pane.read"));

    ready.terminal();
    assert!(ready.ready());
    assert_eq!(poll(), Outcome::Submitted);
    assert_eq!(poll(), Outcome::Pending);
    let sends = rig.sends();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0]["text"], "/compact");
    assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));

    std::fs::write(
        session_host::session_temp_path(&ready.session, "spawn_nonce"),
        NONCE,
    )
    .unwrap();
    assert_eq!(poll(), Outcome::Obsolete);
    assert_eq!(rig.sends().len(), 2);
}
