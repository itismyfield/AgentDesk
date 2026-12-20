use super::*;

async fn wait_posts(harness: &Harness, task: &Actor, expected: usize) {
    for _ in 0..20 {
        polls(1).await;
        if harness.port.posts().len() >= expected || task.is_finished() {
            break;
        }
    }
    assert_eq!(
        harness.port.posts().len(),
        expected,
        "{:?}",
        harness.alarms.taken()
    );
}

/// A Claude transcript left mid-turn before a restart cannot take the next turn's summary.
#[tokio::test(start_paused = true)]
async fn after_boot_a_turn_left_open_in_another_transcript_keeps_the_first_turns_summary() {
    let channel = 585_803;
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let mut paths = Vec::new();
    let harness = Harness::build_channel(channel, |runtime| {
        let sources = ["stale", "live"].map(|name| {
            let path = runtime.join(format!("{name}.jsonl"));
            std::fs::write(&path, b"").unwrap();
            let source_id = source_id_for(name, &path).unwrap();
            paths.push(path);
            InitSource {
                source_id,
                delivery_start: 0,
                prefix_hash: hex::encode(Sha256::digest(b"")),
            }
        });
        sources.to_vec()
    });
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    admission::set_ready_for_tests(channel, false);
    let bindings = Arc::new(FakeBindings::new());
    let sources: Vec<_> = harness
        .channel()
        .cursors()
        .map(|c| c.source.clone())
        .collect();
    for (seq, source) in (1..).zip(sources) {
        let target = BindingTarget::Source(source);
        let mut startup = bound(seq, None, target, BindingCause::Startup, None);
        startup.channel_id = channel;
        bindings.commit(startup);
    }
    harness.gate.acquired();
    let prompt = |at: &str| {
        native(serde_json::json!({"type":"user","timestamp":at,"message":{"content":"question"}}))
    };
    let body = |id: &str, text: &str, at: &str| {
        native(
            serde_json::json!({"type":"assistant","timestamp":at,"apiBlockIndex":0,
            "message":{"id":id,"content":[{"type":"text","text":text}]}}),
        )
    };
    // The earlier provider process stopped after its answer, before Claude closed the turn.
    let (stop, task) = spawn_with(
        harness.writer(),
        ShadowProvider::Claude,
        Arc::clone(&bindings),
    );
    append(&paths[0], &prompt("2026-10-28T00:43:58Z"));
    append(
        &paths[0],
        &body("stale-body", "stale answer", "2026-10-28T00:44:01Z"),
    );
    wait_posts(&harness, &task, 1).await;
    halt(stop, task).await;
    crate::services::tui_o::writer::boot::capture();
    let (stop, stopped) = watch::channel(false);
    let (resumed, mut ready) = watch::channel(false);
    let task = tokio::spawn(crate::services::tui_o::writer::actor::run_channel(
        harness.writer(),
        ShadowProvider::Claude,
        bindings,
        stopped,
        resumed,
    ));
    tokio::time::timeout(POLL_INTERVAL, ready.wait_for(|ready| *ready))
        .await
        .expect("writer must finish resuming before the live turn")
        .unwrap();
    append(&paths[1], &prompt("2026-11-01T15:55:38Z"));
    append(
        &paths[1],
        &body("live-body", "live answer", "2026-11-01T15:55:41Z"),
    );
    append(
        &paths[1],
        &native(
            serde_json::json!({"type":"system","subtype":"stop_hook_summary",
            "timestamp":"2026-11-01T15:55:45Z"}),
        ),
    );
    wait_posts(&harness, &task, 3).await;
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(
        harness.port.posts(),
        ["stale answer", "live answer", "-# ⏱️ 7초 (00:55)"]
    );
    let events = crate::services::tui_o::writer::boot::events();
    assert!(
        events
            .iter()
            .any(|event| event.channel == channel && event.stage == "first_post"),
        "the restarted writer posts the live turn as its first post"
    );
    let summary = |id: &str| UnitKey {
        channel_id: channel,
        provider: ShadowProvider::Claude,
        kind: UnitKind::Tool,
        native_key: format!("{id}:0#turn_end"),
    };
    let store = harness.channel();
    let ledger = store.ledger();
    let (_, piece) = ledger.latest_piece(&summary("live-body"), 0).unwrap();
    assert!(matches!(piece.outcome, Some(PieceOutcome::Posted(_))));
    assert!(ledger.latest_piece(&summary("stale-body"), 0).is_none());
}

enum BacklogCase {
    FirstBoot,
    SecondBoot,
    OpenCard,
    LateResult,
}

fn backlog_prompt(turn: u32) -> Vec<u8> {
    native(serde_json::json!({
        "type": "user", "uuid": format!("prompt-{turn}"),
        "timestamp": format!("2026-11-01T15:55:{turn}1Z"),
        "message": {"content": format!("question {turn}")}
    }))
}

fn append_backlog_turn(path: &Path, turn: u32, answer: &str) {
    append(path, &backlog_prompt(turn));
    append(path, &bare_tool(&format!("tool-{turn}"), "Read"));
    append(
        path,
        &native(serde_json::json!({
            "type": "assistant", "uuid": format!("thought-{turn}"), "apiBlockIndex": 0,
            "message": {"id": format!("thought-{turn}"), "content": [{
                "type": "thinking", "thinking": format!("thinking about {turn}")
            }]}
        })),
    );
    append(path, &row(&format!("answer-{turn}"), answer));
}

