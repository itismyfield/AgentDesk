//! Real Codex and Claude screens through `/stop`, the Herdr socket's `pane.read` and Escape.

use crate::services::discord::commands::stop::run_slash_stop;
use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_bridge::tmux_runtime::claude_stop_delivery::claude_tui_stop_pane_evidence;
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery::{
    HerdrDelivery, HerdrNotSent, HerdrStop,
};
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_hook_test_support::TestBindingRoot;
use crate::services::discord::turn_bridge::tmux_runtime::codex_stop_delivery_test_support::{
    Case, Switch, capture_stop_events,
};
use crate::services::discord::turn_bridge::tmux_runtime::stop_host::tests::Fixture;
use crate::services::provider::ProviderKind;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};
use crate::services::tui_prompt_dedupe as dedupe;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, atomic::Ordering};

const WORKING: &str = "\x1b[2m•\x1b[0m \x1b[1mWorking\x1b[0m \x1b[2m(3s • esc to interrupt)\x1b[0m";
/// Herdr 0.9.3's own `format: "ansi"` rendering of the 46-column Working screen, rows LF-joined.
const HERDR_RENDERED_46: &str = "\x1b[0m\x1b[2m•\x1b[0m \x1b[0m\x1b[1mWorking\x1b[0m \x1b[0m\x1b[2m(3s • esc to interrupt)\x1b[0m\n\n\x1b[0m\x1b[1m›\x1b[0m \x1b[0m\x1b[2mAsk Codex to do anything\x1b[0m\n\n  \x1b[0m\x1b[38;2;246;226;183mGPT-6.1-Sol xhigh\x1b[0m · \x1b[0m\x1b[38;2;233;144;169mweekly 50% l…\x1b[0m  ⚠ \x1b[0m\x1b[38;2;196;167;103m1\x1b[0m · \x1b[0m\x1b[1mf2\x1b[0m\n";
const PLACEHOLDER: &str = "\x1b[2mAsk Codex to do anything\x1b[0m";
const CUT_WIDTHS: [(usize, &str); 3] = [
    (
        46,
        include_str!("../../../../../tests/fixtures/tui_input/codex-status-sol-46-idle.ansi"),
    ),
    (
        80,
        include_str!("../../../../../tests/fixtures/tui_input/codex-status-sol-80-idle.ansi"),
    ),
    (
        113,
        include_str!("../../../../../tests/fixtures/tui_input/codex-status-astra-113-idle.ansi"),
    ),
];

macro_rules! claude_capture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../../../tests/fixtures/tui_input/claude-2.1.293-",
            $name,
            ".txt"
        ))
    };
}

/// Fronts the rig's socket as Herdr 0.9.3 answers: only a `format: "ansi"` read keeps SGR, with
/// CRLF rows; any other read is plain whatever its `strip_ansi`.
struct HerdrStrips {
    backend: PathBuf,
    /// Each `pane.read` request line as the client wrote it, its id masked.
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
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.backend);
    }
}

/// A fresh turn per screen: the `/stop` reply, the Escapes sent and each `pane.read` line sent.
fn stop_on(
    pool: &sqlx::PgPool,
    root: &Path,
    runtime: &tokio::runtime::Runtime,
    provider: ProviderKind,
    n: u64,
    screen: &str,
) -> (&'static str, usize, Vec<String>) {
    stop_after(pool, root, runtime, provider, n, screen, &[])
}

/// `stop_on` with `records` appended to the fresh turn's transcript first.
fn stop_after(
    pool: &sqlx::PgPool,
    root: &Path,
    runtime: &tokio::runtime::Runtime,
    provider: ProviderKind,
    n: u64,
    screen: &str,
    records: &[serde_json::Value],
) -> (&'static str, usize, Vec<String>) {
    let rows: String = records.iter().map(|record| format!("{record}\n")).collect();
    let edit = Edit::Append(rows.as_bytes());
    stop_over(pool, root, runtime, provider, n, screen, edit)
}

/// What a case writes to its fresh turn's transcript before the stop.
enum Edit<'a> {
    Append(&'a [u8]),
    /// The same file, inode kept, holding only these bytes.
    Replace(&'a [u8]),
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
    let (append, bytes) = match edit {
        Edit::Append(bytes) => (true, bytes),
        Edit::Replace(bytes) => (false, bytes),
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
    let db = runtime.block_on(crate::db::auto_queue::test_support::TestPostgresDb::create());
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
    use crate::test_support::wait::{WAIT_CAP, await_within};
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
                let released = matches!(evidence, OwnEnd | ExecutionGone);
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

/// The plain read as `HerdrTarget::capture` has always written it, byte for byte.
fn plain_read() -> Vec<String> {
    vec![format!(
        r#"{{"id":"ID","method":"pane.read","params":{{"pane_id":"{PANE}","source":"recent_unwrapped","lines":160,"strip_ansi":true}}}}"#
    )]
}

fn ansi_read() -> Vec<String> {
    vec![format!(
        r#"{{"id":"ID","method":"pane.read","params":{{"pane_id":"{PANE}","source":"recent_unwrapped","lines":160,"strip_ansi":false,"format":"ansi"}}}}"#
    )]
}

fn sent() -> &'static str {
    HerdrStop::Requested(HerdrDelivery::Sent).reply()
}

fn idle() -> &'static str {
    HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Idle)).reply()
}

