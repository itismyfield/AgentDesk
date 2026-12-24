//! The owner's busy Claude effect on a real Herdr socket rig: the logical session names the
//! history, only the bound physical pane takes the paste and Enter, and a failure reports once.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::discord::queue_io::input_owner::effect::PreparedPayload;
use crate::services::discord::queue_io::input_owner::pump;
use crate::services::discord::queue_io::input_owner::refusal::{Cause, NoKey};
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::session_host;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use serde_json::{Value, json};
use std::io::Write;
use std::sync::Arc;

const PROMPT: &str = "owner herdr question";
const BUSY: &str = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n\
    {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"working\"}]}}\n";

/// The busy Claude screen with an empty composer, as Herdr reads the pane.
fn busy_screen() -> Value {
    draft_screen("")
}

/// The busy Claude screen with `draft` typed in its composer.
fn draft_screen(draft: &str) -> Value {
    let border = "─".repeat(60);
    let text = format!(
        "⏺ Working on it.\n\n✻ Thinking… (12s · esc to interrupt)\n\n{border}\n❯\u{00a0}{draft}\n{border}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
    );
    read(&text)
}

fn read(text: &str) -> Value {
    json!({"type": "pane_read", "read": {
        "pane_id": PANE, "workspace_id": "w1", "tab_id": "w1:1", "source": "recent_unwrapped",
        "format": "text", "text": text, "revision": 3, "truncated": false
    }})
}

/// A Bound Claude execution `nonce` on the rig's pane, owned by the logical session `logical`.
fn bound(rig: &HerdrRig, channel: u64, logical: &str, nonce: &str) -> HostedExecution {
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "owner-herdr".into(),
        channel_id: channel.to_string(),
        logical_key: logical.into(),
        owner_node: NODE.into(),
        runtime_root: "/adk/runtime".into(),
    };
    HostedExecution {
        ownership: Default::default(),
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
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
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: "claude".into(),
            logical_key: logical.into(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    }
}

/// What one owner attempt left: the rig, the completion, the owner's snapshot, the nonce, and
/// the head as it stood when ctrl+s reached the pane.
type Attempted = (HerdrRig, Completion, Value, String);

#[derive(Clone, Copy, PartialEq, Eq)]
enum FaultCase {
    None,
    PinAfterPaste,
    EnterReplyLost,
}

struct SafetyAttempt {
    first: Attempted,
    restarted: Option<Value>,
    retry_leaves: usize,
}

/// One owner attempt on a Herdr pane showing `screen` whose logical session is not its pane id;
/// `logged` makes Claude record the pasted frame on Enter, and `writer` is the pane the owner binds.
fn attempt(channel: u64, logged: bool, writer: Option<&str>, screen: Value) -> Attempted {
    attempt_case(channel, logged, writer, screen, FaultCase::None).first
}

fn attempt_case(
    channel: u64,
    logged: bool,
    writer: Option<&str>,
    screen: Value,
    fault: FaultCase,
) -> SafetyAttempt {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[(channel, NODE)]);
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let execution = uuid::Uuid::new_v4().simple().to_string();
    rig.run_provider(&rig.context(&execution), false);
    let logical = format!("AgentDesk-claude-owner-{channel}");
    let marker = session_host::session_temp_path(&logical, "host_kind");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, "herdr").unwrap();
    let target =
        crate::services::claude::herdr_turn::gate(&bound(&rig, channel, &logical, &execution))
            .unwrap();
    rig.answer("pane.read", screen);
    // A complete snapshot shows the bound pane, so a failed read is the screen's alone.
    rig.show_panes(&[PANE]);
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("busy.jsonl");
    std::fs::write(&transcript, BUSY).unwrap();
    let queue = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/input-owner-herdr");
    {
        let path = transcript.clone();
        let mut pasted = String::new();
        rig.on_send(move |params| {
            if !logged {
                return;
            }
            if let Some(text) = params["text"].as_str() {
                let text = text.trim_start_matches("\u{1b}[200~");
                pasted = text.trim_end_matches("\u{1b}[201~").to_string();
                return;
            }
            if params["keys"] != json!(["enter"]) {
                return;
            }
            let record = json!({"type": "queue-operation", "operation": "enqueue",
                "content": pasted, "sessionId": "5340", "timestamp": "2026-10-15T00:00:00.000Z"});
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            writeln!(file, "{record}").unwrap();
        });
    }
    // Every thread admits Herdr input, as an unstopped node does.
    let open = || {
        let stop = std::env::temp_dir().join(format!("adk-oh-none-{}", uuid::Uuid::new_v4()));
        std::mem::forget(force_for_test(Admission::new(true, Some(stop))));
    };
    open();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(open)
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    if fault == FaultCase::PinAfterPaste {
        use crate::services::session_host::herdr_socket_rig_tests::NEW_SHELL;
        rig.answer_after_send(
            "pane.process_info",
            json!({"type":"pane_process_info",
            "process_info":{"pane_id":PANE,"shell_pid":NEW_SHELL,
                "foreground_process_group_id":NEW_SHELL,
                "foreground_processes":[{"pid":NEW_SHELL}]}}),
        );
    }
    if fault == FaultCase::EnterReplyLost {
        rig.answer_sends_then_leave_unanswered(1);
    }
    let id = 8_000_000_000_000_007_000 + channel % 1000;
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":id,"channel_id":channel,"source_message_ids":[id],
        "queued_generation":1,"text":PROMPT}))
    .unwrap();
    let nonce = format!("{:032x}", channel);
    let frame = busy_inject::frame("discord", "7", "tester", &nonce, PROMPT);
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(&transcript).unwrap();
    let prepared = PreparedPayload {
        frame,
        sources: vec![id.to_string()],
        attempt: json!({"nonce":nonce,"provider":"claude",
            "target":{"host":"herdr","owner":logical,"root":rig.socket().display().to_string(),
                "execution_nonce":execution},
            "source":{"kind":"existing","session_id":"sid-herdr",
                "transcript":transcript.display().to_string(),
                "file":[meta.dev(), meta.ino()],"offset":meta.len()}}),
    };
    let retry_payload = || PreparedPayload {
        frame: prepared.frame.clone(),
        sources: prepared.sources.clone(),
        attempt: prepared.attempt.clone(),
    };
    let (first_retry, second_retry) = (retry_payload(), retry_payload());
    let physical = format!("{}#{PANE}", rig.socket().display());
    let leaf = BusyClaudeHerdr {
        target,
        writer: writer.map_or(physical, str::to_string),
        session: logical,
        transcript,
        channel,
        source: "discord".into(),
        author: "7".into(),
        name: "tester".into(),
        nonce: nonce.clone(),
        text: PROMPT.into(),
    }
    .leaf();
    let completion = runtime.block_on(async {
        std::fs::create_dir_all(&queue).unwrap();
        mailbox
            .v2_adopt(queue.join(format!("{channel}.json")), "input-owner".into())
            .await
            .unwrap();
        mailbox
            .v2_request(move |s| {
                s.as_mut()
                    .unwrap()
                    .enqueue_fixture(&original)
                    .map_err(|e| format!("{e:?}"))
            })
            .await
            .unwrap();
        pump::submit(&mailbox, prepared, Arc::new(|| 10_000), leaf).await
    });
    let snapshot = runtime
        .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
        .unwrap();
    drop(mailbox);
    drop(registry);
    let retry_leaves = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let restarted = (fault != FaultCase::None || !logged).then(|| {
        runtime.block_on(async {
            let registry = ChannelMailboxRegistry::default();
            let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
            mailbox
                .v2_adopt(queue.join(format!("{channel}.json")), "input-owner".into())
                .await
                .unwrap();
            for prepared in [first_retry, second_retry] {
                let runs = retry_leaves.clone();
                let leaf: Leaf = Box::new(move |_| {
                    runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(Completion::Submitted)
                });
                assert!(
                    pump::submit(&mailbox, prepared, Arc::new(|| 200_000), leaf)
                        .await
                        .is_err(),
                    "a possibly keyed original must never acquire another effect"
                );
                mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().ok_or("no owner")?;
                        owner.tick(200_000)?;
                        owner.requeue_known_not_sent().map(drop)
                    })
                    .await
                    .unwrap();
            }
            mailbox
                .v2_request(|s| s.as_ref().unwrap().json())
                .await
                .unwrap()
        })
    });
    SafetyAttempt {
        first: (rig, completion.unwrap(), snapshot, nonce),
        restarted,
        retry_leaves: retry_leaves.load(std::sync::atomic::Ordering::SeqCst),
    }
}

