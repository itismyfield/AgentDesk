//! Captured Codex 0.157.1 hooks replayed against the rollout source verifier and the
//! hook capability decision.
#![cfg(unix)]

use crate::services::session_host;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    CodexHookSourceClaim, CodexHookSourceRejection, CodexRolloutSource, verify_codex_hook_source,
};
use crate::services::claude_tui::hook_bundle::{CodexHookActivation, codex_hook_capability};
use crate::services::codex_tui::rollout_index::lock_cache_for_tests;

fn before_final_identity(hook: impl FnOnce() + 'static) {
    super::BEFORE_FINAL_IDENTITY.set(Some(Box::new(hook)));
}

fn fixture() -> Value {
    let path = Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/hook_payload/codex-0.157.1.json");
    let text = std::fs::read_to_string(&path).expect("read codex fixture");
    serde_json::from_str(&text).expect("parse codex fixture")
}

fn runs(fixture: &Value) -> &[Value] {
    fixture["runs"].as_array().expect("runs")
}

fn source_for(run: &Value) -> CodexRolloutSource {
    if run["mode"] == "exec" {
        CodexRolloutSource::Exec
    } else {
        CodexRolloutSource::Cli
    }
}

/// Maps a captured `~/.codex/sessions/...` path under a test sessions root.
fn local_path(root: &Path, captured: &str) -> PathBuf {
    let (_, relative) = captured
        .split_once("/.codex/sessions/")
        .expect("captured path under .codex/sessions");
    root.join(relative)
}

fn write_rollout(path: &Path, header: &Value) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, format!("{header}\n{{\"type\":\"event_msg\"}}\n")).expect("write rollout");
}

fn meta_for<'a>(run: &'a Value, session_id: &str) -> &'a Value {
    run["rollout_session_meta"]
        .as_array()
        .expect("meta")
        .iter()
        .find(|record| record["payload"]["id"] == session_id)
        .expect("captured session_meta for hook session")
}

/// Writes every captured rollout header where its hooks said it lives.
fn materialize(root: &Path, fixture: &Value) -> Vec<(String, PathBuf, CodexRolloutSource)> {
    let mut hooks = Vec::new();
    for run in runs(fixture) {
        for event in run["events"].as_array().expect("events") {
            let payload = &event["payload"];
            let id = payload["session_id"]
                .as_str()
                .expect("session_id")
                .to_string();
            let path = local_path(root, payload["transcript_path"].as_str().expect("path"));
            write_rollout(&path, meta_for(run, &id));
            hooks.push((id, path, source_for(run)));
        }
    }
    hooks
}

fn claim<'a>(
    id: &'a str,
    path: Option<&'a Path>,
    expected: CodexRolloutSource,
) -> CodexHookSourceClaim<'a> {
    CodexHookSourceClaim {
        session_id: id,
        transcript_path: path,
        expected_source: expected,
    }
}

fn captured_ids(fixture: &Value) -> (String, String, String) {
    let ids: Vec<String> = runs(fixture)
        .iter()
        .flat_map(|run| run["rollout_session_meta"].as_array().expect("meta"))
        .map(|record| record["payload"]["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(ids.len(), 3, "exec, TUI startup, TUI after /clear");
    (ids[0].clone(), ids[1].clone(), ids[2].clone())
}

#[test]
fn rollout_rejection_drops_unused_identity_hook() {
    let fixture = fixture();
    let dir = tempfile::tempdir().unwrap();
    let hooks = materialize(dir.path(), &fixture);
    let (id, path, source) = &hooks[0];
    let header = meta_for(&runs(&fixture)[0], id);
    let mut wrong = header.clone();
    wrong["payload"]["id"] = json!(uuid::Uuid::new_v4().to_string());
    write_rollout(path, &wrong);
    let claim = claim(id, Some(path), *source);
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = calls.clone();
    before_final_identity(move || counter.set(counter.get() + 1));
    assert_eq!(
        verify_codex_hook_source(dir.path(), &claim),
        Err(CodexHookSourceRejection::SessionMetaIdMismatch)
    );
    write_rollout(path, header);
    let verified = verify_codex_hook_source(dir.path(), &claim).unwrap();
    assert_eq!(&verified.session_id, id);
    assert_eq!(calls.get(), 0);
}

#[test]
fn payload_path_naming_another_session_is_rejected() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let hooks = materialize(dir.path(), &fixture);
    let (_, startup, cleared) = captured_ids(&fixture);
    let cleared_path = &hooks
        .iter()
        .find(|hook| hook.0 == cleared)
        .expect("clear")
        .1;
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(cleared_path), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::FileNameMismatch));

    let renamed = dir.path().join(format!("session-{startup}.jsonl"));
    std::fs::copy(cleared_path, &renamed).expect("copy");
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&renamed), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::FileNameMismatch));
}