// A Working Codex turn at a cut width gets one Escape though its composer shows the dim
// placeholder; idle, modal, typed and partly typed composers get none, even beside a dim row.
#[test]
fn herdr_codex_stop_reads_the_cut_width_composer_from_one_styled_read() {
    with_pool(|pool, root, runtime| {
        let (mut n, mut observed, mut expected) = (600, Vec::new(), Vec::new());
        for (width, idle_screen) in CUT_WIDTHS {
            let working = format!("{WORKING}\n{idle_screen}");
            let modal = working.replace("\x1b[1m›", "Allow command `cargo test`?\n\x1b[1m›");
            let draft = working.replace(PLACEHOLDER, "fix the flaky test");
            let mixed = format!(
                "\x1b[2m› Explain this codebase\x1b[0m\n\n{}",
                working.replace(PLACEHOLDER, "\x1b[2mAsk Codex\x1b[0m to do anything")
            );
            // Herdr answering the styled read in plain text: the placeholder reads as a draft.
            let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(&working);
            let edge = "─".repeat(30);
            let boxed = format!(
                "{WORKING}\n\n╭{edge}╮\n│ fix the flaky test ▌ │\n╰{edge}╯\n  Esc to interrupt   Ctrl+J newline   ⏎ send"
            );
            let rows = [
                ("working", working.as_str(), sent(), 1),
                ("idle", idle_screen, idle(), 0),
                ("modal", modal.as_str(), idle(), 0),
                ("draft", draft.as_str(), idle(), 0),
                ("mixed", mixed.as_str(), idle(), 0),
                ("plain answer", plain.as_str(), idle(), 0),
                ("boxed draft", boxed.as_str(), idle(), 0),
            ];
            for (name, screen, reply, escapes) in rows {
                n += 1;
                let seen = stop_on(pool, root, runtime, ProviderKind::Codex, n, screen);
                observed.push((width, name, seen));
                expected.push((width, name, (reply, escapes, ansi_read())));
            }
        }
        let seen = stop_on(
            pool,
            root,
            runtime,
            ProviderKind::Codex,
            651,
            HERDR_RENDERED_46,
        );
        observed.push((46, "herdr 0.9.3 render", seen));
        expected.push((46, "herdr 0.9.3 render", (sent(), 1, ansi_read())));
        assert_eq!(observed, expected);
    });
}

// Claude's Herdr stop reads the pane as the tmux stop does: spinner chrome over an exactly
// empty composer is a live turn; a busy draft, a finished and an interrupted turn are not.
#[test]
fn herdr_claude_stop_shares_the_tmux_pane_evidence() {
    with_pool(|pool, root, runtime| {
        let rows = [
            ("thinking", claude_capture!("thinking"), sent(), 1),
            ("tool-running", claude_capture!("tool-running"), sent(), 1),
            ("busy-draft", claude_capture!("busy-draft"), idle(), 0),
            ("done", claude_capture!("done"), idle(), 0),
            ("interrupted", claude_capture!("interrupted"), idle(), 0),
        ];
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, screen, reply, escapes)) in rows.into_iter().enumerate() {
            let n = 700 + n as u64;
            let seen = stop_on(pool, root, runtime, ProviderKind::Claude, n, screen);
            observed.push((name, seen));
            expected.push((name, (reply, escapes, plain_read())));
        }
        assert_eq!(observed, expected);
    });
}

