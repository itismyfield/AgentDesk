use crate::services::discord::commands::stop::run_slash_stop;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_stop::claude_stop_delivery::claude_tui_stop_pane_evidence;
use crate::services::discord::turn_stop::codex_stop_delivery::{
    HerdrDelivery, HerdrNotSent, HerdrStop,
};
use crate::services::discord::turn_stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
use crate::services::discord::turn_stop::codex_stop_delivery_test_support::{
    Case, Switch, capture_stop_events,
};
use crate::services::discord::turn_stop::stop_host::tests::Fixture;
use crate::services::provider::ProviderKind;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};
use crate::services::tui_prompt_dedupe as dedupe;
use crate::test_support::wait::{WAIT_CAP, join_within};
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, atomic::Ordering};

macro_rules! claude_capture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../../tests/fixtures/tui_input/claude-2.1.293-",
            $name,
            ".txt"
        ))
    };
}

struct HerdrStrips {
    backend: PathBuf,
    reads: Arc<std::sync::Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HerdrStrips {
    fn over(rig: &HerdrRig) -> Self {
        let front = rig.socket().to_path_buf();
        let backend = front.with_extension("rig");
        std::fs::rename(&front, &backend).unwrap();
        let listener = UnixListener::bind(&front).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let reads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (stopped, rig_socket, log) = (stop.clone(), backend.clone(), reads.clone());
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                let Ok((client, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                };
                relay(client, &rig_socket, &log);
            }
        });
        Self {
            backend,
            reads,
            stop,
            thread: Some(thread),
        }
    }
}

fn relay(client: UnixStream, rig_socket: &Path, reads: &std::sync::Mutex<Vec<String>>) {
    let _ = client.set_nonblocking(false);
    let _ = client.set_read_timeout(Some(std::time::Duration::from_secs(3)));
    let mut writer = client.try_clone().unwrap();
    let mut reader = BufReader::new(client);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let Ok(request) = serde_json::from_str::<serde_json::Value>(&line) else {
        return;
    };
    if request["method"] == "pane.read" {
        let id = format!("\"id\":{}", request["id"]);
        let line = line.trim_end().replacen(&id, "\"id\":\"ID\"", 1);
        reads.lock().unwrap().push(line);
    }
    let mut rig = UnixStream::connect(rig_socket).unwrap();
    rig.write_all(line.as_bytes()).unwrap();
    let _ = rig.shutdown(Shutdown::Write);
    let mut reply = String::new();
    let _ = rig.read_to_string(&mut reply);
    if request["method"] == "pane.read" && !reply.trim().is_empty() {
        let ansi = request["params"]["format"] == "ansi";
        let mut answer: serde_json::Value = serde_json::from_str(&reply).unwrap();
        let text = &mut answer["result"]["read"]["text"];
        if let Some(styled) = text.as_str() {
            *text = json!(match ansi {
                true => styled.replace('\n', "\r\n"),
                false => crate::services::codex_tui::input::strip_ansi_escape_sequences(styled),
            });
        }
        answer["result"]["read"]["format"] = json!(if ansi { "ansi" } else { "text" });
        reply = format!("{answer}\n");
    }
    let _ = writer.write_all(reply.as_bytes());
    let _ = writer.shutdown(Shutdown::Write);
    let _ = reader.read_to_end(&mut Vec::new());
}

impl Drop for HerdrStrips {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            join_within(thread, WAIT_CAP);
        }
        let _ = std::fs::remove_file(&self.backend);
    }
}

enum Edit<'a> {
    Append(&'a [u8]),
    Replace(&'a [u8]),
    Fresh(fn() -> String),
}

fn stop_over(
    pool: &sqlx::PgPool,
    root: &Path,
    runtime: &tokio::runtime::Runtime,
    provider: ProviderKind,
    n: u64,
    screen: &str,
    edit: Edit<'_>,
) -> (&'static str, usize, Vec<String>) {
    let case = runtime.block_on(Case::new(make, pool, root, provider, n));
    let fresh;
    let (append, bytes) = match edit {
        Edit::Append(bytes) => (true, bytes),
        Edit::Replace(bytes) => (false, bytes),
        Edit::Fresh(rows) => {
            fresh = rows();
            (true, fresh.as_bytes())
        }
    };
    let mut transcript = std::fs::OpenOptions::new()
        .append(append)
        .write(!append)
        .truncate(!append)
        .open(&case.path)
        .unwrap();
    transcript.write_all(bytes).unwrap();
    let _registry = case.rig.registry_on_this_thread();
    let strips = HerdrStrips::over(&case.rig);
    case.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":screen,"revision":3,"truncated":false}}));
    let reply = runtime.block_on(run_slash_stop(&case.shared, &case.provider, case.channel));
    let text = reply.text();
    runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
    let reads = strips.reads.lock().unwrap().clone();
    (text, case.escapes(), reads)
}

fn with_pool(check: impl FnOnce(&sqlx::PgPool, &Path, &tokio::runtime::Runtime)) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fx = Fixture::new();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _switch = Switch::on();
    let root = tempfile::tempdir().unwrap();
    let _log = TestBindingRoot::enter(Some(root.path()));
    let db = runtime.block_on(crate::db::test_postgres_db::TestPostgresDb::create());
    let pool = runtime.block_on(db.connect_and_migrate());
    check(&pool, root.path(), &runtime);
    assert!(fx.take_calls().is_empty(), "no tmux call on a Herdr stop");
    runtime.block_on(pool.close());
    runtime.block_on(db.drop());
}