#[cfg(unix)]
#[test]
fn symlinked_payload_path_must_resolve_to_its_own_rollout_inside_the_root() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let (_, startup, cleared) = captured_ids(&fixture);
    let header = meta_for(&runs(&fixture)[1], &startup);
    let name = format!("rollout-2026-09-27T21-04-25-{startup}.jsonl");
    let link = dir.path().join("2026/09/27").join(&name);
    std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");

    let other_name = dir
        .path()
        .join(format!("rollout-2026-09-27T21-04-26-{cleared}.jsonl"));
    write_rollout(&other_name, header);
    std::os::unix::fs::symlink(&other_name, &link).expect("symlink");
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&link), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::FileNameMismatch));

    let outside = elsewhere.path().join(&name);
    write_rollout(&outside, header);
    std::fs::remove_file(&link).expect("unlink");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&link), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::OutsideSessionsRoot));

    let same_name = dir.path().join("moved").join(&name);
    write_rollout(&same_name, header);
    std::fs::remove_file(&link).expect("unlink");
    std::os::unix::fs::symlink(&same_name, &link).expect("symlink");
    let verified = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&link), CodexRolloutSource::Cli),
    )
    .expect("in-root target with its own name");
    assert_eq!(
        verified.rollout_path,
        same_name.canonicalize().expect("canonical")
    );
}

#[test]
fn payload_path_outside_the_root_or_not_yet_written_is_not_accepted() {
    let fixture = fixture();
    let dir = tempfile::tempdir().expect("tempdir");
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let (_, startup, _) = captured_ids(&fixture);
    let tui = &runs(&fixture)[1];
    let name = format!("rollout-2026-09-27T21-04-25-{startup}.jsonl");

    let outside = elsewhere.path().join(&name);
    write_rollout(&outside, meta_for(tui, &startup));
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&outside), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::OutsideSessionsRoot));

    let absent = dir.path().join("2026/09/27").join(&name);
    let result = verify_codex_hook_source(
        dir.path(),
        &claim(&startup, Some(&absent), CodexRolloutSource::Cli),
    );
    assert_eq!(result, Err(CodexHookSourceRejection::RolloutUnavailable));
    assert!(result.unwrap_err().may_resolve_later());

    for bad in [
        startup.to_uppercase(),
        format!("{{{startup}}}"),
        String::new(),
    ] {
        let result =
            verify_codex_hook_source(dir.path(), &claim(&bad, None, CodexRolloutSource::Cli));
        assert_eq!(
            result,
            Err(CodexHookSourceRejection::InvalidSessionId),
            "{bad}"
        );
    }
}

#[test]
fn rollout_index_with_two_candidates_rejects_instead_of_picking_one() {
    let _index = lock_cache_for_tests();
    let fixture = fixture();
    let tui = &runs(&fixture)[1];
    let (_, startup, _) = captured_ids(&fixture);
    let header = meta_for(tui, &startup);

    let same_name = tempfile::tempdir().expect("tempdir");
    for day in ["2026/09/27", "2026/09/28"] {
        let path = same_name
            .path()
            .join(day)
            .join(format!("rollout-2026-09-27T21-04-25-{startup}.jsonl"));
        write_rollout(&path, header);
    }
    let result = verify_codex_hook_source(
        same_name.path(),
        &claim(&startup, None, CodexRolloutSource::Cli),
    );
    assert_eq!(
        result,
        Err(CodexHookSourceRejection::AmbiguousCandidates(2))
    );
    assert!(!result.unwrap_err().may_resolve_later());

    // A second file that only claims the id in its header still makes the lookup ambiguous.
    let header_only = tempfile::tempdir().expect("tempdir");
    let named = header_only
        .path()
        .join(format!("rollout-2026-09-27T21-04-25-{startup}.jsonl"));
    write_rollout(&named, header);
    let other = header_only.path().join(format!(
        "rollout-2026-09-27T21-04-26-{}.jsonl",
        uuid::Uuid::new_v4()
    ));
    write_rollout(&other, header);
    let result = verify_codex_hook_source(
        header_only.path(),
        &claim(&startup, None, CodexRolloutSource::Cli),
    );
    assert_eq!(
        result,
        Err(CodexHookSourceRejection::AmbiguousCandidates(2))
    );
}