// A Claude stop refused as idle logs once what it read and judged, after the same reply and no
// Escape; a sent stop logs none.
#[test]
fn herdr_claude_idle_refusal_logs_its_judged_inputs_once() {
    use sha2::Digest;
    with_pool(|pool, root, runtime| {
        let rows = [
            ("thinking", claude_capture!("thinking"), sent(), 1, 0),
            (
                "tool-running",
                claude_capture!("tool-running"),
                sent(),
                1,
                0,
            ),
            ("busy-draft", claude_capture!("busy-draft"), idle(), 0, 1),
            ("done", claude_capture!("done"), idle(), 0, 1),
            ("interrupted", claude_capture!("interrupted"), idle(), 0, 1),
        ];
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, screen, reply, escapes, lines)) in rows.into_iter().enumerate() {
            let (logs, _capture) = capture_stop_events();
            let n = 720 + n as u64;
            let (text, sent_escapes, _) =
                stop_on(pool, root, runtime, ProviderKind::Claude, n, screen);
            let evidence: Vec<String> = logs
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.contains("herdr_stop_idle_evidence"))
                .cloned()
                .collect();
            observed.push((name, text, sent_escapes, evidence.len()));
            expected.push((name, reply, escapes, lines));
            let read = crate::services::codex_tui::input::strip_ansi_escape_sequences(screen);
            let sha = format!("{:x}", sha2::Sha256::digest(read.as_bytes()));
            for line in &evidence {
                for field in [
                    "structured=Some(Streaming)".to_owned(),
                    format!("draft={}", name == "busy-draft"),
                    format!("screen_sha=\"{}\"", &sha[..12]),
                    "phase=\"ambiguous\"".to_owned(),
                    "runtime_kind=\"claude_tui\"".to_owned(),
                    "sources_same=true".to_owned(),
                    "truncated=false".to_owned(),
                ] {
                    // The collector lists each field as one Debug-quoted element.
                    let element = format!("{field:?}");
                    assert!(line.contains(&element), "{name}: {field} missing in {line}");
                }
                for field in [
                    "ready=",
                    "active=",
                    "modal=",
                    "veto=",
                    "legacy_active=",
                    "foreground_tool_running=",
                    "exact_empty_composer=",
                    "tail=[",
                    "turn_nonce=",
                ] {
                    assert!(line.contains(field), "{name}: {field} missing in {line}");
                }
            }
        }
        assert_eq!(observed, expected);
    });
}