#[test]
fn slash_stop_recovers_cancelled_herdr_queue_with_exact_end_evidence() {
    use crate::services::discord::queue_io::cancel_backstop_test_support::KickoffCompletion;
    use crate::services::discord::zombie_foreground_release::cancel_backstop_test_support::install_release_pause;
    use crate::services::discord::{self, inflight, mailbox_finish::MailboxLookup};
    use crate::services::provider::CancelToken;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
    use crate::services::session_host::herdr_socket_rig_tests::PROVIDER;
    use crate::services::turn_orchestrator::{Intervention, InterventionMode, TokenFinish};
    use crate::test_support::wait::await_within;
    use poise::serenity_prelude::{MessageId, UserId};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Evidence {
        Live,
        ForeignEnd,
        UnreadableInflight,
        OwnEnd,
        ExecutionGone,
        ReplacedSource,
        ReplacedToken,
    }

    with_pool(|pool, root, runtime| {
        let check = async {
            use Evidence::*;
            use ProviderKind::{Claude, Codex};
            let cases = [
                (Codex, Live),
                (Codex, ForeignEnd),
                (Codex, UnreadableInflight),
                (Codex, OwnEnd),
                (Claude, OwnEnd),
                (Codex, ExecutionGone),
                (Codex, ReplacedSource),
                (Codex, ReplacedToken),
            ];
            for (i, (kind, evidence)) in cases.into_iter().enumerate() {
                let case = Case::new(make, pool, root, kind, 945 + i as u64).await;
                let (shared, provider, channel) = (&case.shared, &case.provider, case.channel);
                let _registry = case.rig.registry_on_this_thread();
                let kickoff = KickoffCompletion::install(channel);
                let mailbox = shared.mailbox(channel);
                let queued = [(channel.get() + 2, "first"), (channel.get() + 3, "second")];
                let generation = discord::runtime_store::process_generation();
                mailbox
                    .replace_queue(
                        queued
                            .iter()
                            .map(|&(id, text)| Intervention {
                                author_id: UserId::new(7),
                                author_is_bot: false,
                                message_id: MessageId::new(id),
                                queued_generation: generation,
                                source_message_ids: vec![MessageId::new(id)],
                                source_message_queued_generations: Vec::new(),
                                source_text_segments: Vec::new(),
                                text: text.into(),
                                mode: InterventionMode::Soft,
                                created_at: std::time::Instant::now(),
                                reply_context: None,
                                has_reply_boundary: false,
                                merge_consecutive: false,
                                pending_uploads: Vec::new(),
                            })
                            .collect(),
                        discord::queue_persistence_context(shared, provider, channel),
                    )
                    .await;
                case.token.cancelled.store(true, Ordering::Release);
                discord::increment_global_active(shared, "cancelled Herdr fixture");
                let inflight_root = inflight::inflight_runtime_root().unwrap();
                let row = inflight::inflight_state_path(&inflight_root, provider, channel.get());
                std::fs::create_dir_all(row.parent().unwrap()).unwrap();
                if evidence == UnreadableInflight {
                    std::fs::write(&row, "torn inflight record").unwrap();
                }
                if *provider == Claude {
                    let at = chrono::Utc::now();
                    let start = HerdrTurnStart::at_end_of(
                        &case.record.execution_nonce,
                        &case.path,
                        Some(at),
                    );
                    assert!(
                        case.token
                            .herdr_interrupt_state()
                            .unwrap()
                            .record_turn_start(start)
                    );
                    let mut source = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&case.path)
                        .unwrap();
                    writeln!(source, "{}", json!({"type":"user","timestamp":at,"message":{"role":"user","content":"own prompt"}})).unwrap();
                    writeln!(
                        source,
                        "{}",
                        json!({"type":"result","subtype":"success","result":"answer"})
                    )
                    .unwrap();
                } else if let ForeignEnd | UnreadableInflight | OwnEnd | ReplacedSource
                | ReplacedToken = evidence
                {
                    let id = if evidence == ForeignEnd {
                        "turn-b"
                    } else {
                        "turn-a"
                    };
                    let mut source = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&case.path)
                        .unwrap();
                    writeln!(
                        source,
                        "{}",
                        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id}})
                    )
                    .unwrap();
                }
                if evidence == ReplacedSource {
                    let replacement = case.path.with_extension("replacement");
                    std::fs::copy(&case.path, &replacement).unwrap();
                    std::fs::rename(replacement, &case.path).unwrap();
                }
                if evidence == ExecutionGone {
                    case.rig.show_panes(&[]);
                    case.rig.exists(PROVIDER, false);
                }

                let reply = run_slash_stop(shared, provider, channel).await;
                let mut expected = case.token.clone();
                if evidence == ReplacedToken {
                    let pause = install_release_pause(channel);
                    let ((), successor) =
                        tokio::join!(reply.finish(shared, provider, channel), async {
                            pause.wait(WAIT_CAP).await;
                            let settled = discord::mailbox_finish_judged_turn(
                                shared,
                                provider,
                                channel,
                                Some(&case.token),
                                MailboxLookup::Peek,
                            )
                            .await;
                            assert!(matches!(settled, TokenFinish::Finished(_)));
                            let successor = Arc::new(CancelToken::new());
                            assert!(
                                mailbox
                                    .try_start_turn(
                                        successor.clone(),
                                        UserId::new(7),
                                        MessageId::new(channel.get() + 4)
                                    )
                                    .await
                            );
                            successor.cancelled.store(true, Ordering::Release);
                            pause.release();
                            successor
                        });
                    expected = successor;
                } else {
                    reply.finish(shared, provider, channel).await;
                }
                let released = matches!(evidence, OwnEnd | ExecutionGone | UnreadableInflight);
                let after = mailbox.snapshot().await;
                assert_eq!(after.cancel_token.is_none(), released, "{evidence:?}");
                if let Some(current) = after.cancel_token {
                    assert!(Arc::ptr_eq(&current, &expected), "{evidence:?}");
                }
                let custody: Vec<_> = after
                    .intervention_queue
                    .iter()
                    .map(|item| (item.source_message_ids[0].get(), item.text.as_str()))
                    .collect();
                assert_eq!(custody, queued, "{evidence:?}");
                assert_eq!(
                    kickoff.started_requests(),
                    usize::from(released),
                    "{evidence:?}"
                );
                assert!(case.rig.sends().is_empty(), "{evidence:?}");
                assert!(
                    case.rig
                        .requests()
                        .iter()
                        .all(|r| !r["method"].as_str().unwrap().ends_with(".close"))
                );
            }
        };
        runtime.block_on(await_within(check, WAIT_CAP));
    });
}