#[test]
fn cli_without_the_bypass_has_no_hooks_whatever_its_trust_hashes() {
    let fixture = fixture();
    let captured = fixture["cli_version"].as_str().expect("cli_version");
    for version in [
        Some(captured),
        Some("codex-cli 0.130.0"),
        Some("codex-cli 9.9.9"),
        None,
    ] {
        let capability = codex_hook_capability(version, false);
        assert_eq!(
            capability.activation,
            CodexHookActivation::Unavailable,
            "{version:?}"
        );
        assert!(!capability.hooks_available(), "{version:?}");
    }
}

use crate::services::tui_prompt_dedupe::binding_context::{self, PreparedIncarnation};
use sha2::{Digest, Sha256};

fn digest(prompt: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(prompt.as_bytes()))
}

#[test]
fn shadow_ingress_is_readonly_before_equality_and_without_a_source_map() {
    use crate::services::claude_tui::hook_server::observation_ingress::{
        IngressOutcome, ProceedReason, observe_binding_hook,
    };
    use crate::services::codex::{CodexSourceMode, SOURCE_MODE_TEST};
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events};
    use binding_context::{BINDING_HEADER, CapturedContext, HookBindingEnvelope};
    use std::sync::{Arc, Mutex};
    #[derive(Clone)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn capture(run: impl FnOnce()) -> String {
        let sink = Sink(Arc::new(Mutex::new(Vec::new())));
        let copy = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || copy.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let bytes = sink.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }
    fn tree(path: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
        let mut files = Vec::new();
        if let Ok(entries) = std::fs::read_dir(path) {
            for item in entries.flatten() {
                if item.path().is_dir() {
                    files.extend(tree(&item.path()));
                } else {
                    files.push((
                        item.path(),
                        std::fs::read(item.path()).unwrap(),
                        item.metadata().unwrap().modified().unwrap(),
                    ));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _state = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (runtime, _guards) = binding_context::tests::fixture_after_shared_test_env_lock();
    dedupe::reset_state_for_tests();
    let sessions = tempfile::tempdir().unwrap();
    let prompt = "SYNTHETIC_PRIVATE_PROMPT\n한글";
    let tmux = "shadow-source-less";
    let id = uuid::Uuid::new_v4().to_string();
    let path = sessions.path().join(format!("rollout-test-{id}.jsonl"));
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":id,"source":"cli","cwd":"/synthetic"}})
        ),
    )
    .unwrap();
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        tmux,
        Some(42),
        None,
        false,
        Some(sessions.path().into()),
        (Some(digest(prompt)), Some("shadow".into())),
    )
    .unwrap();
    std::fs::write(
        session_host::session_temp_path(tmux, "spawn_nonce"),
        &prepared.context.execution_nonce,
    )
    .unwrap();
    let mut headers = axum::http::HeaderMap::new();
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(prepared.context.clone().into()),
        observed: Default::default(),
    };
    headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
    let payload = json!({"prompt":prompt,"transcript_path":path});
    binding_events::set_test_root(Some(runtime.path()));
    let watch = binding_events::subscribe_binding_events(42).unwrap();
    let before = tree(runtime.path());
    let native_before = tree(sessions.path());
    dedupe::SHADOW_IO_CALLS.with(|calls| calls.set(0));
    for event in ["pre_tool_use", "post_tool_use", "stop"] {
        let hook = binding_events::HookSignal::from_payload(event, &payload);
        let trace = capture(|| {
            dedupe::observe_codex_shadow(None, Some(&id), &payload, &hook, Some(&envelope));
        });
        assert_eq!(
            dedupe::SHADOW_IO_CALLS.with(|calls| calls.get()),
            0,
            "tool/stop hooks must return before context, marker, or history IO"
        );
        assert!(
            trace.is_empty(),
            "non-proof hook emitted a shadow trace: {trace}"
        );
    }
    let route = |command, mode, headers: &axum::http::HeaderMap| {
        SOURCE_MODE_TEST.with(|m| m.set(Some(mode)));
        let trace = capture(|| {
            let outcome = observe_binding_hook(
                "codex",
                "user_prompt_submit",
                command,
                Some(&id),
                &payload,
                &headers,
            );
            assert_eq!(
                outcome,
                IngressOutcome::Proceed(ProceedReason::NoSessionSwitch)
            );
        });
        SOURCE_MODE_TEST.with(|m| m.set(None));
        trace
    };
    for mode in [
        CodexSourceMode::parse(None),
        CodexSourceMode::parse(Some("legacy")),
        CodexSourceMode::Verified,
        CodexSourceMode::Invalid,
    ] {
        let trace = route(Some(id.as_str()), mode, &headers);
        assert!(
            !trace.contains("ObservationOnly"),
            "legacy/non-shadow must not call the observer: {trace}"
        );
    }
    for command in [None, Some(id.as_str())] {
        let trace = route(command, CodexSourceMode::Shadow, &headers);
        assert!(
            trace.contains("ObservationOnly")
                && trace.contains("candidate")
                && trace.contains("source_less=true"),
            "{trace}"
        );
        for key in [
            "channel",
            "tmux",
            "nonce",
            "root",
            "native_uuid",
            "path",
            "identity",
            "event",
            "legacy_selected_id",
            "command_present",
            "ownership_promoted=false",
        ] {
            assert!(trace.contains(key), "{key}: {trace}");
        }
        assert!(!trace.contains(prompt) && !trace.contains("SYNTHETIC_PRIVATE_PROMPT"));
    }
    assert_eq!(dedupe::SHADOW_IO_CALLS.with(|calls| calls.get()), 2);
    assert_eq!(tree(runtime.path()), before);
    assert_eq!(tree(sessions.path()), native_before);
    assert!(!watch.has_changed().unwrap());
    assert!(
        binding_events::binding_events_since(42, 0)
            .unwrap()
            .is_empty()
    );
    let binding = dedupe::TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(id.clone()),
        last_offset: 13,
        relay_last_offset: Some(7),
    };
    dedupe::register_tmux_runtime_binding(tmux, binding);
    let binding_before = format!("{:?}", dedupe::peek_tmux_runtime_binding(tmux));
    let before = tree(runtime.path());
    let trace = route(Some(id.as_str()), CodexSourceMode::Shadow, &headers);
    assert!(trace.contains("source_less=false"));
    assert_eq!(
        format!("{:?}", dedupe::peek_tmux_runtime_binding(tmux)),
        binding_before
    );
    assert_eq!(tree(runtime.path()), before);
    assert!(!watch.has_changed().unwrap());

    // Execute rendered commands through the native UUID query, real ordered worker,
    // local HTTP receiver and production observer. Queue receipts are not authority.
    let _context_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_BINDING_CONTEXT",
        &prepared.path,
    );
    let mut baseline = None;
    for mode in [
        CodexSourceMode::parse(None),
        CodexSourceMode::Legacy,
        CodexSourceMode::Shadow,
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let root = runtime.path().to_owned();
        let native_id = id.clone();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            use tower::ServiceExt;
            SOURCE_MODE_TEST.with(|m| m.set(Some(mode)));
            binding_events::set_test_root(Some(&root));
            let app = crate::services::claude_tui::hook_server::hook_receiver_router_with_state(
                crate::services::claude_tui::hook_server::HookServerState::new(),
            );
            let executor = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut responses = Vec::new();
            let trace = capture(|| {
                for event in ["UserPromptSubmit", "Stop"] {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let mut socket = loop {
                        match listener.accept() {
                            Ok((socket, _)) => break socket,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                assert!(
                                    std::time::Instant::now() < deadline,
                                    "ordered HTTP transport missing"
                                );
                                std::thread::sleep(std::time::Duration::from_millis(5));
                            }
                            Err(e) => panic!("accept ordered HTTP: {e}"),
                        }
                    };
                    // Accepted sockets can inherit the listener's nonblocking mode on macOS.
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                        .unwrap();
                    let mut encoded = Vec::new();
                    let (head_end, length) = loop {
                        let mut chunk = [0; 4096];
                        let n = socket.read(&mut chunk).unwrap();
                        assert!(n > 0);
                        encoded.extend_from_slice(&chunk[..n]);
                        if let Some(end) = encoded.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&encoded[..end]);
                            let length: usize = head
                                .lines()
                                .find_map(|l| {
                                    let (key, value) = l.split_once(':')?;
                                    key.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse().unwrap())
                                })
                                .unwrap();
                            if encoded.len() >= end + 4 + length {
                                break (end + 4, length);
                            }
                        }
                    };
                    let head = String::from_utf8_lossy(&encoded[..head_end]);
                    let uri = head
                        .lines()
                        .next()
                        .unwrap()
                        .split_whitespace()
                        .nth(1)
                        .unwrap();
                    assert_eq!(uri, format!("/hooks/codex/{event}?session_id={native_id}"));
                    let mut request = axum::http::Request::builder().method("POST").uri(uri);
                    for line in head.lines().skip(1).filter(|l| !l.is_empty()) {
                        let (name, value) = line.split_once(':').unwrap();
                        request = request.header(name.trim(), value.trim());
                    }
                    let request = request
                        .body(axum::body::Body::from(
                            encoded[head_end..head_end + length].to_vec(),
                        ))
                        .unwrap();
                    assert!(request.headers().contains_key(BINDING_HEADER));
                    assert!(
                        request
                            .headers()
                            .contains_key("x-agentdesk-relay-request-id")
                    );
                    let response = executor.block_on(app.clone().oneshot(request)).unwrap();
                    assert_eq!(response.status(), axum::http::StatusCode::ACCEPTED);
                    let body = executor
                        .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
                        .unwrap();
                    responses.push(serde_json::from_slice::<Value>(&body).unwrap());
                    write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                    socket.write_all(&body).unwrap();
                }
            });
            binding_events::set_test_root(None);
            SOURCE_MODE_TEST.with(|m| m.set(None));
            (trace, responses)
        });
        let rendered = crate::services::claude_tui::hook_bundle::render_codex_hook_config_override(
            &crate::services::claude_tui::hook_bundle::HookBundleConfig {
                endpoint,
                provider: "codex".into(),
                session_id: "stable-not-native".into(),
                agentdesk_exe: "/synthetic/agentdesk".into(),
            },
        );
        for event in ["UserPromptSubmit", "Stop"] {
            let event_rendered = &rendered[rendered.find(&format!("{event}=[")).unwrap()..];
            let start = event_rendered.find("command=").unwrap() + "command=".len();
            let end = event_rendered[start..].find(",timeout=").unwrap() + start;
            let command: String = serde_json::from_str(&event_rendered[start..end]).unwrap();
            let shell = std::process::Command::new("/bin/bash")
                .args(["-c", &format!("set -- {command}; printf '%s\\0' \"$@\"")])
                .output()
                .unwrap();
            assert!(shell.status.success());
            let args: Vec<String> = shell
                .stdout
                .split(|b| *b == 0)
                .filter(|v| !v.is_empty())
                .map(|v| String::from_utf8(v.to_vec()).unwrap())
                .collect();
            let mut native_payload = payload.clone();
            native_payload["session_id"] = json!(id);
            crate::services::claude_tui::hook_relay::run_rendered_codex_hook_for_test(
                &args,
                &serde_json::to_vec(&native_payload).unwrap(),
            );
        }
        let (trace, responses) = server.join().unwrap();
        assert_eq!(
            trace.contains("ObservationOnly"),
            mode == CodexSourceMode::Shadow
        );
        if mode == CodexSourceMode::Shadow {
            assert!(trace.contains("candidate"));
        }
        assert!(!trace.contains("SYNTHETIC_PRIVATE_PROMPT"));
        if let Some(expected) = &baseline {
            assert_eq!(
                &responses, expected,
                "mode must not change HTTP/routing/refusal"
            );
        } else {
            baseline = Some(responses);
        }
        assert_eq!(
            format!("{:?}", dedupe::peek_tmux_runtime_binding(tmux)),
            binding_before
        );
        for (file, bytes, modified) in &before {
            assert_eq!(&std::fs::read(file).unwrap(), bytes);
            assert_eq!(
                &std::fs::metadata(file).unwrap().modified().unwrap(),
                modified
            );
        }
        assert_eq!(tree(sessions.path()), native_before);
        assert!(!watch.has_changed().unwrap());
        assert!(
            binding_events::binding_events_since(42, 0)
                .unwrap()
                .is_empty()
        );
    }

    std::fs::write(&path, "").unwrap();
    assert!(route(Some(id.as_str()), CodexSourceMode::Shadow, &headers).contains("pending"));
    std::fs::write(&path, format!("{}\n",json!({"type":"session_meta","payload":{"id":id,"source":{"subagent":{}},"cwd":"/synthetic"}}))).unwrap();
    assert!(route(Some(id.as_str()), CodexSourceMode::Shadow, &headers).contains("rejected"));
    std::fs::write(
        &path,
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":id,"source":"cli","cwd":"/synthetic"}})
        ),
    )
    .unwrap();
    std::fs::write(
        session_host::session_temp_path(tmux, "spawn_nonce"),
        "stale",
    )
    .unwrap();
    assert!(route(Some(id.as_str()), CodexSourceMode::Shadow, &headers).contains("rejected"));
    std::fs::write(
        session_host::session_temp_path(tmux, "spawn_nonce"),
        &prepared.context.execution_nonce,
    )
    .unwrap();
    let log_dir = runtime.path().join("binding_events");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log = log_dir.join("42.log");
    let history = binding_events::BindingEvent {
        seq: 1,
        channel_id: 42,
        provider: "codex".into(),
        tmux_session: tmux.into(),
        execution_nonce: Some(prepared.context.execution_nonce.clone()),
        old: None,
        new: binding_events::BindingTarget::Rejected {
            payload_session_id: id.clone(),
            payload_transcript_path: None,
            reason: "synthetic".into(),
        },
        cause: binding_events::BindingCause::Clear,
        parent_hint: None,
        evidence: binding_events::BindingEvidence {
            hook_event: Some("session_start".into()),
            received_at: chrono::Utc::now(),
        },
        committed_at: chrono::Utc::now(),
    };
    std::fs::write(
        &log,
        format!("{}\n", serde_json::to_string(&history).unwrap()),
    )
    .unwrap();
    assert!(route(Some(id.as_str()), CodexSourceMode::Shadow, &headers).contains("ineligible"));
    std::fs::write(&log, "corrupt\n").unwrap();
    assert!(route(Some(id.as_str()), CodexSourceMode::Shadow, &headers).contains("ineligible"));
    std::fs::write(&log, "").unwrap();

    // A legacy pane cannot gain first UPS proof merely because the process is in shadow.
    let mut legacy = prepared.context.clone();
    legacy.source_policy = None;
    std::fs::write(&prepared.path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    headers.insert(
        BINDING_HEADER,
        HookBindingEnvelope {
            context: CapturedContext::Captured(legacy.into()),
            observed: Default::default(),
        }
        .encode()
        .unwrap()
        .parse()
        .unwrap(),
    );
    let trace = route(Some(id.as_str()), CodexSourceMode::Shadow, &headers);
    assert!(trace.contains("ineligible"), "{trace}");
    binding_events::set_test_root(None);
    dedupe::reset_state_for_tests();
}