// A Claude tool call trailed by the session records Claude writes mid-turn stops from the
// production screen; the screen fences idle and draft panes, and decides over a finished tail too.
#[test]
fn herdr_claude_stop_reads_a_tool_turn_past_trailing_session_metadata() {
    let probe = include_str!(
        "../../../../../tests/fixtures/tui_input/claude-herdr-sleep90-update-notice.txt"
    );
    let pane =
        crate::services::discord::turn_bridge::tmux_runtime::claude_stop_pane::legacy_evidence(
            probe,
        );
    let fenced = crate::services::discord::turn_bridge::tmux_runtime::claude_stop_pane::veto(probe);
    let foreground = crate::services::discord::turn_bridge::tmux_runtime::claude_stop_pane::foreground_tool_running(probe);
    let judged = (
        claude_tui_stop_pane_evidence(probe),
        pane.1,
        fenced,
        foreground,
    );
    assert_eq!(judged, ((true, true, false), true, false, false));
    let tool = json!({"type":"assistant","uuid":"a1","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"python3 -c \"import time; time.sleep(90)\""}}],"stop_reason":"tool_use"}});
    let meta = [
        json!({"type":"last-prompt","lastPrompt":"run the 90 second sleep probe","sessionId":"s1"}),
        json!({"type":"ai-title","aiTitle":"Sleep probe","sessionId":"s1"}),
        json!({"type":"mode","mode":"normal","sessionId":"s1"}),
        json!({"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"s1"}),
        json!({"type":"atis-latch","sessionId":"s1"}),
    ];
    let running: Vec<_> = std::iter::once(tool.clone()).chain(meta.clone()).collect();
    let finished: Vec<_> = [
        tool,
        json!({"type":"user","uuid":"u2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"done"}]}}),
        json!({"type":"assistant","uuid":"a2","message":{"role":"assistant","content":[{"type":"text","text":"DONE"}],"stop_reason":"end_turn"}}),
        json!({"type":"system","subtype":"stop_hook_summary"}),
        json!({"type":"system","subtype":"turn_duration","durationMs":93000}),
    ]
    .into_iter()
    .chain(meta)
    .collect();
    with_pool(|pool, root, runtime| {
        let rows = [
            ("running tool", probe, &running, sent(), 1, None),
            (
                "done",
                claude_capture!("done"),
                &running,
                idle(),
                0,
                Some("Streaming"),
            ),
            (
                "idle",
                claude_capture!("idle"),
                &running,
                idle(),
                0,
                Some("Streaming"),
            ),
            (
                "busy-draft",
                claude_capture!("busy-draft"),
                &running,
                idle(),
                0,
                Some("Streaming"),
            ),
            ("finished tail", probe, &finished, sent(), 1, None),
        ];
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, screen, records, reply, escapes, structured)) in rows.into_iter().enumerate()
        {
            let (logs, _capture) = capture_stop_events();
            let n = 740 + n as u64;
            let seen = stop_after(
                pool,
                root,
                runtime,
                ProviderKind::Claude,
                n,
                screen,
                records,
            );
            // The refusal names what the transcript read, so a screen fence is told from a transcript one.
            let refused: Vec<Option<String>> = logs
                .lock()
                .unwrap()
                .iter()
                .filter(|event| event.contains("herdr_stop_idle_evidence"))
                .map(|event| {
                    ["Streaming", "Unknown", "Idle", "UserSubmitted"]
                        .into_iter()
                        .find(|state| {
                            event.contains(&format!("{:?}", format!("structured=Some({state})")))
                        })
                        .map(str::to_owned)
                })
                .collect();
            observed.push((name, seen, refused));
            let structured = structured.map(|state: &str| Some(state.to_owned()));
            expected.push((
                name,
                (reply, escapes, plain_read()),
                structured.into_iter().collect(),
            ));
        }
        assert_eq!(observed, expected);
    });
}

// A live screen decides whatever the transcript reads or leaves unread. An idle screen gets no
// Escape though its text carries the chrome's words; a turn without a prompt row to read needs
// the interrupt offer.
#[test]
fn herdr_claude_stop_follows_a_live_screen_past_a_lagging_or_unread_transcript() {
    let live =
        include_str!("../../../../../tests/fixtures/tui_input/claude-2.1.328-code-mode-tool.txt");
    let footer = include_str!("../../../../../tests/fixtures/tui_input/claude-2.1.311-c2-busy.txt");
    assert_eq!(claude_tui_stop_pane_evidence(live), (true, true, false));
    let unread = HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved)).reply();
    let reply =
        |blocks: serde_json::Value| json!({"type":"assistant","message":{"content":blocks}});
    let returned = [
        reply(json!([{"type":"tool_use","id":"t1","name":"REPL","input":{}}])),
        json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"started"}]}}),
    ];
    let mode =
        json!({"type":"permission-mode","permissionMode":"bypassPermissions","sessionId":"s1"});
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
            ("returned tool, live", live, &returned, sent(), 1),
            ("metadata after it, live", live, &marked, sent(), 1),
            ("ended tail, live", live, &ended[1..], sent(), 1),
            ("returned tool, idle", idle_pane, &returned, idle(), 0),
            ("asked for the words", &asked, &returned, idle(), 0),
            ("quoted words", &quoted, &returned, idle(), 0),
            ("quoted frame", &frame, &ended[1..], idle(), 0),
            ("unread, footer", footer, &long, sent(), 1),
            (
                "unread, spinner",
                claude_capture!("thinking"),
                &long,
                unread,
                0,
            ),
            ("unread, ended", footer, &ended, sent(), 1),
            ("unread, quoted words", &quoted, &long, unread, 0),
        ];
        let (mut observed, mut expected) = (Vec::new(), Vec::new());
        for (n, (name, screen, records, reply, escapes)) in rows.into_iter().enumerate() {
            let (logs, _capture) = capture_stop_events();
            // An unread turn's transcript holds no prompt row at all, only the reply after it.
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

/// A Code Mode turn as Claude Code 2.1.328 writes it after the case's own: its prompt, the
/// turn's context attachments, a `REPL` call that returns at once and its tool's progress.
fn code_mode_turn(context_bytes: usize) -> String {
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

// A live Code Mode turn gets its one Escape with its prompt past the last 256 KiB or its reply
// row cut inside a character; without a prompt row to read, the same screen gets none.
#[test]
fn herdr_claude_code_mode_stop_reads_a_running_or_generating_turn() {
    let live =
        include_str!("../../../../../tests/fixtures/tui_input/claude-2.1.328-code-mode-tool.txt");
    let tool = "⏺ Running 75s sleep per scenario · 4s\n  ⎿  $ python3 -c \"import time; time.sleep(75)\" (3s)\n";
    let spinner = "✽ Ideating… (Run 75s sleep per scenario · 7s ·\n  ↓ 300 tokens)";
    assert!(live.contains(tool) && live.contains(spinner));
    let generating = live
        .replace(tool, "")
        .replace(spinner, "✽ Ideating… (7s · ↓ 300 tokens)");
    assert_eq!(
        claude_tui_stop_pane_evidence(&generating),
        (true, true, false)
    );
    let unread = HerdrStop::Requested(HerdrDelivery::NotSent(HerdrNotSent::Unobserved)).reply();
    let running = code_mode_turn(300 * 1024);
    let reply =
        r#"{"type":"assistant","sessionId":"s1","message":{"content":[{"type":"text","text":"작업"#;
    let mut written = code_mode_turn(0).into_bytes();
    written.extend_from_slice(&reply.as_bytes()[..reply.len() - 1]);
    let (_, promptless) = running.split_once('\n').unwrap();
    with_pool(|pool, root, runtime| {
        let rows = [
            (
                "tool running",
                live,
                Edit::Append(running.as_bytes()),
                sent(),
                1,
            ),
            ("generating", &generating, Edit::Append(&written), sent(), 1),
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