fn sent() -> &'static str {
    HerdrStop::Requested(HerdrDelivery::Sent).reply()
}

fn idle() -> &'static str {
    HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Idle)).reply()
}

#[test]
fn claude_stop_uses_current_foreground_evidence() {
    use crate::services::claude_tui::activity::{self, Background, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::{PostToolUse, PreToolUse};

    let unread = HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved)).reply();
    with_pool(|pool, root, runtime| {
        let mut writes = Vec::new();
        for (n, screen) in [(802, "wrapped"), (803, "background"), (804, "unread")] {
            let (logs, _capture) = capture_stop_events();
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 15"}},
                    {"type":"tool_use","id":"bg","name":"Bash","input":{"command":"sleep 60","run_in_background":true}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            case.claude_tool_hook(PreToolUse, "bg");
            let snapshot = activity::observe(&case.owner.logical_key);
            assert_eq!(snapshot.foreground, Foreground::Tool);
            let _registry = case.rig.registry_on_this_thread();
            if screen == "background" {
                case.append_claude_row(json!({
                    "type":"progress","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "parentToolUseID":"fg","data":{"type":"bash_progress","elapsedTimeSeconds":1}
                }));
                assert_eq!(
                    activity::observe_for_stop(&case.owner.logical_key).foreground,
                    Foreground::Tool
                );
                case.claude_tool_hook(PostToolUse, "fg");
                assert_eq!(
                    activity::observe_for_stop(&case.owner.logical_key).foreground,
                    Foreground::Unknown
                );
                case.append_claude_row(json!({
                    "type":"user","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"tool_result","tool_use_id":"fg","content":"done"}]}
                }));
                let snapshot = activity::observe(&case.owner.logical_key);
                assert_eq!(snapshot.foreground, Foreground::Unknown);
                assert_eq!(snapshot.background, Background::ChildPending);
                case.screen(true);
            } else if screen == "unread" {
                case.rig.answer("pane.read", json!({"type":"ok"}));
            } else {
                let wrapped = "⏺ Bash(sleep 15)\n  ⎿  Running\n✽ Running a long foreground\n  command… (3s · esc to\n  interrupt)\n─\n❯\n─";
                assert!(!claude_tui_stop_pane_evidence(wrapped).1);
                case.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":wrapped,"revision":3,"truncated":false}}));
            }
            let reply =
                runtime.block_on(run_slash_stop(&case.shared, &case.provider, case.channel));
            let text = reply.text();
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            writes.push(case.escapes());
            if screen == "unread" {
                assert_eq!(text, unread);
                assert!(logs.lock().unwrap().iter().any(|event| {
                    event.contains("herdr_stop_unobserved")
                        && event.contains(&format!("{:?}", "unread=\"screen\""))
                }));
            }
        }
        assert_eq!(writes, [1, 0, 0]);
    });
}

fn user_stop(case: &Case, runtime: &tokio::runtime::Runtime, surface: &'static str) -> HerdrStop {
    use crate::services::discord::turn_stop::judged_stop::begin_slash_stop;
    use crate::services::discord::turn_stop::{CommandStop, begin_user_stop};

    let _registry = case.rig.registry_on_this_thread();
    let stop = if surface == "/stop" {
        runtime
            .block_on(begin_slash_stop(&case.shared, &case.provider, case.channel))
            .0
    } else {
        runtime.block_on(begin_user_stop(
            &case.shared,
            &case.provider,
            case.channel,
            true,
            surface,
        ))
    };
    let CommandStop::Herdr(stop) = stop else {
        panic!(
            "{surface} did not select the Herdr owner for {}",
            case.channel
        );
    };
    stop
}

