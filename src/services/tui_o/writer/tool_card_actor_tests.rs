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
async fn live_claude_tool_opens_on_first_tick_and_later_calls_stay_batched() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, source) = switched_over_on(8_800_005, &[]);
    let root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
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
    let call = |id: &str, name: &str| {
        append(
            &path,
            &native(serde_json::json!({
                "type":"assistant", "uuid":id, "apiBlockIndex":0,
                "message":{"id":id,"content":[{"type":"tool_use","id":id,"name":name,"input":{}}]}
            })),
        );
        crate::services::tui_o::store::wake::wake(harness.channel_id);
    };
    let step = |amount| async move {
        advance(amount).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    };

    harness.gate.acquired();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    step(Duration::ZERO).await;
    let first = Instant::now();
    call("first", "Bash");
    step(Duration::ZERO).await;
    step(POLL_INTERVAL).await;
    assert_eq!(first.elapsed(), POLL_INTERVAL);
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);

    call("second", "Read");
    step(Duration::ZERO).await;
    step(POLL_INTERVAL).await;
    call("third", "Grep");
    step(Duration::ZERO).await;
    step(POLL_INTERVAL).await;
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);
    step(POLL_INTERVAL).await;
    assert_eq!(
        harness.port.posts(),
        ["-# ▸ Bash  ?", "-# ▸ Read  ?\n-# ▸ Grep  ?"]
    );
    assert!(harness.port.edits.lock().unwrap().is_empty());
    halt(stop, task).await;
    drop(root);
    drop(live);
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
