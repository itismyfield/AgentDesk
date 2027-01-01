use super::*;
use crate::services::tui_o::shadow::tap::TuiOConfig;
#[path = "turn_summary_actor_tests.rs"]
mod summaries;

fn live_config_guard() -> crate::config_live_reload::TestLiveGuard {
    crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    )
}

fn install_writer_config(harness: &Harness) -> crate::config::TestEnvVarGuard {
    let root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    root
}

fn startup_bindings(channel: u64, source: SourceId) -> Arc<FakeBindings> {
    let bindings = Arc::new(FakeBindings::new());
    let mut binding = bound(
        1,
        None,
        BindingTarget::Source(source),
        BindingCause::Startup,
        None,
    );
    binding.channel_id = channel;
    bindings.commit(binding);
    bindings
}

fn native(value: serde_json::Value) -> Vec<u8> {
    format!("{value}\n").into_bytes()
}

fn native_records() -> Vec<Vec<u8>> {
    vec![
        native(serde_json::json!({
            "type":"assistant", "uuid":"uuid-tool", "apiBlockIndex":0,
            "cwd":"/work/project", "message":{"id":"m-tool", "content":[{
                "type":"tool_use", "id":"tool-call", "name":"Bash",
                "input":{"command":"cargo check"},
            }]},
        })),
        native(serde_json::json!({
            "type":"user", "uuid":"uuid-result", "message":{"content":[{
                "type":"tool_result", "tool_use_id":"tool-call",
                "is_error":false, "content":"PRIVATE_TOOL_RESULT",
            }]},
        })),
        row("m-body", "answer"),
    ]
}

#[tokio::test(start_paused = true)]
async fn replayed_three_minute_tool_posts_by_three_seconds_without_another_record() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let _live = live_config_guard();
    let (harness, path, source) = switched_over_on(8_800_001, &[]);
    let _root = install_writer_config(&harness);
    let bindings = startup_bindings(harness.channel_id, source);
    let records = native_records();
    append(&path, &records[0]);

    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    tokio::task::yield_now().await;
    halt(stop, task).await;
    assert_eq!(
        harness.channel().cursors().next().unwrap().captured_through,
        records[0].len() as u64
    );
    assert!(harness.port.posts().is_empty());

    harness.gate.acquired();
    let first = Instant::now();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    tokio::task::yield_now().await;
    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(harness.port.posts().is_empty());
    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    let elapsed = Instant::now() - first;
    assert_eq!(elapsed, Duration::from_secs(2));
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  cargo check  ?"]);

    advance(Duration::from_secs(180) - elapsed).await;
    append(&path, &records[1]);
    halt(stop, task).await;
}

fn live_card_fixture(channel: u64) -> (Harness, std::path::PathBuf, Arc<FakeBindings>) {
    let (harness, path, source) = switched_over_on(channel, &[]);
    let bindings = startup_bindings(channel, source);
    harness.gate.acquired();
    (harness, path, bindings)
}

fn bare_tool(id: &str, name: &str) -> Vec<u8> {
    native(serde_json::json!({
        "type": "assistant", "uuid": id, "apiBlockIndex": 0,
        "message": {"id": id, "content": [{
            "type": "tool_use", "id": id, "name": name, "input": {}
        }]},
    }))
}

fn card_key(harness: &Harness, native_key: &str) -> UnitKey {
    UnitKey {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        native_key: format!("{native_key}:0#card"),
        kind: UnitKind::Tool,
    }
}