#[test]
fn herdr_stop_interrupts_the_submitted_claude_stream_with_an_empty_composer() {
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::{
        PostToolUse, PreToolUse, Stop, UserPromptSubmit,
    };
    use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
    use serde_json::Value;

    let captured: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/hook_payload/claude-2.1.283.json"
    ))
    .unwrap();
    let interactive = captured["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["name"] == "tui_startup_clear_compact_exit")
        .unwrap();
    let event = |name: &str| {
        interactive["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["event"] == name)
            .unwrap()
    };
    let submit = event("UserPromptSubmit");
    let stop = event("Stop");
    assert_eq!(submit["transcript_exists_at_hook"], false);
    assert_eq!(submit["payload"]["prompt_id"], stop["payload"]["prompt_id"]);
    let transcript = include_str!("../../../../tests/fixtures/tui_input/claude-2.1.283.jsonl");
    let mut rows = transcript
        .lines()
        .map(|row| serde_json::from_str::<Value>(row).unwrap());
    let (mut enqueue, mut user) = (rows.next().unwrap(), rows.next().unwrap());
    assert_ne!(user["promptId"], user["uuid"]);
    enqueue["sessionId"] = json!("parent");
    user["sessionId"] = json!("parent");
    user["message"]["content"] = json!("Run a 90-second foreground sleep");
    let busy = "⏺ Running 90-second foreground sleep command (15s)\n  ⎿  $ python3 -c \"import time; time.sleep(90)\" (15s)\n  (ctrl+b to run in background)\n✻ Gesticulating… (18s · ↓ 543 tokens)\n────────\n❯\n────────";
    let code_mode =
        include_str!("../../../../tests/fixtures/tui_input/claude-2.1.328-code-mode-tool.txt");
    let quiet = "────────\n❯\n────────";
    assert!(crate::services::tmux_common::tmux_capture_indicates_claude_tui_prompt_marker(busy));
    with_pool(|pool, root, runtime| {
        for (n, surface, mode, screen, expected) in [
            (834, "!stop", "first", busy, Foreground::Tool),
            (835, "/stop", "before-flush", busy, Foreground::Tool),
            (836, "!stop", "post", quiet, Foreground::Unknown),
            (837, "!stop", "final-stop", quiet, Foreground::Unknown),
            (
                838,
                "/stop",
                "continuing-stop",
                code_mode,
                Foreground::Generating,
            ),
            (839, "/stop", "orphan", quiet, Foreground::Unknown),
            (840, "!stop", "restart", quiet, Foreground::Unknown),
            (841, "/stop", "wrong-id", quiet, Foreground::Unknown),
            (842, "!stop", "no-id", quiet, Foreground::Unknown),
            (843, "/stop", "wrong-source", quiet, Foreground::Unknown),
            (844, "/stop", "stop-before-pin", quiet, Foreground::Unknown),
            (
                845,
                "/stop",
                "stop-before-user-flush",
                quiet,
                Foreground::Unknown,
            ),
        ] {
            let before_pin = matches!(mode, "first" | "stop-before-pin");
            let case = if before_pin {
                runtime.block_on(Case::unwritten_claude(make, pool, root, n))
            } else {
                runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n))
            };
            let session = &case.owner.logical_key;
            let start = HerdrTurnStart::at_end_of(
                &case.record.execution_nonce,
                &case.path,
                Some(chrono::Utc::now()),
            );
            assert!(
                case.token
                    .herdr_interrupt_state()
                    .unwrap()
                    .record_turn_start(start)
            );
            let payload = |event: &Value| {
                let mut payload = event["payload"].clone();
                payload["session_id"] = json!("parent");
                payload["transcript_path"] = json!(case.path);
                payload["prompt_id"] = user["promptId"].clone();
                payload
            };
            let hook = |kind, payload: &Value, continuing| {
                activity::deliver_hook_payload_for_tests(session, kind, payload, continuing);
            };
            let mut submitted = payload(submit);
            match mode {
                "wrong-id" => submitted["prompt_id"] = user["uuid"].clone(),
                "wrong-source" => {
                    submitted["transcript_path"] = json!(case.path.with_extension("old"))
                }
                "no-id" => {
                    submitted.as_object_mut().unwrap().remove("prompt_id");
                }
                _ => {}
            }
            if mode == "stop-before-user-flush" {
                activity::deliver_hook_for_tests(session, UserPromptSubmit, None);
                assert_eq!(
                    activity::observe_for_stop(session).foreground,
                    Foreground::Generating
                );
            }
            if !matches!(mode, "post" | "orphan") {
                if before_pin {
                    assert!(!case.path.exists());
                }
                hook(UserPromptSubmit, &submitted, false);
                if mode == "stop-before-user-flush" {
                    hook(Stop, &payload(stop), false);
                    assert_eq!(
                        activity::observe_for_stop(session).foreground,
                        Foreground::Generating
                    );
                } else {
                    assert!(!matches!(
                        activity::observe_for_stop(session).foreground,
                        Foreground::Generating | Foreground::Tool
                    ));
                }
                if mode == "stop-before-pin" {
                    hook(Stop, &payload(stop), false);
                    hook(UserPromptSubmit, &submitted, false);
                }
            }
            if before_pin {
                std::fs::write(&case.path, format!("{enqueue}\n")).unwrap();
                activity::bind_source_for_tests(session);
            } else {
                case.append_claude_row(enqueue.clone());
            }
            let mut row = user.clone();
            row["timestamp"] = json!(chrono::Utc::now());
            case.append_claude_row(row);
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent",
                "message":{"content":[{"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}]}
            }));
            let metadata = || json!({"type":"permission-mode","permissionMode":"default","sessionId":"parent"});
            case.append_claude_row(metadata());
            if matches!(
                mode,
                "first" | "before-flush" | "final-stop" | "continuing-stop" | "restart"
            ) {
                assert_eq!(
                    activity::observe_for_stop(session).foreground,
                    Foreground::Generating,
                    "{mode}"
                );
            }
            let mut tool = payload(submit);
            tool["hook_event_name"] = json!("PreToolUse");
            tool["tool_use_id"] = json!("fg");
            tool["tool_name"] = json!("Bash");
            tool["tool_input"] = json!({"command":"sleep 90"});
            if matches!(mode, "first" | "before-flush" | "post" | "restart") {
                hook(PreToolUse, &tool, false);
                assert_eq!(
                    activity::observe_for_stop(session).foreground,
                    Foreground::Tool,
                    "{mode}"
                );
            }
            match mode {
                "post" => {
                    tool["hook_event_name"] = json!("PostToolUse");
                    hook(PostToolUse, &tool, false);
                }
                "final-stop" => {
                    hook(Stop, &payload(stop), false);
                    case.append_claude_row(metadata());
                    hook(UserPromptSubmit, &submitted, false);
                }
                "continuing-stop" => {
                    hook(Stop, &payload(stop), true);
                    case.append_claude_row(json!({
                        "type":"system","subtype":"stop_hook_summary","preventedContinuation":true,
                        "sessionId":"parent"
                    }));
                    assert_eq!(
                        crate::services::tui_turn_state::observe_claude_jsonl_turn_state(
                            &case.path
                        ),
                        crate::services::tui_turn_state::TuiTurnState::Idle,
                    );
                }
                "stop-before-pin" | "stop-before-user-flush" => {
                    assert_eq!(
                        activity::observe_for_stop(session).foreground,
                        Foreground::Unknown
                    );
                    hook(UserPromptSubmit, &submitted, false);
                }
                "restart" => activity::forget_for_tests(session),
                _ => {}
            }
            activity::advance_clock_for_tests(session, chrono::Duration::seconds(31));
            assert_eq!(
                activity::observe_for_stop(session).foreground,
                expected,
                "{mode}"
            );
            let sent = matches!(expected, Foreground::Generating | Foreground::Tool);
            case.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":screen,"revision":3,"truncated":false}}));
            let delivery = if sent {
                HerdrDelivery::Sent
            } else {
                HerdrDelivery::NotSent(HerdrNotSent::Idle)
            };
            assert_eq!(
                user_stop(&case, runtime, surface),
                HerdrStop::Requested(delivery),
                "{mode}"
            );
            assert_eq!(case.escapes(), usize::from(sent), "{mode}");
        }
    });
}

