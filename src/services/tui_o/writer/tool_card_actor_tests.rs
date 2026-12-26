use super::*;
use crate::services::discord::session_notice::input_notice::input_notice_content;
use crate::services::tui_o::shadow::tap::TuiOConfig;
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
                switch: Arc::new(|| crate::services::tui_o::store::tool_card_switch::Level::Detail),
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
        advance(Duration::from_millis(1_999)).await;
        assert!(cards.expire(Instant::now()).is_empty(), "{provider:?}");
        advance(Duration::from_millis(1)).await;
        let closed = cards.expire(Instant::now());
        let [Derived::Piece(piece)] = closed.as_slice() else {
            panic!("{provider:?}: {closed:?}");
        };
        assert_eq!(piece.unit_key.native_key, format!("{native_key}#card"));
        assert_eq!(piece.tool_card_members, [native_key]);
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
async fn an_observed_first_post_precedes_an_edit_that_just_became_due() {
    card_post_precedes_edit(8_800_007, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_card_retry_behind_an_input_notice_posts_before_the_edit() {
    card_post_precedes_edit(8_800_008, true).await;
}

const NOTICE_REPLY: u64 = 99;

fn seed_notice_retry(harness: &Harness) -> UnitKey {
    use crate::services::tui_o::store::ledger::LocalRetryMark;

    let unit_key = UnitKey {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        native_key: "withheld-notice#card".into(),
        kind: UnitKind::InputNotice,
    };
    let mut store = harness.channel();
    let (serial, anchor_id) = (store.ledger().next_serial(), store.ledger().anchor());
    for entry in [
        LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: Some(Some(NOTICE_REPLY)),
            notice_origin: None,
            serial,
            unit_key: unit_key.clone(),
            piece_index: 0,
            payload: input_notice_content("waiting for source").unwrap(),
            anchor_id,
            epoch: 1,
            nonce: None,
            local_retry: Some(LocalRetryMark::Budget),
        },
        LedgerEntry::NotFound { serial },
    ] {
        store.append_ledger(entry).unwrap();
    }
    unit_key
}

async fn card_post_precedes_edit(channel: u64, notice_first: bool) {
    use crate::services::tui_o::store::ledger::LocalRetryMark;
    use crate::services::tui_o::writer::actor::{POLL_INTERVAL, run_channel_at};
    use crate::services::tui_o::writer::confirm::{FIRST_LOOK, LAST_LOOK};
    use crate::services::tui_o::writer::{
        local_retry, reply_anchor::ReplyRef, test_support::Reply,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, bindings) = live_card_fixture(channel);
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });

    let notice = notice_first.then(|| seed_notice_retry(&harness));
    let first = bare_tool("older", "Bash");
    append(&path, &first);
    let (stop, stopped) = watch::channel(false);
    let start_utc = chrono::Utc::now() - chrono::Duration::from_std(LAST_LOOK).unwrap();
    let started = Instant::now();
    let task = tokio::spawn(run_channel_at(
        harness.writer(),
        ShadowProvider::Claude,
        bindings,
        stopped,
        start_utc,
    ));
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
    assert!(harness.port.edits.lock().unwrap().is_empty());
    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;

    let attempts = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&attempts);
    let lease = Arc::downgrade(&harness.lease);
    *harness.lease.on_acquire.lock().unwrap() = Some(Box::new(move || {
        lease
            .upgrade()
            .unwrap()
            .busy
            .store(count.fetch_add(1, Ordering::SeqCst) == 0, Ordering::SeqCst);
    }));
    advance(Duration::from_secs(1)).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?"]);
    assert!(harness.port.edits.lock().unwrap().is_empty());

    *harness.lease.on_acquire.lock().unwrap() = None;
    harness.lease.busy.store(false, Ordering::SeqCst);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    advance(Duration::from_secs(1)).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?", "-# ▸ Read  ?"]);
    for delay in [FIRST_LOOK, LAST_LOOK - FIRST_LOOK] {
        advance(delay).await;
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(harness.port.edits.lock().unwrap().is_empty());
    }
    let newer = card_key(&harness, "newer");
    let (card_root, due) = {
        let store = harness.channel();
        let ledger = store.ledger();
        let (serial, piece) = ledger.latest_piece(&newer, 0).expect("staged card retry");
        assert_eq!(piece.local_retry, Some(LocalRetryMark::Budget));
        assert_eq!(piece.outcome, Some(PieceOutcome::NotFound));
        let pending = local_retry::pending(ledger).expect("first retry budget");
        if let Some(notice) = &notice {
            assert_eq!(&pending.piece.unit_key, notice);
            assert!(pending.root_serial < serial);
            assert_eq!(pending.piece.reply, Some(ReplyRef::Fixed(NOTICE_REPLY)));
        } else {
            assert_eq!(pending.root_serial, serial);
        }
        assert!(ledger.tool_card_message(&newer).is_none());
        let delay = chrono::Duration::from_std(local_retry::LOCAL_RETRY_DELAY).unwrap();
        (serial, piece.outcome_at.unwrap() + delay)
    };
    assert!(harness.port.edits.lock().unwrap().is_empty());

    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(harness.port.posts(), ["-# ▸ Bash  ?", "-# ▸ Read  ?"]);
    assert!(harness.port.edits.lock().unwrap().is_empty());

    let now = start_utc + chrono::Duration::from_std(started.elapsed()).unwrap();
    let until_due = (due - now).to_std().expect("card retry is not yet due");
    advance(until_due + POLL_INTERVAL).await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        harness.port.posts(),
        ["-# ▸ Bash  ?", "-# ▸ Read  ?", "-# ▸ Read  ?"]
    );
    let store = harness.channel();
    let ledger = store.ledger();
    let (serial, _) = ledger.tool_card_message(&newer).expect("card retry posted");
    let posted = ledger.piece(serial).unwrap();
    assert_eq!(
        posted.local_retry,
        Some(LocalRetryMark::Attempt {
            root_serial: card_root
        })
    );
    assert_eq!(posted.tool_card_members, ["newer:0"]);
    if let Some(notice) = notice {
        let remaining = local_retry::pending(ledger).expect("notice still withheld");
        assert_eq!(remaining.piece.unit_key, notice);
    }
    assert_eq!(*edits_at_post.lock().unwrap(), [0, 0]);
    assert_eq!(
        *harness.port.edits.lock().unwrap(),
        [(older_id, "-# ▸ Bash  ✓".to_owned())]
    );
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn replay_edits_the_posted_card_once_for_two_late_results() {
    use crate::services::tui_o::writer::actor::{Demand, Undelivered};
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, bindings) = live_card_fixture(8_800_002);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(harness.channel_id, "mac-mini")],
    );
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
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

    let result = |id: &str, error: bool| {
        native(serde_json::json!({
            "type": "user", "uuid": format!("result-{id}"),
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "is_error": error, "content": "private"}]},
        }))
    };
    let (stop, task, mut owed, demand) = spawn();
    observed(&mut owed, &demand, true).await;
    let wake = || crate::services::tui_o::store::wake::wake(harness.channel_id);
    append(&path, &result("one", false));
    wake();
    observed(&mut owed, &demand, false).await;
    advance(Duration::from_secs(1)).await;
    append(&path, &result("two", true));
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

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, bindings) = live_card_fixture(8_800_011);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(harness.channel_id, "mac-mini")],
    );
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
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
    use crate::services::tui_o::store::ledger::tool_cards::CardEntry;
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let posted = |serial| LedgerEntry::Posted {
        serial,
        msg_id: 1000,
        tool_card_members: Vec::new(),
        confirmation: None,
        settled_coord: None,
    };
    let ends: [(fn(u64) -> LedgerEntry, Option<u16>, bool); 6] = [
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
        let rows = cards.closed.pop().expect("closed card");
        writer.record(CardEntry::Closed { rows }.into()).unwrap();
        let ledger = writer.store().ledger();
        let (serial, anchor_id) = (ledger.next_serial(), ledger.anchor());
        writer
            .record(LedgerEntry::Prepared {
                tool_card_members: piece.tool_card_members.clone(),
                reply_to: None,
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
    use crate::services::tui_o::store::ledger::tool_cards::CardEntry;
    use std::time::Duration;
    use tokio::time::{Instant, advance};

    let (harness, _path, _bindings) = live_card_fixture(8_800_014);
    let mut writer = harness.writer();
    let mut deriver = UnitDeriver::new(harness.channel_id, ShadowProvider::Codex).with_tool_cards(
        pieces::ToolCardInputs {
            known: Default::default(),
            recorded_cards: Default::default(),
            switch: Arc::new(|| crate::services::tui_o::store::tool_card_switch::Level::Detail),
        },
    );
    let at = chrono::Utc::now();
    let derive = |deriver: &mut UnitDeriver, kind: &str, payload: serde_json::Value| {
        let line = native(serde_json::json!({
            "type": kind, "timestamp": at.to_rfc3339(), "payload": payload,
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
    derive(
        &mut deriver,
        "response_item",
        serde_json::json!({
            "type": "custom_tool_call_output", "call_id": "script",
            "output": [{"type": "input_text", "text": "Script completed\nOutput:"}],
        }),
    );
    let cards = deriver.cards.as_mut().unwrap();
    advance(Duration::from_secs(2)).await;
    let closed = cards.expire(Instant::now());
    let rows = cards.closed.pop().expect("closed card");
    for work in &called {
        assert_eq!(writer.deliver(work).await, Step::Done);
    }
    writer.record(CardEntry::Closed { rows }.into()).unwrap();
    for work in &closed {
        assert_eq!(writer.deliver(work).await, Step::Done);
    }
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 1);
    let waiting = posts[0].strip_suffix('·').expect("no failure yet");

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
    assert_eq!(due.len(), 1, "a late failure must edit the posted card");
    assert!(writer.edit_card(&due[0], cards.edits.edit(&due[0])).await);
    cards.edits.ack(&due[0]);
    assert_eq!(cards.projection_debt(), 0);
    let edits = harness.port.edits.lock().unwrap().clone();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].1, format!("{waiting}✗"));
    drop(writer);
    assert_eq!(harness.channel().ledger().violation(), None);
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
        "-# ▸ Bash  fixture-3  ✓",
        "-# ▸ Bash  fixture-4  ✓",
        "-# ▸ Bash  fixture-5  ?",
        "fixture answer",
    ];
    const FOOTER: &str = "-# ⏱️ 6분 49초 (";
    const CARD_DEADLINES: [u64; 5] = [2_000, 192_703, 195_857, 198_533, 205_090];
    const EDIT_DEADLINES: [u64; 2] = [186_559, 403_099];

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
        for (due, index) in EDIT_DEADLINES.into_iter().zip([0, 4]) {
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
    let (footer, before_footer) = posts.split_last().unwrap();
    assert_eq!(before_footer, POSTS, "sends (ms, text arrived)={trace:?}");
    assert!(footer.starts_with(FOOTER), "{footer}");
    assert_eq!(drained, Some((0, false)));
    assert_eq!(
        &trace[..5],
        &CARD_DEADLINES.map(|at| (u128::from(at), false))
    );

    assert_eq!(
        late_results,
        [
            (186_558, false),
            (186_559, true),
            (403_098, false),
            (403_099, true)
        ]
    );
    let history = harness.port.history.lock().unwrap().clone();
    let store = harness.channel();
    assert!(store.ledger().violation().is_none());
    assert!(store.ledger().unresolved().is_none());
    for (message, call) in history.iter().zip(1..=5) {
        let key = UnitKey {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            native_key: format!("golden-bash-{call}:0#card"),
            kind: UnitKind::Tool,
        };
        let (_, piece) = store.ledger().latest_piece(&key, 0).unwrap();
        assert_eq!(piece.outcome, Some(PieceOutcome::Posted(message.id)));
    }
    assert_eq!(history.len(), posts.len());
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
    assert_eq!(harness.port.posts(), posts);
    assert_eq!(*harness.port.history.lock().unwrap(), history);
    assert_eq!(edits(), expected_edits);
}
