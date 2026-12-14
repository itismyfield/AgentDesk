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
async fn claude_and_codex_cards_close_at_two_seconds() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    for (provider, call_index) in [(ShadowProvider::Claude, 0), (ShadowProvider::Codex, 1)] {
        let (records, native_key) = native_records(provider);
        let mut deriver =
            UnitDeriver::new(8_800_005, provider).with_tool_cards(pieces::ToolCardInputs {
                known: Default::default(),
                recorded_cards: Default::default(),
                switch: Arc::new(|| true),
            });
        let mut start = 0;
        for line in &records[..=call_index] {
            let end = start + line.len() as u64;
            let derived = deriver.derive(&CapturedRecord {
                start,
                end,
                line: line.clone(),
            });
            assert!(
                derived
                    .iter()
                    .all(|item| matches!(item, Derived::Excluded { .. })),
                "{provider:?}: {derived:?}"
            );
            start = end;
        }
        let cards = deriver.cards.as_mut().unwrap();
        advance(Duration::from_millis(124)).await;
        assert!(cards.expire(Instant::now()).is_empty(), "{provider:?}");
        advance(Duration::from_millis(1)).await;
        let closed = cards.expire(Instant::now());
        let [Derived::Piece(piece)] = closed.as_slice() else {
            panic!("{provider:?}: {closed:?}");
        };
        assert_eq!(piece.unit_key.native_key, format!("{native_key}#card"));
        assert_eq!(piece.tool_card_members, [native_key]);
        assert_eq!(piece.payload, "-# ▸ Bash  cargo check  ?");
        assert!(cards.expire(Instant::now()).is_empty());

        cards.resolve("tool-call", Some(false));
        advance(Duration::from_millis(1_999)).await;
        assert!(cards.edits.due(Instant::now()).is_empty());
        advance(Duration::from_millis(1)).await;
        assert_eq!(cards.edits.due(Instant::now()), [piece.unit_key.clone()]);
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
    advance(Duration::from_millis(124)).await;
    tokio::task::yield_now().await;
    assert!(harness.port.posts().is_empty());
    advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    let elapsed = Instant::now() - first;
    assert_eq!(elapsed, Duration::from_millis(125));
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  cargo check  ?"]);

    advance(Duration::from_secs(180) - elapsed).await;
    append(&path, &records[1]);
    halt(stop, task).await;
}

fn live_card_fixture(channel: u64) -> (Harness, std::path::PathBuf, Arc<FakeBindings>) {
    let (harness, path, source) = switched_over_on(channel, &[]);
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
async fn quiet_source_posts_new_tool_in_375_ms_without_a_hook_or_tool_result() {
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, bindings) = live_card_fixture(8_800_006);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });

    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    tokio::task::yield_now().await;
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(1));
    let call = bare_tool("fresh-call", "Bash");
    let start = Instant::now();
    append(&path, &call);
    advance(Duration::from_millis(250)).await;
    tokio::task::yield_now().await;
    assert!(harness.port.posts().is_empty());
    advance(Duration::from_millis(125)).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(Instant::now() - start, Duration::from_millis(375));
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);
    let key = card_key(&harness, "fresh-call");
    let receipt = harness.channel().ledger().tool_card_message(&key).unwrap();
    assert_eq!(*harness.port.prepared_before_post.lock().unwrap(), [true]);

    append(&path, &call);
    advance(Duration::from_millis(250)).await;
    tokio::task::yield_now().await;
    assert_eq!(
        harness.channel().cursors().next().unwrap().captured_through,
        (2 * call.len()) as u64,
    );
    advance(Duration::from_millis(125)).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);
    assert_eq!(
        harness.channel().ledger().tool_card_message(&key),
        Some(receipt)
    );
}

#[tokio::test(start_paused = true)]
async fn an_observed_first_post_precedes_an_edit_that_just_became_due() {
    use std::time::Duration;
    use tokio::time::advance;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, bindings) = live_card_fixture(8_800_007);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });

    let first = bare_tool("older", "Bash");
    append(&path, &first);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    tokio::task::yield_now().await;
    for _ in 0..2 {
        advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);
    let key = card_key(&harness, "older");
    let (_, older_id) = harness.channel().ledger().tool_card_message(&key).unwrap();

    let result = native(serde_json::json!({
        "type": "user", "uuid": "older-result",
        "message": {"content": [{
            "type": "tool_result", "tool_use_id": "older", "is_error": false, "content": "fixture result"
        }]},
    }));
    append(&path, &result);
    crate::services::tui_o::store::wake::wake(harness.channel_id);
    tokio::task::yield_now().await;
    assert_eq!(
        harness.channel().cursors().next().unwrap().captured_through,
        (first.len() + result.len()) as u64,
    );
    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    advance(Duration::from_millis(990)).await;
    tokio::task::yield_now().await;
    assert!(harness.port.edits.lock().unwrap().is_empty());

    let edits_at_post = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observe = Arc::clone(&edits_at_post);
    let edits = Arc::clone(&harness.port.edits);
    *harness.port.on_construct.lock().unwrap() = Some(Box::new(move || {
        observe.lock().unwrap().push(edits.lock().unwrap().len());
    }));
    append(&path, &bare_tool("newer", "Read"));
    advance(Duration::from_millis(10)).await;
    tokio::task::yield_now().await;
    advance(Duration::from_millis(125)).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?", "-# ▸ Read  ?"]);
    assert_eq!(*edits_at_post.lock().unwrap(), [0]);
    assert_eq!(
        *harness.port.edits.lock().unwrap(),
        [(older_id, "-# ▸ Bash  ✓".to_owned())]
    );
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
    for _ in 0..2 {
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
    if result_before_body {
        results();
    }
    step().await;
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