#[test]
fn herdr_slash_stop_keeps_a_prompt_submitted_during_a_pending_claude_switch() {
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::UserPromptSubmit;
    use crate::services::tui_prompt_dedupe::binding_events as events;

    with_pool(|pool, root, runtime| {
        for (n, cause) in [
            (1_408, events::BindingCause::Clear),
            (1_409, events::BindingCause::Fork),
        ] {
            let mut case = runtime.block_on(Case::unwritten_claude(make, pool, root, n));
            let session = &case.owner.logical_key;
            std::fs::write(
                &case.path,
                format!("{}\n", json!({"type":"mode","sessionId":"parent"})),
            )
            .unwrap();
            activity::bind_source_for_tests(session);
            let old = dedupe::runtime_binding_for_tmux_session(session).unwrap();
            let path = case.path.with_file_name("fresh.jsonl");
            let next = path.to_str().unwrap();
            let now = chrono::Utc::now();
            let signal = events::HookSignal {
                event: "session_start".into(),
                source: Some(
                    if cause == events::BindingCause::Clear {
                        "clear"
                    } else {
                        "fork"
                    }
                    .into(),
                ),
                transcript_path: Some(next.into()),
                received_at: now,
                published_at: Some(now),
            };
            let proposal = events::Proposal {
                channel_id: case.channel.get(),
                provider: "claude",
                tmux_session: session,
                session_id: Some("fresh"),
                path: next,
                replaced: Some((old.output_path.as_str(), old.session_id.as_deref())),
                cause: events::CauseSource::Hook(cause),
                hook: Some(&signal),
            };
            assert_eq!(
                events::record_pending(&proposal).unwrap(),
                events::PendingRecord::Recorded
            );
            assert_eq!(
                dedupe::runtime_binding_for_tmux_session(session)
                    .unwrap()
                    .session_id
                    .as_deref(),
                Some("parent")
            );
            assert!(!path.exists());
            activity::deliver_hook_payload_for_tests(
                session,
                UserPromptSubmit,
                &json!({
                    "session_id":"fresh","transcript_path":path,"prompt_id":"fresh-prompt"
                }),
                false,
            );
            assert_eq!(
                activity::observe_for_stop(session).foreground,
                Foreground::Unknown
            );

            std::fs::write(
                &path,
                format!("{}\n", json!({"type":"mode","sessionId":"fresh"})),
            )
            .unwrap();
            let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
                &std::fs::metadata(&path).unwrap(),
            );
            let source = events::SourceId {
                session_id: "fresh".into(),
                path: path.clone(),
                dev,
                ino,
            };
            assert_eq!(
                events::record_verified(&proposal, &source).unwrap(),
                events::Committed::Appended
            );
            dedupe::register_tmux_runtime_binding(
                session,
                dedupe::TuiRuntimeBinding {
                    session_id: Some("fresh".into()),
                    output_path: next.into(),
                    ..old
                },
            );
            case.path = path;
            case.append_claude_row(json!({"type":"user","uuid":"fresh-row","promptId":"fresh-prompt","sessionId":"fresh",
                "timestamp":chrono::Utc::now(),"message":{"role":"user","content":"go"}}));
            activity::advance_clock_for_tests(session, chrono::Duration::seconds(31));
            assert_eq!(
                activity::observe_for_stop(session).foreground,
                Foreground::Generating,
                "{cause:?}"
            );
            assert_eq!(
                user_stop(&case, runtime, "/stop"),
                HerdrStop::Requested(HerdrDelivery::Sent),
                "{cause:?}"
            );
            assert_eq!(case.escapes(), 1, "{cause:?}");
        }
    });
}

#[test]
fn herdr_text_stop_escapes_streaming_without_recognizable_foreground_chrome() {
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::{PreToolUse, Stop};
    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

    let wrapped = "⏺ Bash(sleep 90)\n  ⎿  Running\n✽ Running a long foreground\n  command… (31s · esc to\n  interrupt)\n─\n❯\n─";
    assert!(!claude_tui_stop_pane_evidence(wrapped).1);
    with_pool(|pool, root, runtime| {
        for (n, screen, state, keys) in [
            (826, wrapped, TuiTurnState::Streaming, 1),
            (827, "─\n❯ my draft\n─", TuiTurnState::Streaming, 1),
            (828, "1. Allow once\n2. Deny", TuiTurnState::Streaming, 0),
            (829, "─\n❯\n─", TuiTurnState::Idle, 0),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            activity::advance_clock_for_tests(
                &case.owner.logical_key,
                chrono::Duration::seconds(31),
            );
            let snapshot = activity::observe_for_stop(&case.owner.logical_key);
            assert_eq!(snapshot.foreground, Foreground::Tool);
            if state == TuiTurnState::Idle {
                case.append_claude_row(json!({
                    "type":"system","subtype":"turn_duration","sessionId":"parent"
                }));
                activity::deliver_hook_for_tests(&case.owner.logical_key, Stop, None);
                assert_eq!(
                    activity::observe_for_stop(&case.owner.logical_key).foreground,
                    Foreground::Idle
                );
            }
            assert_eq!(observe_claude_jsonl_turn_state(&case.path), state);
            case.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":screen,"revision":3,"truncated":false}}));
            let stop = user_stop(&case, runtime, "!stop");
            assert_eq!(
                stop.reply(),
                if keys == 1 { sent() } else { idle() },
                "case {n}"
            );
            assert_eq!(case.escapes(), keys, "case {n}");
        }
    });
}