#[path = "source_observation_tests/codex_launch_cause.rs"]
mod codex_launch_cause;

#[test]
fn additive_launch_context_round_trips_with_the_schema_one_old_parser() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct OldContext {
        schema: u32,
        provider: String,
        created_at: chrono::DateTime<chrono::Utc>,
        execution_nonce: String,
        tmux_session: String,
        channel_id: Option<u64>,
        owner_runtime_root: String,
        host: Option<String>,
        expected_native_session_id: Option<String>,
        launch_mode: String,
        provider_root: Option<PathBuf>,
    }
    let (_runtime, _guards) = binding_context::tests::fixture();
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        "compat-context",
        Some(42),
        None,
        false,
        Some("/synthetic/sessions".into()),
        (Some(digest("한글\nargv")), Some("shadow".into())),
    )
    .unwrap();
    let bytes = std::fs::read(&prepared.path).unwrap();
    let old: OldContext = serde_json::from_slice(&bytes).unwrap();
    let old_json = serde_json::to_value(old).unwrap();
    let new_from_old: binding_context::BindingContext =
        serde_json::from_value(old_json.clone()).unwrap();
    assert_eq!(new_from_old.first_prompt_digest, None);
    assert_eq!(new_from_old.source_policy, None);
    let mut expected = serde_json::to_value(&prepared.context).unwrap();
    expected
        .as_object_mut()
        .unwrap()
        .remove("first_prompt_digest");
    expected.as_object_mut().unwrap().remove("source_policy");
    assert_eq!(old_json, expected);
    assert_eq!(
        serde_json::from_slice::<binding_context::BindingContext>(&bytes).unwrap(),
        prepared.context
    );
    assert_eq!(serde_json::to_value(&new_from_old).unwrap(), old_json);
}