fn alerts(nonce: &str) -> usize {
    crate::services::observability::events::recent(10_000)
        .iter()
        .filter(|e| e.event_type == "busy_inject_unconfirmed" && e.payload["nonce"] == nonce)
        .count()
}

#[test]
fn owner_herdr_enter_without_receipt_stays_unknown_without_resending() {
    let SafetyAttempt {
        first,
        restarted,
        retry_leaves,
    } = attempt_case(7_272_532, false, None, busy_screen(), FaultCase::None);
    let (rig, completion, snapshot, nonce) = first;
    assert_eq!(
        completion,
        Completion::WriteUncertain("not_observed".into()),
        "{snapshot}"
    );
    assert_eq!(rig.sends().len(), 2, "{:?}", rig.sends());
    assert_eq!(reads_after_first_key(&rig), 0);
    assert_eq!(alerts(&nonce), 1);
    assert_eq!(snapshot["head_injection"]["phase"], "unknown", "{snapshot}");
    assert_eq!(snapshot["head_injection"]["original"]["text"], PROMPT);
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
    let restarted = restarted.unwrap();
    assert!(restarted["head_injection"].is_null(), "{restarted}");
    assert!(
        restarted["items"].as_array().unwrap().is_empty(),
        "{restarted}"
    );
    assert_eq!(
        restarted["retained_inputs"][0]["input"]["original"]["text"],
        PROMPT
    );
    assert_eq!(retry_leaves, 0);
}