#[test]
fn herdr_text_stop_rejects_finished_or_unwitnessed_foreground() {
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::claude_tui::hook_server::HookEventKind::{
        PostToolUse, PreToolUse, Stop, UserPromptSubmit,
    };

    use crate::services::tui_turn_state::{TuiTurnState, observe_claude_jsonl_turn_state};

    with_pool(|pool, root, runtime| {
        for (n, mode) in [
            (830, "post-before-result"),
            (831, "orphan"),
            (832, "stop-recent"),
            (833, "stop-expired"),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            let session = &case.owner.logical_key;
            if matches!(mode, "stop-recent" | "stop-expired") {
                activity::deliver_hook_for_tests(session, UserPromptSubmit, None);
                case.append_claude_row(json!({
                    "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"text","text":"Still drafting"}]}
                }));
                assert_eq!(
                    activity::observe(session).foreground,
                    Foreground::Generating
                );
                activity::deliver_hook_for_tests(session, Stop, None);
                case.append_claude_row(json!({"type":"mode","sessionId":"parent"}));
                if mode == "stop-expired" {
                    activity::advance_clock_for_tests(session, chrono::Duration::seconds(3));
                }
                case.screen(false);
            } else {
                case.append_claude_row(json!({
                    "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 90"}}]}
                }));
                if mode == "post-before-result" {
                    case.claude_tool_hook(PreToolUse, "fg");
                    assert_eq!(
                        activity::observe_for_stop(session).foreground,
                        Foreground::Tool
                    );
                }
                activity::advance_clock_for_tests(session, chrono::Duration::seconds(31));
                if mode == "post-before-result" {
                    case.claude_tool_hook(PostToolUse, "fg");
                }
            }
            assert_eq!(
                observe_claude_jsonl_turn_state(&case.path),
                TuiTurnState::Streaming,
                "{mode}"
            );
            assert_eq!(
                activity::observe_for_stop(session).foreground,
                Foreground::Unknown,
                "{mode}"
            );
            let stop = user_stop(&case, runtime, "!stop");
            assert_eq!(stop.reply(), idle(), "{mode}");
            assert_eq!(case.escapes(), 0, "{mode}");
        }
    });
}

#[test]
fn a_finished_herdr_turn_answers_a_stop_once_a_passing_transition_ends() {
    use crate::services::session_host::herdr_socket_rig_tests::NODE;
    use crate::services::tui_o::turn_mode::TestConfirmation;

    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 860));
        let (shared, provider, channel) = (&case.shared, &case.provider, case.channel);
        case.append_claude_row(json!({
            "type":"system","subtype":"turn_duration","timestamp":chrono::Utc::now(),"sessionId":"parent"
        }));
        case.screen(false);
        let finish = crate::services::discord::mailbox_finish_turn;
        let finished = runtime.block_on(finish(shared, provider, channel));
        assert!(finished.removed_token.is_some());
        let _turns = TestConfirmation::new(channel.get());
        let hosts = crate::config::session_hosts::force_for_test;
        let _hosts = hosts(Some(NODE), &[(channel.get(), NODE)]);
        let _registry = case.rig.registry_on_this_thread();

        let reply = runtime.block_on(async {
            let transition = shared.session_transition_locks.acquire(channel);
            let transition = transition.await.unwrap();
            let ended = async {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                drop(transition);
            };
            tokio::join!(run_slash_stop(shared, provider, channel), ended).0
        });

        assert_eq!(reply.text(), "중지할 활성 턴이 없어요.");
        assert_eq!(case.escapes(), 0);
    });
}