#[tokio::test(start_paused = true)]
async fn replay_edits_the_posted_card_once_for_two_late_results() {
    use crate::services::tui_o::writer::actor::{Demand, Undelivered};
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let _live = live_config_guard();
    let (harness, path, bindings) = live_card_fixture(8_800_002);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(harness.channel_id, "mac-mini")],
    );
    let _root = install_writer_config(&harness);
    let spawn = || {
        super::drain_projection::spawn_owing(
            harness.writer(),
            bindings.clone(),
            ShadowProvider::Claude,
        )
    };
    let observed = async |owed: &mut watch::Receiver<Option<Undelivered>>,
                          demand: &Demand,
                          drained: bool| {
        let at = Instant::now();
        let requested = demand.want();
        let len = std::fs::metadata(&path).unwrap().len();
        let captured = owed.wait_for(|value| {
            value.as_ref().is_some_and(|state| {
                state.asked >= requested.asked()
                    && state
                        .captured
                        .iter()
                        .any(|(source, _, end)| source == &path && *end == len)
                    && (!drained || (state.owed == 0 && state.prepared == 0 && state.posting == 0))
            })
        });
        tokio::time::timeout(POLL_INTERVAL, captured)
            .await
            .expect("writer must publish the requested capture")
            .unwrap();
        assert_eq!(
            Instant::now(),
            at,
            "observation must not extend a card window"
        );
    };
    for (key, name) in [("one", "Bash"), ("two", "Read")] {
        append(&path, &bare_tool(key, name));
    }
    let (stop, task, mut owed, demand) = spawn();
    observed(&mut owed, &demand, false).await;
    advance(Duration::from_secs(2)).await;
    observed(&mut owed, &demand, true).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?\n-# ▸ Read  ?"]);
    let key = card_key(&harness, "two");
    let message = harness.channel().ledger().tool_card_message(&key).unwrap();

    let result = |id: &str, error: bool, text: &str| {
        native(serde_json::json!({
            "type": "user", "uuid": format!("result-{id}-{error}"),
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": error, "content": text}]},
        }))
    };
    let missing = "[Tool call interrupted: the session ended before this call's result was recorded. Check again.]";
    append(&path, &result("one", true, missing));
    let (stop, task, mut owed, demand) = spawn();
    observed(&mut owed, &demand, true).await;
    let wake = || crate::services::tui_o::store::wake::wake(harness.channel_id);
    append(&path, &result("one", false, "private"));
    wake();
    observed(&mut owed, &demand, false).await;
    advance(Duration::from_secs(1)).await;
    let failure = format!("{missing}\n[Exit code 137]");
    append(&path, &result("two", true, &failure));
    wake();
    observed(&mut owed, &demand, false).await;
    assert!(harness.port.edits.lock().unwrap().is_empty());
    let debt =
        || crate::services::tui_o::writer::progress::read(harness.channel_id).map(|p| p.debt);
    assert!(debt().is_some_and(|debt| debt > 0), "{:?}", debt());
    advance(Duration::from_secs(1)).await;
    observed(&mut owed, &demand, true).await;
    assert_eq!(debt(), Some(0));
    halt(stop, task).await;
    let expected = [(message.1, "-# ▸ Bash  ✓\n-# ▸ Read  ✗".to_owned())];
    assert_eq!(*harness.port.edits.lock().unwrap(), expected);

    let (stop, task, mut owed, demand) = spawn();
    observed(&mut owed, &demand, true).await;
    advance(Duration::from_secs(4)).await;
    observed(&mut owed, &demand, true).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts().len(), 1);
    assert_eq!(*harness.port.edits.lock().unwrap(), expected);
    assert_eq!(
        harness.channel().ledger().tool_card_message(&key),
        Some(message)
    );
}