fn append_backlog_stop(path: &Path, turn: u32) {
    append(
        path,
        &native(serde_json::json!({
            "type": "system", "subtype": "stop_hook_summary",
            "timestamp": format!("2026-11-01T15:55:{turn}9Z")
        })),
    );
}

fn assert_stale_backlog_ledger(harness: &Harness) {
    let store = harness.channel();
    let ledger = store.ledger();
    let key = |native_key: String, kind| UnitKey {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        native_key,
        kind,
    };
    for turn in 1..=2 {
        for key in [
            key(format!("tool-{turn}:0#card"), UnitKind::Tool),
            key(format!("thought-{turn}:0"), UnitKind::Body),
            key(format!("tool-{turn}:0#turn_end"), UnitKind::Tool),
        ] {
            assert_eq!(ledger.excluded(&key), Some("stale_backlog"), "{key:?}");
        }
        assert_ne!(
            ledger.excluded(&key(format!("answer-{turn}:0"), UnitKind::Body)),
            Some("stale_backlog")
        );
    }
}

async fn drain_backlog_actor() {
    for _ in 0..6 {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(POLL_INTERVAL).await;
    }
}

async fn stale_backlog_case(channel: u64, case: BacklogCase) {
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (harness, path, bindings) = live_card_fixture(channel);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(channel, "mac-mini")],
    );
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(TuiOConfig::default()),
        ..crate::config::Config::default()
    });
    admission::set_ready_for_tests(channel, false);
    append_backlog_turn(&path, 1, "first final answer");
    append_backlog_stop(&path, 1);
    append_backlog_turn(&path, 2, "second final answer");
    let stop_in_native_tail = matches!(case, BacklogCase::FirstBoot);
    if !stop_in_native_tail {
        append_backlog_stop(&path, 2);
    }
    let open = matches!(case, BacklogCase::OpenCard);
    if open {
        append(&path, &backlog_prompt(3));
        append(&path, &bare_tool("tool-3", "Bash"));
    }
    {
        let mut store = harness.channel();
        let source = store.cursors().next().unwrap().source.clone();
        let mut capture = SourceCapture::open(source, 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("expected captured backlog")
        };
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    }
    if stop_in_native_tail {
        append_backlog_stop(&path, 2);
    }
    let spawn = || spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    let (stop, task) = spawn();
    drain_backlog_actor().await;
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 3 + usize::from(open), "{posts:?}");
    assert_eq!(
        posts
            .iter()
            .filter(|post| post.ends_with("final answer"))
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["first final answer", "second final answer"]
    );
    assert!(
        posts
            .iter()
            .any(|post| post.contains("진행 표시 6건을 생략")),
        "one notice states the number omitted: {posts:?}"
    );
    assert_stale_backlog_ledger(&harness);

    if matches!(case, BacklogCase::OpenCard | BacklogCase::LateResult) {
        let id = if open { "tool-3" } else { "tool-2" };
        append(
            &path,
            &native(serde_json::json!({
                "type": "user", "uuid": format!("result-{id}"),
                "message": {"content": [{
                    "type": "tool_result", "tool_use_id": id,
                    "is_error": false, "content": "result"
                }]}
            })),
        );
        append(&path, &row("after-result", "body after the tool result"));
        if open {
            append_backlog_stop(&path, 3);
        }
        crate::services::tui_o::store::wake::wake(channel);
        drain_backlog_actor().await;
        let mut expected = posts.clone();
        expected.push("body after the tool result".to_owned());
        let after = harness.port.posts();
        if open {
            let (footer, before_footer) = after.split_last().unwrap();
            assert_eq!(before_footer, expected);
            assert!(footer.starts_with("-# ⏱️ 8초 ("), "{footer}");
        } else {
            assert_eq!(after, expected);
        }
        let edits = harness.port.edits.lock().unwrap();
        if open {
            assert!(posts.iter().any(|post| post == "-# ▸ Bash  ?"));
            let history = harness.port.history.lock().unwrap();
            let card = history
                .iter()
                .find(|message| message.content == "-# ▸ Bash  ✓")
                .expect("the posted Bash card was updated");
            assert_eq!(*edits, [(card.id, "-# ▸ Bash  ✓".to_owned())]);
        } else {
            assert!(edits.is_empty());
        }
        assert_stale_backlog_ledger(&harness);
    }
    assert!(!task.is_finished());
    assert!(harness.alarms.taken().is_empty());
    halt(stop, task).await;

    if matches!(case, BacklogCase::SecondBoot) {
        let (stop, task) = spawn();
        drain_backlog_actor().await;
        assert!(!task.is_finished());
        assert_eq!(harness.port.posts(), posts);
        assert_stale_backlog_ledger(&harness);
        assert!(harness.alarms.taken().is_empty());
        halt(stop, task).await;
    }
}

#[tokio::test(start_paused = true)]
async fn boot_posts_two_ended_answers_and_excludes_six_stale_progress_units() {
    stale_backlog_case(8_801_101, BacklogCase::FirstBoot).await;
}

#[tokio::test(start_paused = true)]
async fn second_boot_reposts_neither_excluded_progress_nor_answers_or_notice() {
    stale_backlog_case(8_801_102, BacklogCase::SecondBoot).await;
}

#[tokio::test(start_paused = true)]
async fn boot_preserves_the_open_turns_card_and_applies_its_late_result() {
    stale_backlog_case(8_801_103, BacklogCase::OpenCard).await;
}

#[tokio::test(start_paused = true)]
async fn late_card_result_does_not_edit_or_post_excluded_progress() {
    stale_backlog_case(8_801_104, BacklogCase::LateResult).await;
}