#[test]
fn claude_stop_keeps_its_turn_across_records_appended_during_the_pane_read() {
    use crate::services::claude_tui::hook_server::HookEventKind::PreToolUse;
    use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;

    type MakeTranscriptRow = fn() -> serde_json::Value;

    let progress = || json!({"type":"progress","timestamp":chrono::Utc::now(),"sessionId":"parent","data":{"type":"bash_progress","elapsedTimeSeconds":4}});
    let ended = || json!({"type":"system","subtype":"turn_duration","timestamp":chrono::Utc::now(),"sessionId":"parent"});
    let next = || json!({"type":"user","uuid":"turn-next","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"role":"user","content":"next"}});
    let cases: [(&str, MakeTranscriptRow, usize); 3] = [
        ("streaming", progress, 1),
        ("ended", ended, 0),
        ("next turn", next, 0),
    ];
    with_pool(|pool, root, runtime| {
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, row, escapes)) in cases.into_iter().enumerate() {
            let case = runtime.block_on(Case::new(
                make,
                pool,
                root,
                ProviderKind::Claude,
                806 + n as u64,
            ));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":"Bash","input":{"command":"sleep 15"}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            let _registry = case.rig.registry_on_this_thread();
            let wrapped = "⏺ Bash(sleep 15)\n  ⎿  Running\n✽ Running a long foreground\n  command… (3s · esc to\n  interrupt)\n─\n❯\n─";
            case.rig.answer("pane.read", json!({"type":"pane_read","read":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped","format":"text","text":wrapped,"revision":3,"truncated":false}}));
            let path = case.path.clone();
            case.rig.on_reply(move |call| {
                if matches!(call.request, HerdrRequest::PaneRead { .. }) {
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap();
                    writeln!(file, "{}", row()).unwrap();
                }
            });
            let reply =
                runtime.block_on(run_slash_stop(&case.shared, &case.provider, case.channel));
            case.rig.on_reply(|_| {});
            let sent = reply.text() == sent();
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            observed.push((name, case.escapes(), sent));
            expected.push((name, escapes, escapes == 1));
        }
        assert_eq!(observed, expected);
    });
}

#[test]
fn claude_stop_escapes_a_foreground_command_past_its_hook_lease() {
    use crate::services::claude_tui::activity;
    use crate::services::claude_tui::hook_server::HookEventKind::PreToolUse;

    with_pool(|pool, root, runtime| {
        for (n, name, background, nested, expected) in [
            (805, "Bash", false, false, 1),
            (820, "Agent", false, false, 1),
            (821, "Agent", true, false, 0),
            (822, "mcp__example__run", false, false, 1),
            (823, "REPL", false, true, 1),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            case.append_claude_row(json!({
                "type":"assistant","timestamp":chrono::Utc::now(),"sessionId":"parent","message":{"content":[
                    {"type":"tool_use","id":"fg","name":name,"input":{"run_in_background":background}}
                ]}
            }));
            case.claude_tool_hook(PreToolUse, "fg");
            if nested {
                case.append_claude_row(json!({
                    "type":"user","timestamp":chrono::Utc::now(),"sessionId":"parent",
                    "message":{"content":[{"type":"tool_result","tool_use_id":"fg","content":"started"}]}
                }));
            }
            let later = chrono::Duration::seconds(31);
            activity::advance_clock_for_tests(&case.owner.logical_key, later);
            if name == "Bash" || nested {
                case.append_claude_row(json!({
                    "type":"progress","timestamp":chrono::Utc::now() + later,"sessionId":"parent",
                    "parentToolUseID":"fg","data":{"type":"bash_progress","elapsedTimeSeconds":31}
                }));
            }
            let _registry = case.rig.registry_on_this_thread();
            case.screen(true);
            let reply =
                runtime.block_on(run_slash_stop(&case.shared, &case.provider, case.channel));
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            assert_eq!(case.escapes(), expected, "{name} background={background}");
        }
    });
}

#[test]
fn claude_stop_escapes_a_turn_thinking_past_its_last_record_until_its_stop_hook() {
    use crate::services::claude_tui::activity;
    use crate::services::claude_tui::hook_server::HookEventKind::{Stop, UserPromptSubmit};

    with_pool(|pool, root, runtime| {
        for (n, hooks, expected) in [
            (824, &[UserPromptSubmit][..], 1),
            (825, &[UserPromptSubmit, Stop][..], 0),
        ] {
            let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, n));
            for hook in hooks {
                activity::deliver_hook_for_tests(&case.owner.logical_key, hook.clone(), None);
            }
            let later = chrono::Duration::seconds(31);
            activity::advance_clock_for_tests(&case.owner.logical_key, later);
            let _registry = case.rig.registry_on_this_thread();
            let reply =
                runtime.block_on(run_slash_stop(&case.shared, &case.provider, case.channel));
            runtime.block_on(reply.finish(&case.shared, &case.provider, case.channel));
            assert_eq!(case.escapes(), expected, "{hooks:?}");
        }
    });
}

#[test]
fn herdr_claude_stop_follows_a_live_screen_past_a_lagging_or_unread_transcript() {
    let live =
        include_str!("../../../../tests/fixtures/tui_input/claude-2.1.328-code-mode-tool.txt");
    let footer = include_str!("../../../../tests/fixtures/tui_input/claude-2.1.311-c2-busy.txt");
    assert_eq!(claude_tui_stop_pane_evidence(live), (true, true));
    let unread = HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved)).reply();
    let reply =
        |blocks: serde_json::Value| json!({"type":"assistant","message":{"content":blocks}});
    let returned = [
        reply(json!([{"type":"tool_use","id":"t1","name":"REPL","input":{}}])),
        json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"started"}]}}),
    ];
    let mode =
        json!({"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"parent"});
    let marked = [returned[0].clone(), returned[1].clone(), mode];
    let long = [reply(
        json!([{"type":"text","text":"x".repeat(300 * 1024)}]),
    )];
    let ended = [
        long[0].clone(),
        json!({"type":"system","subtype":"turn_duration"}),
    ];
    let idle_pane = claude_capture!("idle");
    let asked = claude_capture!("submitted").replace(
        "Reply with the single word OK.",
        "[User: tester (ID: 1)] Summarize the current work.",
    );
    let said = |text: &str| idle_pane.replacen("\n─", &format!("\n⏺ {text}\n─"), 1);
    let quoted = said("It shows esc to interrupt over the current work.");
    let frame = said("It shows:\n  ✻ Thinking… (3s · esc to interrupt)");
    with_pool(|pool, root, runtime| {
        let rows: [(&str, &str, &[serde_json::Value], &str, usize); 11] = [
            ("returned tool, live", live, &returned, idle(), 0),
            ("metadata after it, live", live, &marked, idle(), 0),
            ("ended tail, live", live, &ended[1..], idle(), 0),
            ("returned tool, idle", idle_pane, &returned, idle(), 0),
            ("asked for the words", &asked, &returned, idle(), 0),
            ("quoted words", &quoted, &returned, idle(), 0),
            ("quoted frame", &frame, &ended[1..], idle(), 0),
            ("unread, footer", footer, &long, unread, 0),
            (
                "unread, spinner",
                claude_capture!("thinking"),
                &long,
                unread,
                0,
            ),
            ("unread, ended", footer, &ended, unread, 0),
            ("unread, quoted words", &quoted, &long, unread, 0),
        ];
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, screen, records, reply, escapes)) in rows.into_iter().enumerate() {
            let (logs, _capture) = capture_stop_events();
            let rows: String = records.iter().map(|record| format!("{record}\n")).collect();
            let edit = match name.starts_with("unread") {
                true => Edit::Replace(rows.as_bytes()),
                false => Edit::Append(rows.as_bytes()),
            };
            let n = 760 + n as u64;
            let seen = stop_over(pool, root, runtime, ProviderKind::Claude, n, screen, edit);
            let named = logs.lock().unwrap().iter().any(|event| {
                event.contains("herdr_stop_unobserved")
                    && event.contains(&format!("{:?}", "unread=\"turn_identity\""))
            });
            observed.push((name, seen.0, seen.1, named));
            expected.push((name, reply, escapes, reply == unread));
        }
        assert_eq!(observed, expected);
    });
}