#[tokio::test(start_paused = true)]
async fn a_finished_tool_leaves_no_debt_when_its_card_post_ended_unresolved() {
    use crate::services::tui_o::writer::test_support::Reply;
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use tokio::time::sleep;

    let _live = live_config_guard();
    let (harness, path, bindings) = live_card_fixture(8_800_011);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(harness.channel_id, "mac-mini")],
    );
    let _root = install_writer_config(&harness);
    let log = tempfile::NamedTempFile::new().unwrap();
    let _logged = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(log.reopen().unwrap())
            .finish(),
    );
    harness.port.unreadable.store(true, Ordering::SeqCst);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);

    append(&path, &bare_tool("blocked", "Bash"));
    let (stop, task, _owed, _demand) =
        super::drain_projection::spawn_owing(harness.writer(), bindings, ShadowProvider::Claude);
    sleep(Duration::from_secs(60)).await;
    let key = card_key(&harness, "blocked");
    let store = harness.channel();
    let (_, piece) = store.ledger().latest_piece(&key, 0).expect("card attempt");
    assert!(
        matches!(piece.outcome, Some(PieceOutcome::Unresolved(_))),
        "{:?}",
        piece.outcome
    );

    append(
        &path,
        &native(serde_json::json!({
            "type": "user", "uuid": "blocked-result",
            "message": {"content": [{
                "type": "tool_result", "tool_use_id": "blocked", "is_error": false, "content": "done"
            }]},
        })),
    );
    crate::services::tui_o::store::wake::wake(harness.channel_id);
    sleep(Duration::from_secs(70)).await;
    let settled = std::fs::read_to_string(log.path()).unwrap().len();
    sleep(Duration::from_secs(130)).await;
    let observed = std::fs::read_to_string(log.path()).unwrap();
    let debt = crate::services::tui_o::writer::progress::read(harness.channel_id).map(|p| p.debt);
    halt(stop, task).await;
    assert_eq!(debt, Some(0), "{}", &observed[settled..]);
    assert!(
        !observed[settled..].contains("\"debt\""),
        "{}",
        &observed[settled..]
    );
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);
    assert!(harness.port.edits.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_card_edit_waits_for_an_unfinished_post_and_ends_when_it_cannot_apply() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let posted = |serial| LedgerEntry::Posted {
        serial,
        msg_id: 1000,
        tool_card_members: Vec::new(),
        confirmation: None,
        settled_coord: None,
    };
    type End = (fn(u64) -> LedgerEntry, Option<u16>, bool);
    let ends: [End; 6] = [
        (
            |serial| LedgerEntry::NotSent {
                serial,
                retry_at: None,
            },
            None,
            false,
        ),
        (
            |serial| LedgerEntry::Unresolved {
                serial,
                reason: "HTTP 403 Forbidden".into(),
            },
            None,
            true,
        ),
        (
            |serial| LedgerEntry::Ambiguous {
                serial,
                candidates: vec![1000, 1001],
            },
            None,
            true,
        ),
        (|serial| LedgerEntry::NotFound { serial }, None, true),
        (posted, Some(400), true),
        (posted, Some(403), true),
    ];
    for (channel, (end, refusal, ends)) in (8_800_012..).zip(ends) {
        let (harness, _path, _bindings) = live_card_fixture(channel);
        *harness.port.edit_refusal.lock().unwrap() = refusal;
        let mut writer = harness.writer();
        let mut deriver = UnitDeriver::new(channel, ShadowProvider::Claude).with_tool_cards(
            pieces::ToolCardInputs {
                known: Default::default(),
                recorded_cards: Default::default(),
                switch: Arc::new(|| crate::services::tui_o::store::tool_card_switch::Level::Detail),
            },
        );
        let line = bare_tool("open", "Bash");
        deriver.derive(&CapturedRecord {
            start: 0,
            end: line.len() as u64,
            line,
        });
        let cards = deriver.cards.as_mut().unwrap();
        advance(Duration::from_secs(2)).await;
        let closed = cards.expire(Instant::now());
        let [Derived::Piece(piece)] = closed.as_slice() else {
            panic!("{closed:?}");
        };
        let entry = cards.entries.pop().expect("closed card");
        writer.record(entry.into()).unwrap();
        let ledger = writer.store().ledger();
        let (serial, anchor_id) = (ledger.next_serial(), ledger.anchor());
        writer
            .record(LedgerEntry::Prepared {
                tool_card_members: piece.tool_card_members.clone(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                serial,
                unit_key: piece.unit_key.clone(),
                piece_index: 0,
                payload: piece.payload.clone(),
                anchor_id,
                epoch: 1,
                nonce: None,
                local_retry: None,
            })
            .unwrap();
        cards.resolve("open", Some(false));
        advance(Duration::from_secs(2)).await;
        let key = piece.unit_key.clone();
        assert_eq!(cards.edits.due(Instant::now()), [key.clone()]);
        assert!(!writer.edit_card(&key, cards.edits.edit(&key)).await);
        assert_eq!(cards.projection_debt(), 1);

        writer.record(end(serial)).unwrap();
        let outcome = writer
            .store()
            .ledger()
            .piece(serial)
            .unwrap()
            .outcome
            .clone();
        let ended = writer.edit_card(&key, cards.edits.edit(&key)).await;
        assert_eq!(ended, ends, "{outcome:?} {refusal:?}");
        if ended {
            cards.edits.ack(&key);
        }
        assert_eq!(cards.projection_debt(), usize::from(!ends));
        assert!(harness.port.edits.lock().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_that_fails_after_its_script_marks_the_posted_card() {
    late_command_exit(8_800_014, None, false, '✗').await;
}

#[tokio::test(start_paused = true)]
async fn only_a_user_interrupt_of_the_same_turn_keeps_a_late_exit_unknown() {
    let interrupt = |turn: &str| serde_json::json!({"type":"turn_aborted","turn_id":turn,"reason":"interrupted"});
    let mut automatic = interrupt("turn-1");
    automatic["error"] = serde_json::json!({"message":"session budget exceeded"});
    late_command_exit(8_800_021, Some(interrupt("turn-1")), true, '?').await;
    late_command_exit(8_800_022, Some(interrupt("another-turn")), true, '✗').await;
    late_command_exit(8_800_023, Some(automatic), true, '✗').await;
    late_command_exit(8_800_024, Some(interrupt("turn-1")), false, '?').await;
}

async fn late_command_exit(
    channel: u64,
    interrupt: Option<serde_json::Value>,
    developer_marker: bool,
    expected: char,
) {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let (harness, _path, _bindings) = live_card_fixture(channel);
    let mut writer = harness.writer();
    let mut deriver = UnitDeriver::new(harness.channel_id, ShadowProvider::Codex).with_tool_cards(
        pieces::ToolCardInputs {
            known: Default::default(),
            recorded_cards: Default::default(),
            switch: Arc::new(|| crate::services::tui_o::store::tool_card_switch::Level::Detail),
        },
    );
    let at = chrono::Utc::now();
    let start = Instant::now();
    let derive = |deriver: &mut UnitDeriver, kind: &str, payload: serde_json::Value| {
        let line = native(serde_json::json!({
            "type": kind, "timestamp": (at + start.elapsed()).to_rfc3339(), "payload": payload,
        }));
        let end = line.len() as u64;
        deriver.derive(&CapturedRecord {
            start: 0,
            end,
            line,
        })
    };
    derive(
        &mut deriver,
        "event_msg",
        serde_json::json!({"type": "task_started", "turn_id": "turn-1"}),
    );
    let called = derive(
        &mut deriver,
        "response_item",
        serde_json::json!({
            "type": "custom_tool_call", "id": "native-exec", "call_id": "script", "name": "exec",
            "input": "await tools.exec_command({cmd: \"cargo check\"});",
        }),
    );
    let result = |text: &str| {
        serde_json::json!({
            "type": "custom_tool_call_output", "call_id": "script",
            "output": [{"type": "input_text", "text": text}],
        })
    };
    if interrupt.is_none() {
        derive(
            &mut deriver,
            "response_item",
            result("Script completed\nOutput:"),
        );
    }
    let cards = deriver.cards.as_mut().unwrap();
    advance(Duration::from_secs(2)).await;
    let closed = cards.expire(Instant::now());
    let entry = cards.entries.pop().expect("closed card");
    for work in &called {
        assert_eq!(writer.deliver(work).await, Step::Done);
    }
    writer.record(entry.into()).unwrap();
    for work in &closed {
        assert_eq!(writer.deliver(work).await, Step::Done);
    }
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 1);
    let waiting = posts[0].strip_suffix('?').expect("no failure yet");

    if interrupt.is_some() {
        advance(Duration::from_secs(8)).await;
        derive(
            &mut deriver,
            "response_item",
            result("Script running with cell ID 1\nWall time 10.0 seconds\nOutput:"),
        );
        advance(Duration::from_secs(1)).await;
    }
    if developer_marker {
        derive(
            &mut deriver,
            "response_item",
            serde_json::json!({
                "type":"message","role":"developer",
                "content":[{"type":"input_text","text":"<turn_aborted>\nThe previous turn was interrupted on purpose.\n</turn_aborted>"}],
                "internal_chat_message_metadata_passthrough":{"content_item_kinds":["generic.turn_aborted"]}
            }),
        );
    }
    if let Some(abort) = interrupt {
        derive(&mut deriver, "event_msg", abort);
    }
    derive(
        &mut deriver,
        "event_msg",
        serde_json::json!({
            "type": "item_completed", "turn_id": "turn-1",
            "started_at_ms": at.timestamp_millis(),
            "item": {"type": "CommandExecution", "id": "exec-a", "exit_code": 1},
        }),
    );
    let cards = deriver.cards.as_mut().unwrap();
    advance(Duration::from_secs(2)).await;
    let due = cards.edits.due(Instant::now());
    for key in due {
        assert!(writer.edit_card(&key, cards.edits.edit(&key)).await);
        cards.edits.ack(&key);
    }
    assert_eq!(cards.projection_debt(), 0);
    let edits = harness.port.edits.lock().unwrap().clone();
    assert!(edits.len() <= 1, "{edits:?}");
    let final_card = edits.last().map_or(&posts[0], |edit| &edit.1);
    assert_eq!(final_card, &format!("{waiting}{expected}"));
    drop(writer);
    assert_eq!(harness.channel().ledger().violation(), None);
}

async fn short_turn_posts_and_edits(
    channel: u64,
    result_before_body: bool,
) -> (Vec<String>, Vec<(u64, String)>) {
    use std::time::Duration;
    use tokio::time::advance;

    let _live = live_config_guard();
    let (harness, path, source) = switched_over_on(channel, &[]);
    let _root = install_writer_config(&harness);
    let bindings = startup_bindings(harness.channel_id, source);
    let results = || {
        for id in ["one", "two"] {
            append(
                &path,
                &native(serde_json::json!({
                    "type": "user", "uuid": format!("result-{id}"),
                    "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": false, "content": "private"}]},
                })),
            );
        }
    };
    let step = || async {
        crate::services::tui_o::store::wake::wake(harness.channel_id);
        tokio::task::yield_now().await;
        advance(Duration::from_millis(500)).await;
        tokio::task::yield_now().await;
    };

    harness.gate.acquired();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    tokio::task::yield_now().await;
    for (key, name) in [("one", "Bash"), ("two", "Read")] {
        append(
            &path,
            &native(serde_json::json!({
                "type": "assistant", "uuid": key, "apiBlockIndex": 0,
                "message": {"id": key, "content": [{"type": "tool_use", "id": key, "name": name, "input": {}}]},
            })),
        );
    }
    step().await;
    if result_before_body {
        results();
        step().await;
    }
    append(&path, &row("body", "answer"));
    step().await;
    if !result_before_body {
        results();
        step().await;
    }
    append(
        &path,
        &native(serde_json::json!({"type": "system", "subtype": "stop_hook_summary"})),
    );
    for _ in 0..20 {
        step().await;
    }
    halt(stop, task).await;
    let edits = harness.port.edits.lock().unwrap().clone();
    (harness.port.posts(), edits)
}

#[tokio::test(start_paused = true)]
async fn short_turn_with_results_before_body_posts_card_then_body_without_edits() {
    let (posts, edits) = short_turn_posts_and_edits(8_800_003, true).await;
    assert_eq!(
        posts,
        ["-# ▸ Bash  ✓\n-# ▸ Read  ✓", "answer", "-# ✅ 완료"]
    );
    assert!(edits.is_empty(), "{edits:?}");
}

#[tokio::test(start_paused = true)]
async fn short_turn_with_results_after_body_posts_card_then_body() {
    let (posts, _) = short_turn_posts_and_edits(8_800_004, false).await;
    assert_eq!(
        posts,
        ["-# ▸ Bash  ?\n-# ▸ Read  ?", "answer", "-# ✅ 완료"]
    );
}