/// An owner bound to another pane gets no byte in: the fence's refusal after the payload started
/// is a failed paste, so the head stays Unknown with one alert and nothing is sent again.
#[test]
fn owner_herdr_foreign_pane_gets_no_content() {
    let foreign = Some("/elsewhere#w1-9");
    let (rig, completion, snapshot, nonce) = attempt(7_272_533, true, foreign, busy_screen());
    assert_eq!(
        completion,
        Completion::WriteUncertain("paste_failed".into())
    );
    assert!(rig.sends().is_empty(), "{:?}", rig.sends());
    assert_eq!(alerts(&nonce), 1);
    assert_eq!(snapshot["head_injection"]["phase"], "unknown", "{snapshot}");
    assert_eq!(snapshot["retained_inputs"], json!([]), "{snapshot}");
}

/// Pane reads that reached the server after its first write.
fn reads_after_first_key(rig: &HerdrRig) -> usize {
    let requests = rig.requests();
    let method = |r: &Value| r["method"].as_str().unwrap_or_default().to_string();
    let first = requests
        .iter()
        .position(|r| method(r).starts_with("pane.send"));
    first.map_or(0, |at| {
        (requests[at..].iter())
            .filter(|r| method(r) == "pane.read")
            .count()
    })
}

#[test]
fn owner_herdr_submits_once_during_permission_and_question() {
    for (channel, panel) in [
        (
            7_272_536,
            "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel",
        ),
        (
            7_272_537,
            "Which language?\n❯ 1. Rust\n  2. Go\nEnter to select · Esc to cancel",
        ),
    ] {
        let (rig, completion, snapshot, nonce) = attempt(channel, true, None, read(panel));
        assert_eq!(completion, Completion::Submitted, "{snapshot}");
        let sends = rig.sends();
        assert_eq!(sends.len(), 2);
        let frame = busy_inject::frame("discord", "7", "tester", &nonce, PROMPT);
        assert_eq!(sends[0]["text"], format!("\u{1b}[200~{frame}\u{1b}[201~"));
        assert_eq!(sends[1]["keys"], json!(["enter"]));
        assert!(snapshot["head_injection"].is_null());
    }
}