fn code_mode_turn(context_bytes: usize) -> String {
    let prompt = json!({"type":"user","uuid":"turn-b","sessionId":"parent","timestamp":chrono::Utc::now(),"message":{"role":"user","content":"[User: tester (ID: 1)] Run a 90s foreground Bash."}});
    let context = json!({"type":"attachment","sessionId":"parent","attachment":{"type":"deferred_tools_delta","addedLines":["x".repeat(32 * 1024)]}});
    let call = json!({"type":"assistant","sessionId":"parent","message":{"content":[{"type":"tool_use","id":"t1","name":"REPL","input":{"code":"await Bash({command: 'sleep 90'})"}}]}});
    let returned = json!({"type":"user","sessionId":"parent","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"started"}]}});
    let mut rows = vec![prompt];
    rows.extend(std::iter::repeat_n(
        context,
        context_bytes.div_ceil(32 * 1024),
    ));
    rows.extend([call, returned]);
    rows.extend((1..=5).map(|s| json!({"type":"progress","timestamp":chrono::Utc::now(),"sessionId":"parent","data":{"type":"bash_progress","elapsedTimeSeconds":s}})));
    rows.iter().map(|row| format!("{row}\n")).collect()
}

#[test]
fn herdr_claude_code_mode_stop_reads_a_running_or_generating_turn() {
    let live =
        include_str!("../../../../tests/fixtures/tui_input/claude-2.1.328-code-mode-tool.txt");
    let tool = "⏺ Running 75s sleep per scenario · 4s\n  ⎿  $ python3 -c \"import time; time.sleep(75)\" (3s)\n";
    let spinner = "✽ Ideating… (Run 75s sleep per scenario · 7s ·\n  ↓ 300 tokens)";
    assert!(live.contains(tool) && live.contains(spinner));
    let generating = live
        .replace(tool, "")
        .replace(spinner, "✽ Ideating… (7s · ↓ 300 tokens)");
    assert_eq!(claude_tui_stop_pane_evidence(&generating), (true, true));
    let unread = HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved)).reply();
    let running = code_mode_turn(300 * 1024);
    let reply = r#"{"type":"assistant","sessionId":"parent","message":{"content":[{"type":"text","text":"작업"#;
    let mut written = code_mode_turn(0).into_bytes();
    written.extend_from_slice(&reply.as_bytes()[..reply.len() - 1]);
    let (_, promptless) = running.split_once('\n').unwrap();
    with_pool(|pool, root, runtime| {
        let rows = [
            (
                "tool running",
                live,
                Edit::Fresh(|| code_mode_turn(300 * 1024)),
                sent(),
                1,
            ),
            (
                "partial row",
                &generating,
                Edit::Append(&written),
                idle(),
                0,
            ),
            (
                "no prompt row",
                live,
                Edit::Replace(promptless.as_bytes()),
                unread,
                0,
            ),
        ];
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, screen, edit, reply, escapes)) in rows.into_iter().enumerate() {
            let (logs, _capture) = capture_stop_events();
            let n = 790 + n as u64;
            let seen = stop_over(pool, root, runtime, ProviderKind::Claude, n, screen, edit);
            let named = logs.lock().unwrap().iter().any(|event| {
                event.contains("herdr_stop_unobserved")
                    && event.contains(&format!("{:?}", "unread=\"turn_identity\""))
            });
            observed.push((name, seen.0, seen.1, named));
            expected.push((name, reply, escapes, reply == unread));
        }
        assert_eq!(observed, expected);
    });
}

#[test]
fn failed_herdr_stop_keeps_current_reader_and_never_sends_an_unwitnessed_key_pg() {
    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 7_193_200));
        case.rig.answer("pane.read", json!({"type":"wrong_reply"}));
        let events = case.shared.turn_completion_events.subscribe();
        let first = user_stop(&case, runtime, "!stop");
        let next = user_stop(&case, runtime, "!stop");
        assert_ne!(first.observation().delivery, "sent");
        assert_ne!(next.observation().delivery, "sent");
        assert_eq!(case.escapes(), 0);
        assert!(!case.token.cancelled.load(Ordering::Acquire));
        let mut events = events;
        assert!(events.try_recv().is_err());
        let holder = runtime.block_on(crate::services::discord::mailbox_snapshot(
            &case.shared,
            case.channel,
        ));
        assert!(
            holder
                .cancel_token
                .is_some_and(|token| Arc::ptr_eq(&token, &case.token))
        );
        case.append_claude_row(json!({"type":"assistant","sessionId":"parent",
            "message":{"content":[{"type":"text","text":"NATIVE_READER_CONTINUES"}]}}));
        case.append_claude_row(
            json!({"type":"system","subtype":"turn_duration","sessionId":"parent"}),
        );
        assert!(crate::services::tui_turn_state::jsonl_completion_scan_idle(
            &case.provider,
            &case.path
        ));
    });
}

#[test]
fn n2a_foreign_provider_binding_cannot_send_a_herdr_stop_key_pg() {
    with_pool(|pool, root, runtime| {
        let case = runtime.block_on(Case::new(make, pool, root, ProviderKind::Claude, 7_193_201));
        let _registry = case.rig.registry_on_this_thread();
        let stop = runtime.block_on(crate::services::discord::turn_stop::begin_user_stop(
            &case.shared,
            &ProviderKind::Codex,
            case.channel,
            true,
            "!stop",
        ));
        assert!(!matches!(
            stop,
            crate::services::discord::turn_stop::CommandStop::Stop(_)
        ));
        assert_eq!(case.escapes(), 0);
        assert!(!case.token.cancelled.load(Ordering::Acquire));
        let holder = runtime.block_on(crate::services::discord::mailbox_snapshot(
            &case.shared,
            case.channel,
        ));
        assert!(
            holder
                .cancel_token
                .is_some_and(|token| Arc::ptr_eq(&token, &case.token))
        );
    });
}
