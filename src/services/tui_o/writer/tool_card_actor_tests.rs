use super::*;
use crate::services::tui_o::shadow::tap::TuiOConfig;
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;
#[path = "turn_summary_actor_tests.rs"]
mod summaries;

fn native(value: serde_json::Value) -> Vec<u8> {
    format!("{value}\n").into_bytes()
}

fn native_records(provider: ShadowProvider) -> (Vec<Vec<u8>>, &'static str) {
    match provider {
        ShadowProvider::Claude => (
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
            ],
            "m-tool:0",
        ),
        ShadowProvider::Codex => (
            vec![
                native(serde_json::json!({"type":"event_msg", "payload":{
                    "type":"task_started", "turn_id":"turn-1",
                }})),
                native(serde_json::json!({"type":"response_item", "payload":{
                    "type":"function_call", "id":"fc-tool", "call_id":"tool-call",
                    "name":"functions.exec_command", "arguments":"{\"cmd\":\"cargo check\"}",
                }})),
                native(serde_json::json!({"type":"response_item", "payload":{
                    "type":"function_call_output", "call_id":"tool-call",
                    "output":"PRIVATE_TOOL_RESULT",
                }})),
                native(serde_json::json!({"type":"response_item", "payload":{
                    "type":"message", "role":"assistant", "id":"m-body",
                    "content":[{"type":"output_text", "text":"answer"}],
                }})),
                native(serde_json::json!({"type":"event_msg", "payload":{
                    "type":"task_complete", "turn_id":"turn-1",
                }})),
            ],
            "fc-tool",
        ),
        ShadowProvider::Antigravity => unreachable!("pane fixture"),
    }
}

#[tokio::test(start_paused = true)]
async fn replayed_three_minute_tool_posts_by_three_seconds_without_another_record() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, source) = switched_over_on(8_800_001, &[]);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    let bindings = Arc::new(FakeBindings::new());
    let mut binding = bound(
        1,
        None,
        BindingTarget::Source(source),
        BindingCause::Startup,
        None,
    );
    binding.channel_id = harness.channel_id;
    bindings.commit(binding);
    let (records, _) = native_records(ShadowProvider::Claude);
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
    for _ in 0..3 {
        advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(Instant::now() - first, Duration::from_secs(3));
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  cargo check  ?"]);

    advance(Duration::from_secs(177)).await;
    append(&path, &records[1]);
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn replay_edits_the_posted_card_once_for_two_late_results() {
    use std::time::Duration;
    use tokio::time::advance;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, source) = switched_over_on(8_800_002, &[]);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    let bindings = Arc::new(FakeBindings::new());
    let mut binding = bound(
        1,
        None,
        BindingTarget::Source(source),
        BindingCause::Startup,
        None,
    );
    binding.channel_id = harness.channel_id;
    bindings.commit(binding);
    for (key, name) in [("one", "Bash"), ("two", "Read")] {
        append(
            &path,
            &native(serde_json::json!({
                "type": "assistant", "uuid": key, "apiBlockIndex": 0,
                "message": {"id": key, "content": [{"type": "tool_use", "id": key, "name": name, "input": {}}]},
            })),
        );
    }
    harness.gate.acquired();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    tokio::task::yield_now().await;
    for _ in 0..3 {
        advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?\n-# ▸ Read  ?"]);
    let key = UnitKey {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        native_key: "two:0#card".into(),
        kind: UnitKind::Tool,
    };
    let message = harness.channel().ledger().tool_card_message(&key).unwrap();

    let result = |id: &str, error: bool| {
        native(serde_json::json!({
            "type": "user", "uuid": format!("result-{id}"),
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": error, "content": "private"}]},
        }))
    };
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    let wake = || crate::services::tui_o::store::wake::wake(harness.channel_id);
    tokio::task::yield_now().await;
    append(&path, &result("one", false));
    wake();
    tokio::task::yield_now().await;
    advance(Duration::from_secs(1)).await;
    append(&path, &result("two", true));
    wake();
    tokio::task::yield_now().await;
    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert!(harness.port.edits.lock().unwrap().is_empty());
    let debt =
        || crate::services::tui_o::writer::progress::read(harness.channel_id).map(|p| p.debt);
    assert!(debt().is_some_and(|debt| debt > 0), "{:?}", debt());
    advance(Duration::from_secs(1)).await;
    polls(1).await;
    assert_eq!(debt(), Some(0));
    halt(stop, task).await;
    let expected = [(message.1, "-# ▸ Bash  ✓\n-# ▸ Read  ✗".to_owned())];
    assert_eq!(*harness.port.edits.lock().unwrap(), expected);

    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    tokio::task::yield_now().await;
    advance(Duration::from_secs(4)).await;
    tokio::task::yield_now().await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts().len(), 1);
    assert_eq!(*harness.port.edits.lock().unwrap(), expected);
    assert_eq!(
        harness.channel().ledger().tool_card_message(&key),
        Some(message)
    );
}

