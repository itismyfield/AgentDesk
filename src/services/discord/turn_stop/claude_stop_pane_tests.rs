use super::super::stop_host::tests::{Fixture, generating_turn, run};
use super::*;

const STREAMING_FOOTER: &str =
    include_str!("../../../../tests/fixtures/tui_input/claude-2.1.311-c2-busy.txt");

#[test]
fn claude_tui_token_stop_spares_a_draft_and_a_modal_before_the_first_reply() {
    let fx = Fixture::new();
    let draft = STREAMING_FOOTER.replace("❯", "❯ queued follow-up");
    let modal = format!("  1. Allow once\n  2. Deny\n{STREAMING_FOOTER}");
    run(async {
        for (name, pane) in [("draft", &draft), ("modal", &modal)] {
            let session = format!("AgentDesk-claude-token-veto-{name}");
            let (token, path) = generating_turn(&fx, &session);
            let user =
                serde_json::json!({"type": "user", "message": {"role": "user", "content": "go"}});
            std::fs::write(&path, format!("{user}\n")).unwrap();
            fx.pane(pane);
            let stop =
                interrupt_claude_turn_session_preserving(&token, Some(session.clone()), "!stop");
            assert!(!stop.await.sent_keys, "{name}");
            crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
        }
    });
}

fn with_bound_turn(
    session: &str,
    check: impl FnOnce(&Fixture, SourceBinding, &str, &mut std::fs::File),
) {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::tui_o::shadow::{ShadowProvider, SourceId, capture::file_identity};
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context, binding_events};
    use std::io::Write;

    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let channel_id = 1;
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let path = project.join("parent.jsonl");
    std::fs::write(&path, "{\"type\":\"mode\",\"sessionId\":\"parent\"}\n").unwrap();
    let context = binding_context::PreparedIncarnation::create(binding_context::BindingContext {
        schema: 1,
        provider: "claude".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: session.into(),
        channel_id: Some(channel_id),
        owner_runtime_root: crate::services::session_host::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(dir.path().to_owned()),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    std::fs::write(
        crate::services::session_host::session_temp_path(session, "spawn_nonce"),
        &context.context.execution_nonce,
    )
    .unwrap();
    let (dev, ino) = file_identity(&std::fs::metadata(&path).unwrap());
    let _binding_root = super::super::codex_stop_delivery_hook_test_support::TestBindingRoot::enter(
        Some(dir.path()),
    );
    let binding = dedupe::TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::ClaudeTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some("parent".into()),
        last_offset: 0,
        relay_last_offset: None,
    };
    let source = binding_events::SourceId {
        session_id: "parent".into(),
        path: path.clone(),
        dev,
        ino,
    };
    let proposal = binding_events::Proposal::for_binding_for_test(
        Some(channel_id),
        session,
        &binding,
        None,
        binding_events::CauseSource::Launch,
    )
    .unwrap();
    binding_events::record_verified(&proposal, &source).unwrap();
    dedupe::register_tmux_runtime_binding(session, binding);
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(transcript, "{}", serde_json::json!({"type":"user","uuid":"root","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"role":"user","content":"go"}})).unwrap();
    let source = SourceBinding {
        channel_id,
        provider: ShadowProvider::Claude,
        source: SourceId {
            session_id: "parent".into(),
            path,
            dev,
            ino,
        },
    };
    check(
        &fx,
        source,
        &context.context.execution_nonce,
        &mut transcript,
    );
    dedupe::clear_tmux_runtime_binding(session);
}

#[test]
fn claude_tui_session_stop_refuses_a_replaced_source_under_a_live_pane() {
    use std::io::Write;
    let session = "AgentDesk-claude-owned-stop";
    with_bound_turn(session, |fx, owned, _, transcript| {
        writeln!(transcript, "{}", serde_json::json!({"type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[]}})).unwrap();
        fx.pane(STREAMING_FOOTER);
        run(async {
            for (replaced, unread, sent) in [(0, true, false), (0, false, true), (1, false, false)]
            {
                fx.reject_capture(unread);
                let mut source = owned.clone();
                source.source.ino += replaced;
                let stop = interrupt_owned_claude_session(
                    session.to_owned(),
                    "!stop",
                    Arc::new(|| true),
                    source,
                );
                assert_eq!(
                    stop.await.sent_keys,
                    sent,
                    "replaced={replaced} unread={unread}"
                );
            }
        });
    });
}

#[test]
fn claude_stop_streaming_outlives_the_tool_lease_but_not_veto_or_turn_end() {
    use super::super::claude_stop_foreground::ForegroundEvidence;
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::PreToolUse;
    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};
    use ClaudeTuiInterruptPhase::{ActiveGeneration, Ambiguous, PromptReady};
    use std::io::Write;

    let session = "AgentDesk-claude-streaming-stop";
    with_bound_turn(session, |fx, owned, nonce, transcript| {
        let path = &owned.source.path;
        writeln!(transcript, "{}", serde_json::json!({
            "type":"assistant","sessionId":"parent","timestamp":chrono::Utc::now(),
            "message":{"content":[{"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}]}
        })).unwrap();
        activity::deliver_hook_for_tests(session, PreToolUse, Some("fg"));
        activity::advance_clock_for_tests(session, chrono::Duration::seconds(31));
        let screen = "⏺ Bash(sleep 90)\n  ⎿  Running\n─\n❯\n─";
        assert!(!claude_tui_stop_pane_evidence(screen).1);
        assert_eq!(activity::observe(session).foreground, Foreground::Unknown);
        assert_eq!(
            activity::observe_for_stop(session).foreground,
            Foreground::Tool
        );
        assert_eq!(
            observe_claude_jsonl_turn_state(path),
            TuiTurnState::Streaming
        );
        let observe =
            |nonce| ForegroundEvidence::observe(session, path.to_str().unwrap(), Some(nonce), None);
        let evidence = observe(nonce);
        assert_eq!(evidence.phase(Some(screen)), ActiveGeneration);
        assert!(evidence.still_active(session, path.to_str().unwrap(), Some(nonce)));
        assert_eq!(observe("replacement").phase(Some(screen)), Ambiguous);
        assert_eq!(evidence.phase(None), Ambiguous);
        assert_eq!(evidence.phase(Some("─\n❯ my draft\n─")), Ambiguous);
        assert_eq!(evidence.phase(Some("1. Allow once\n2. Deny")), Ambiguous);
        fx.pane(screen);
        run(async {
            let stop = interrupt_owned_claude_session(
                session.to_owned(),
                "!stop",
                Arc::new(|| true),
                owned.clone(),
            );
            assert!(stop.await.sent_keys);
        });
        assert_eq!(
            fx.calls()
                .into_iter()
                .filter(|call| call.starts_with("send-keys "))
                .collect::<Vec<_>>(),
            [format!("send-keys -t ={session}: Escape")]
        );
        writeln!(
            transcript,
            "{}",
            serde_json::json!({
                "type":"system","subtype":"turn_duration","sessionId":"parent"
            })
        )
        .unwrap();
        assert_eq!(observe_claude_jsonl_turn_state(path), TuiTurnState::Idle);
        assert_eq!(observe(nonce).phase(Some("─\n❯\n─")), PromptReady);
        assert!(!evidence.still_active(session, path.to_str().unwrap(), Some(nonce)));
    });
}

#[test]
fn claude_stop_identity_reads_a_tail_cut_inside_a_character() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let user = serde_json::json!({"type": "user", "uuid": "u", "message": {"role": "user", "content": "go"}});
    for pad in 0..3 {
        let body = format!("{}{}\n{user}\n", "x".repeat(pad), "가".repeat(100_000));
        std::fs::write(&path, body).unwrap();
        let identity = ClaudeStopTurnIdentity::capture(path.to_str().unwrap());
        assert!(identity.is_some(), "pad={pad}");
    }
}

fn code_mode_turn(context_bytes: usize) -> String {
    use serde_json::json;
    let prompt = json!({"type":"user","uuid":"turn-b","sessionId":"s1","message":{"role":"user","content":"[User: tester (ID: 1)] Run a 90s foreground Bash."}});
    let context = json!({"type":"attachment","sessionId":"s1","attachment":{"type":"deferred_tools_delta","addedLines":["x".repeat(32 * 1024)]}});
    let call = json!({"type":"assistant","sessionId":"s1","message":{"content":[{"type":"tool_use","id":"t1","name":"REPL","input":{"code":"await Bash({command: 'sleep 90'})"}}]}});
    let returned = json!({"type":"user","sessionId":"s1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"started"}]}});
    let mut rows = vec![prompt];
    rows.extend(std::iter::repeat_n(
        context,
        context_bytes.div_ceil(32 * 1024),
    ));
    rows.extend([call, returned]);
    rows.extend((1..=5).map(|s| json!({"type":"progress","sessionId":"s1","data":{"type":"bash_progress","elapsedTimeSeconds":s}})));
    rows.iter().map(|row| format!("{row}\n")).collect()
}

#[test]
fn claude_stop_identity_reads_a_code_mode_turn_running_or_generating() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let head = serde_json::json!({"type":"user","uuid":"turn-a","message":{"role":"user","content":"earlier"}});
    let running = format!("{head}\n{}", code_mode_turn(300 * 1024));
    let mut generating = format!("{head}\n{}", code_mode_turn(0)).into_bytes();
    let reply =
        r#"{"type":"assistant","sessionId":"s1","message":{"content":[{"type":"text","text":"작업"#;
    generating.extend_from_slice(&reply.as_bytes()[..reply.len() - 1]);
    let mut observed = Vec::new();
    for (name, body) in [
        ("tool running", running.into_bytes()),
        ("generating", generating),
    ] {
        std::fs::write(&path, &body).unwrap();
        let identity = ClaudeStopTurnIdentity::capture(path.to_str().unwrap());
        let current = identity
            .as_ref()
            .is_some_and(ClaudeStopTurnIdentity::still_current);
        let named = identity.is_some_and(|turn| format!("{turn:?}").contains(r#"Some("turn-b")"#));
        observed.push((name, named, current));
    }
    assert_eq!(
        observed,
        [("tool running", true, true), ("generating", true, true)]
    );
}

#[test]
fn claude_stop_identity_without_a_prompt_row_stays_unread() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let turn = code_mode_turn(300 * 1024);
    let (_, rest) = turn.split_once('\n').unwrap();
    std::fs::write(&path, rest).unwrap();
    assert_eq!(
        ClaudeStopTurnIdentity::capture(path.to_str().unwrap()),
        None
    );
    let missing = dir.path().join("missing.jsonl");
    assert_eq!(
        ClaudeStopTurnIdentity::capture(missing.to_str().unwrap()),
        None
    );
}