/// A session core takes the input while its program asks a question; an ended session takes none.
#[test]
fn a_session_core_takes_a_busy_claude_input_once_also_while_it_asks() {
    use crate::services::claude_tui::owner_input::with_scope;
    use session_host::{
        HostKind,
        registry::CoreExecution,
        session_core_rig_tests::{CoreSession, FakeCore},
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (kind, live) in [
        (HostKind::HerdrCore, true),
        (HostKind::HerdrCore, false),
        (HostKind::Rex, true),
        (HostKind::Rex, false),
    ] {
        let (channel, core) = (7_272_571, FakeCore::start(kind));
        let (logical, nonce) = ("AgentDesk-claude-owner-core", format!("{channel:032x}"));
        let mut record = bound(&HerdrRig::start(), channel, logical, &nonce);
        let _hosts = core.take_over(&mut record, &[]);
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("busy.jsonl");
        std::fs::write(&transcript, BUSY).unwrap();
        let log = transcript.clone();
        let entered = move |session: &mut CoreSession| {
            let row = json!({"type": "queue-operation", "operation": "enqueue",
                "content": session.typed.last(), "sessionId": "5340",
                "timestamp": "2026-10-15T00:00:00.000Z"});
            let mut log = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
            writeln!(log, "{row}").unwrap();
        };
        {
            let mut world = core.world();
            world.program(|_| {}, entered);
            let session = &mut world.sessions[0];
            (session.status, session.live) = (Some("blocked"), live);
        }
        let session = CoreExecution::of(&record).unwrap();
        let writer = session.writer();
        let input = BusyClaude {
            probe_guard: None,
            operation: BusyOperation::on_pane_for_test(Arc::new(session), writer),
            session: logical.into(),
            transcript,
            channel,
            source: "discord".into(),
            author: "7".into(),
            name: "tester".into(),
            nonce: nonce.clone(),
            text: PROMPT.into(),
        };
        let frame = busy_inject::frame("discord", "7", "tester", &nonce, PROMPT);
        let completion = with_scope(
            "claude".into(),
            json!({}),
            channel,
            Arc::new(|_| Ok(())),
            Arc::new(|_, _| Ok(())),
            Arc::new(|_| Ok(())),
            || input.leaf()(frame.clone()),
        );
        let (expected, typed) = match live {
            true => (Completion::Submitted, vec![frame]),
            false => {
                let gone = NoKey::new(Cause::PaneUnavailable, "PaneUnavailable");
                (Completion::Held(gone), Vec::new())
            }
        };
        assert_eq!(completion, Ok(expected), "{kind:?} live={live}");
        assert_eq!(
            core.world().sessions[0].typed,
            typed,
            "{kind:?} live={live}"
        );
    }
}

#[test]
fn owner_herdr_pastes_directly_after_a_visible_draft() {
    let (rig, completion, snapshot, nonce) =
        attempt(7_272_534, true, None, draft_screen("half typed"));
    assert_eq!(completion, Completion::Submitted, "{snapshot}");
    let sends = rig.sends();
    assert_eq!(sends.len(), 2, "{sends:?}");
    let frame = busy_inject::frame("discord", "7", "tester", &nonce, PROMPT);
    assert_eq!(sends[0]["text"], format!("\u{1b}[200~{frame}\u{1b}[201~"));
    assert_eq!(sends[1]["keys"], json!(["enter"]));
    assert_eq!(reads_after_first_key(&rig), 0);
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
}

/// A failed pane read is no veto while the transcript proves the busy turn: one paste and one
/// Enter go without a stash, and no watch is left to hold the front.
#[test]
fn owner_herdr_failed_pane_read_still_submits_once() {
    use crate::services::discord::queue_io::input_owner::held_watch;
    let channel = 7_272_535;
    let (rig, completion, snapshot, nonce) = attempt(channel, true, None, json!({"type": "ok"}));
    assert_eq!(completion, Completion::Submitted, "{snapshot}");
    let sends = rig.sends();
    assert_eq!(sends.len(), 2, "{sends:?}");
    let frame = busy_inject::frame("discord", "7", "tester", &nonce, PROMPT);
    assert_eq!(sends[0]["text"], format!("\u{1b}[200~{frame}\u{1b}[201~"));
    assert_eq!(sends[1]["keys"], json!(["enter"]));
    assert!(!held_watch::has_watch(channel));
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
}

#[path = "herdr_safety_tests.rs"]
mod safety_tests;