async fn short_turn_posts_and_edits(
    channel: u64,
    result_before_body: bool,
) -> (Vec<String>, Vec<(u64, String)>) {
    use std::time::Duration;
    use tokio::time::advance;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, source) = switched_over_on(channel, &[]);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    let bindings = Arc::new(FakeBindings::new());
    let mut binding = bound(
        1,
        None,
        BindingTarget::Source(source),
        BindingCause::Startup,
        None,
    );
    binding.channel_id = harness.channel_id;
    bindings.commit(binding);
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

#[tokio::test(start_paused = true)]
async fn tool_card_golden_replay() {
    use crate::services::tui_o::{store::wake::wake, writer::progress};
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    const TEXT_AT: u64 = 408_748;
    const POSTS: [&str; 6] = [
        "-# ▸ Bash  fixture-1  ?",
        "-# ▸ Bash  fixture-2  ✓",
        "-# ▸ Bash  fixture-3  ✓\n-# ▸ Bash  fixture-4  ✓",
        "-# ▸ Bash  fixture-5  ?",
        "fixture answer",
        "-# ✅ 완료",
    ];
    const CARD_DEADLINES: [u64; 4] = [3_000, 193_703, 196_857, 206_090];
    const EDIT_DEADLINES: [u64; 2] = [187_559, 404_099];

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, source) = switched_over_on(8_324_001, &[]);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    let channel = harness.channel_id;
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
    harness.gate.acquired();

    let start = Instant::now();
    let text_arrived = Arc::new(AtomicBool::new(false));
    let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
    *harness.port.on_post.lock().unwrap() = Some(Box::new({
        let trace = Arc::clone(&trace);
        let text_arrived = Arc::clone(&text_arrived);
        move || {
            trace.lock().unwrap().push((
                start.elapsed().as_millis(),
                text_arrived.load(Ordering::SeqCst),
            ));
        }
    }));

    let settle = || async {
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
    };
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    settle().await;
    assert!(progress::read(channel).is_some(), "writer did not resume");
    assert_eq!(Instant::now(), start);
    let utc = chrono::Utc::now() + chrono::Duration::milliseconds(1);

    let mut events: Vec<(u64, Option<Value>)> = CARD_DEADLINES
        .into_iter()
        .chain(EDIT_DEADLINES)
        .flat_map(|at| [(at - 1, None), (at, None)])
        .collect();
    for (i, (called, returned)) in [
        (0, 184_559),
        (190_703, 190_920),
        (193_857, 194_081),
        (196_533, 196_737),
        (203_090, 401_099),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("golden-bash-{}", i + 1);
        events.push((
            called,
            Some(json!({
                "type": "assistant", "uuid": format!("use-{id}"), "apiBlockIndex": 0,
                "message": {"id": id, "content": [{
                    "type": "tool_use", "name": "Bash", "id": id,
                    "input": {"command": "true", "description": format!("fixture-{}", i + 1)}
                }]}
            })),
        ));
        events.push((returned, Some(json!({
            "type": "user", "uuid": format!("result-{id}"),
            "message": {"content": [{
                "type": "tool_result", "tool_use_id": id, "is_error": false, "content": "fixture result"
            }]}
        }))));
    }
    events.extend([
        (
            TEXT_AT,
            Some(serde_json::from_slice(&row("golden-body", "fixture answer")).unwrap()),
        ),
        (
            409_000,
            Some(json!({"type": "system", "subtype": "stop_hook_summary"})),
        ),
        (410_000, None),
        (411_000, None),
    ]);
    events.sort_unstable_by_key(|(at, _)| *at);
    let (mut captured, mut late_results) = (0, Vec::new());
    for (at, event) in events {
        let instant = start + Duration::from_millis(at);
        advance(instant.duration_since(Instant::now())).await;
        if let Some(mut event) = event {
            if at == TEXT_AT {
                text_arrived.store(true, Ordering::SeqCst);
            }
            event["timestamp"] = (utc + chrono::Duration::milliseconds(at as i64))
                .to_rfc3339()
                .into();
            let bytes = native(event);
            captured += bytes.len() as u64;
            append(&path, &bytes);
            wake(channel);
        }
        settle().await;
        assert_eq!(Instant::now(), instant);
        assert_eq!(
            harness.channel().cursors().next().unwrap().captured_through,
            captured,
            "capture at +{at}ms",
        );
        for (due, index) in EDIT_DEADLINES.into_iter().zip([0, 3]) {
            if at == due - 1 || at == due {
                let history = harness.port.history.lock().unwrap();
                late_results.push((
                    at,
                    history.get(index).is_some_and(|m| m.content.ends_with("✓")),
                ));
            }
        }
    }
    let drained = progress::read(channel).map(|p| (p.debt, p.unsealed));
    let _ = stop.send(true);
    assert_eq!(task.await.unwrap(), None);
    assert!(harness.alarms.taken().is_empty());

    let trace = trace.lock().unwrap().clone();
    let posts = harness.port.posts();
    assert!(
        trace
            .first()
            .is_some_and(|&(at, text_arrived)| at <= 3_000 && !text_arrived),
        "first card due by +3000ms, before first text at +{TEXT_AT}ms; sends (ms, text arrived)={trace:?}; posts={posts:?}"
    );
    assert_eq!(posts, POSTS, "sends (ms, text arrived)={trace:?}");
    assert_eq!(drained, Some((0, false)));
    assert_eq!(
        &trace[..4],
        &CARD_DEADLINES.map(|at| (u128::from(at), false))
    );

    assert_eq!(
        late_results,
        [
            (187_558, false),
            (187_559, true),
            (404_098, false),
            (404_099, true)
        ]
    );
    let history = harness.port.history.lock().unwrap().clone();
    let store = harness.channel();
    assert!(store.ledger().violation().is_none());
    assert!(store.ledger().unresolved().is_none());
    for (message, call) in history.iter().zip([1, 2, 4, 5]) {
        let key = UnitKey {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            native_key: format!("golden-bash-{call}:0#card"),
            kind: UnitKind::Tool,
        };
        let (_, piece) = store.ledger().latest_piece(&key, 0).unwrap();
        assert_eq!(piece.outcome, Some(PieceOutcome::Posted(message.id)));
    }
    assert_eq!(history.len(), POSTS.len());
    for index in 0..POSTS.len() {
        assert_eq!(history[index].content, POSTS[index].replace("  ?", "  ✓"));
    }
    let edits = || {
        let path = harness.port.ledger.lock().unwrap().clone().unwrap();
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|line| {
                let entry = &line["entry"];
                let card = &entry["entry"];
                (entry["type"] == "tool_card" && card["state"] == "edited")
                    .then(|| card["key"]["native_key"].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>()
    };
    let expected_edits = ["golden-bash-1:0#card", "golden-bash-5:0#card"];
    assert_eq!(edits(), expected_edits);

    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    settle().await;
    advance(Duration::from_secs(4)).await;
    settle().await;
    assert_eq!(
        progress::read(channel).map(|p| (p.debt, p.unsealed)),
        Some((0, false))
    );
    let _ = stop.send(true);
    assert_eq!(task.await.unwrap(), None);
    assert!(harness.alarms.taken().is_empty());
    assert_eq!(harness.port.posts(), POSTS);
    assert_eq!(*harness.port.history.lock().unwrap(), history);
    assert_eq!(edits(), expected_edits);
}
