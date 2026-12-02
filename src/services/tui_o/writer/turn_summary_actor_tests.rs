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
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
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
