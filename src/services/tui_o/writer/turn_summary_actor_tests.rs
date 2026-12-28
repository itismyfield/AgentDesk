use super::*;

#[tokio::test(start_paused = true)]
async fn after_boot_a_turn_left_open_in_another_transcript_keeps_the_first_turns_summary() {
    let channel = 585_803;
    let _live = live_config_guard();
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
    let _root = install_writer_config(&harness);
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

#[tokio::test(start_paused = true)]
async fn an_answer_after_a_mid_turn_exit_counts_time_from_its_own_input() {
    let _live = live_config_guard();
    let cases = [
        ("live", true, true, true, true, 0, 10),
        ("before-restart", true, true, true, true, 1, 10),
        ("during-restart", true, true, true, true, 2, 10),
        ("same-execution-new-binding", false, true, true, true, 0, 50),
        ("unproven-next-input", true, true, true, false, 0, 50),
        ("unproven-first-input", true, true, false, true, 0, 50),
        ("no-first-body", true, false, true, true, 0, 10),
        ("previously-settled-footer", true, true, true, true, 3, 50),
        ("resolved-pending", true, true, true, true, 4, 10),
    ];
    for (index, (case, changed, first_body, known_first, known_next, restart, elapsed)) in
        cases.into_iter().enumerate()
    {
        let channel = 8_801_200 + index as u64;
        let (harness, path, source) = switched_over_on(channel, &[]);
        let _root = install_writer_config(&harness);
        let bindings = Arc::new(FakeBindings::new());
        let mut a = bound(
            1,
            None,
            BindingTarget::Source(source.clone()),
            BindingCause::Startup,
            None,
        );
        a.channel_id = channel;
        a.execution_nonce = "a".repeat(32);
        a.committed_at = "2026-11-01T15:54:59Z".parse().unwrap();
        let mut b = bound(
            2,
            Some(&source),
            BindingTarget::Source(source.clone()),
            BindingCause::Resume,
            None,
        );
        b.channel_id = channel;
        b.execution_nonce = if changed {
            "b".repeat(32)
        } else {
            a.execution_nonce.clone()
        };
        b.committed_at = "2026-11-01T15:55:39Z".parse().unwrap();
        if restart == 4 {
            if let BindingRecord::Bound { new, .. } = &mut b.record {
                *new = BindingTarget::Pending {
                    payload_session_id: source.session_id.clone(),
                    payload_transcript_path: source.path.clone(),
                };
            }
        }
        bindings.commit(a);
        harness.gate.acquired();
        let spawn = || spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        let prompt = |id: &str, at: &str, known: bool| {
            let mut value = serde_json::json!({"type":"user","uuid":id,"timestamp":at,
                "message":{"content":format!("[User: fixture (ID: 1)]\n{id}")}});
            if known {
                value["sessionId"] = source.session_id.clone().into();
            }
            native(value)
        };
        let (mut stop, mut task) = spawn();
        append(&path, &prompt("first", "2026-11-01T15:55:00Z", known_first));
        let initial = usize::from(first_body);
        if first_body {
            append(
                &path,
                &native(serde_json::json!({
                    "type":"assistant","timestamp":"2026-11-01T15:55:03Z","apiBlockIndex":0,
                    "sessionId":source.session_id,"effort":"high",
                    "message":{"id":"old","model":"prior-model",
                        "usage":{"input_tokens":100000},
                        "content":[{"type":"text","text":"interrupted answer"}]}
                })),
            );
            wait_posts(&harness, &task, initial).await;
        } else {
            polls(3).await;
        }
        if restart == 1 {
            halt(stop, task).await;
            bindings.commit(b.clone());
            (stop, task) = spawn();
        } else if restart != 3 {
            bindings.commit(b.clone());
        }
        if restart == 4 {
            let mut resolved = event(3, BindingRecord::Resolved {
                resolves_seq: 2,
                source: source.clone(),
            }, "2026-11-01T15:55:41Z".parse().unwrap());
            resolved.channel_id = channel;
            resolved.execution_nonce.clone_from(&b.execution_nonce);
            bindings.commit(resolved);
        }
        append(&path, &prompt("next", "2026-11-01T15:55:40Z", known_next));
        append(
            &path,
            &native(serde_json::json!({
                "type":"assistant","timestamp":"2026-11-01T15:55:50Z","apiBlockIndex":0,
                "sessionId":source.session_id,
                "message":{"id":"own","content":[{"type":"text","text":"next answer"}]}
            })),
        );
        wait_posts(&harness, &task, initial + 1).await;
        if restart == 2 {
            halt(stop, task).await;
            (stop, task) = spawn();
        }
        append(
            &path,
            &native(serde_json::json!({
                "type":"system","subtype":"stop_hook_summary","timestamp":"2026-11-01T15:55:50Z"
            })),
        );
        wait_posts(&harness, &task, initial + 2).await;
        halt(stop, task).await;
        let posts = harness.port.posts();
        if first_body {
            assert_eq!(posts[0], "interrupted answer", "{case}");
        }
        assert_eq!(posts[initial], "next answer", "{case}");
        let footer = &posts[initial + 1];
        assert!(
            footer.starts_with(&format!("-# ⏱️ {elapsed}초 (00:55)")),
            "{case}: {footer}"
        );
        let key = |id| UnitKey {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            kind: UnitKind::Tool,
            native_key: format!("{id}:0#turn_end"),
        };
        let own = elapsed == 10;
        if own {
            assert!(
                !footer.contains("prior-model")
                    && !footer.contains("high")
                    && !footer.contains("📦"),
                "{case}: {footer}"
            );
        }
        {
            let store = harness.channel();
            let ledger = store.ledger();
            assert!(
                ledger
                    .latest_piece(&key(if own { "old" } else { "own" }), 0)
                    .is_none(),
                "{case}"
            );
            assert_eq!(
                ledger.excluded(&key("old")),
                (own && first_body).then_some("turn_summary_replaced"),
                "{case}"
            );
            let (_, piece) = ledger
                .latest_piece(&key(if own { "own" } else { "old" }), 0)
                .unwrap();
            assert!(
                matches!(piece.outcome, Some(PieceOutcome::Posted(_))),
                "{case}"
            );
        }
        if restart == 3 {
            bindings.commit(b);
        }
        let (stop, task) = spawn();
        polls(6).await;
        halt(stop, task).await;
        assert_eq!(harness.port.posts(), posts, "{case}");
        let store = harness.channel();
        assert_eq!(
            store.ledger().excluded(&key("old")),
            (own && first_body).then_some("turn_summary_replaced"),
            "{case}"
        );
    }
}

enum BacklogCase {
    FirstBoot,
    SecondBoot,
    OpenCard,
    LateResult,
    LateRepl,
    EmptyBindingSession,
}

const BACKLOG_SESSION: &str = "11111111-1111-4111-8111-111111111111";

fn backlog_append(path: &Path, session: Option<&str>, line: Vec<u8>) {
    let mut value: serde_json::Value = serde_json::from_slice(&line).unwrap();
    if let Some(session) = session {
        value["sessionId"] = session.into();
    }
    append(path, &native(value));
}

fn empty_session_fixture(channel: u64) -> (Harness, std::path::PathBuf, Arc<FakeBindings>) {
    let (harness, path, source) =
        crate::services::tui_o::writer::test_support::switched_over_with_session(channel, "", &[]);
    let bindings = startup_bindings(channel, source);
    harness.gate.acquired();
    (harness, path, bindings)
}

fn backlog_prompt(turn: u32) -> Vec<u8> {
    native(serde_json::json!({
        "type": "user", "uuid": format!("prompt-{turn}"),
        "timestamp": format!("2026-11-01T15:55:{turn}1Z"),
        "message": {"content": format!("question {turn}")}
    }))
}

fn append_backlog_turn(path: &Path, turn: u32, answer: &str, session: Option<&str>) {
    if session.is_some() {
        backlog_append(
            path,
            session,
            native(serde_json::json!({
                "type": "assistant", "uuid": format!("resume-{turn}"), "isApiErrorMessage": false,
                "message": {"id": format!("resume-{turn}"), "model": "<synthetic>",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "No response requested."}]}
            })),
        );
    }
    backlog_append(path, session, backlog_prompt(turn));
    append_backlog_progress(path, turn, answer, session, "Read");
}

fn append_backlog_progress(
    path: &Path,
    turn: u32,
    answer: &str,
    session: Option<&str>,
    name: &str,
) {
    backlog_append(path, session, bare_tool(&format!("tool-{turn}"), name));
    if name == "REPL" {
        append(
            path,
            &native(serde_json::json!({
                "type":"user","uuid":"dispatch",
                "message":{"content":[{"type":"tool_result","tool_use_id":"tool-2","content":"dispatched"}]},
                "toolUseResult":{"asyncDispatched":true,"evalId":7}
            })),
        );
    }
    backlog_append(
        path,
        session,
        native(serde_json::json!({
            "type": "assistant", "uuid": format!("thought-{turn}"), "apiBlockIndex": 0,
            "message": {"id": format!("thought-{turn}"), "content": [{
                "type": "thinking", "thinking": format!("thinking about {turn}")
            }]}
        })),
    );
    backlog_append(path, session, row(&format!("answer-{turn}"), answer));
}

fn append_backlog_stop(path: &Path, turn: u32, session: Option<&str>) {
    backlog_append(
        path,
        session,
        native(serde_json::json!({
            "type": "system", "subtype": "stop_hook_summary",
            "timestamp": format!("2026-11-01T15:55:{turn}9Z")
        })),
    );
}

fn assert_posted_footer(harness: &Harness, native_key: String) {
    let key = UnitKey {
        channel_id: harness.channel_id,
        provider: ShadowProvider::Claude,
        native_key,
        kind: UnitKind::Tool,
    };
    let store = harness.channel();
    let (_, footer) = store.ledger().latest_piece(&key, 0).expect("footer sent");
    assert!(matches!(footer.outcome, Some(PieceOutcome::Posted(_))));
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
        ] {
            assert_eq!(ledger.excluded(&key), Some("stale_backlog"), "{key:?}");
        }
        assert_ne!(
            ledger.excluded(&key(format!("answer-{turn}:0"), UnitKind::Body)),
            Some("stale_backlog")
        );
        assert_posted_footer(harness, format!("tool-{turn}:0#turn_end"));
    }
}

fn spool_backlog(harness: &Harness) {
    let mut store = harness.channel();
    let source = store.cursors().next().unwrap().source.clone();
    let mut capture = SourceCapture::open(source, 0).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("expected captured backlog")
    };
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
}

async fn drain_backlog_actor() {
    polls(6).await;
}

async fn stale_backlog_case(channel: u64, case: BacklogCase) {
    let _live = live_config_guard();
    let session = matches!(case, BacklogCase::EmptyBindingSession).then_some(BACKLOG_SESSION);
    let (harness, path, bindings) = match session {
        Some(_) => empty_session_fixture(channel),
        None => live_card_fixture(channel),
    };
    let _scene = stale_scene(channel, &harness);
    append_backlog_turn(&path, 1, "first final answer", session);
    append_backlog_stop(&path, 1, session);
    let repl = matches!(case, BacklogCase::LateRepl);
    if repl {
        append(&path, &backlog_prompt(2));
        append_backlog_progress(&path, 2, "second final answer", session, "REPL");
    } else {
        append_backlog_turn(&path, 2, "second final answer", session);
    }
    let stop_in_native_tail = matches!(case, BacklogCase::FirstBoot);
    if !stop_in_native_tail {
        append_backlog_stop(&path, 2, session);
    }
    let open = matches!(case, BacklogCase::OpenCard);
    if open {
        append(&path, &backlog_prompt(3));
        append(&path, &bare_tool("tool-3", "Bash"));
    }
    spool_backlog(&harness);
    if stop_in_native_tail {
        append_backlog_stop(&path, 2, session);
    }
    let spawn = || spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    let (stop, task) = spawn();
    drain_backlog_actor().await;
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 4 + usize::from(open), "{posts:?}");
    assert_eq!(
        posts
            .iter()
            .filter(|post| post.ends_with("final answer"))
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["first final answer", "second final answer"]
    );
    let footers = posts
        .iter()
        .filter(|post| post.starts_with("-# ⏱️ 8초 ("))
        .count();
    assert_eq!(footers, 2, "{posts:?}");
    assert_stale_backlog_ledger(&harness);

    if repl || matches!(case, BacklogCase::OpenCard | BacklogCase::LateResult) {
        if repl {
            append(
                &path,
                &native(serde_json::json!({
                    "type":"attachment","uuid":"settled","attachment":{"type":"poll_events","envelopes":[
                        r#"<event nonce="n" kind="repl-eval" eval="7" status="settled"><result>3</result></event>"#
                    ]}
                })),
            );
        } else {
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
        }
        append(&path, &row("after-result", "body after the tool result"));
        if open {
            append_backlog_stop(&path, 3, None);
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

    if repl || matches!(case, BacklogCase::SecondBoot) {
        let posts = if repl { harness.port.posts() } else { posts };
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
async fn boot_posts_two_ended_answers_with_footers_and_excludes_four_stale_progress_units() {
    crate::services::tui_o::writer::boot::capture();
    stale_backlog_case(8_801_101, BacklogCase::FirstBoot).await;
    let excluded: Vec<_> = crate::services::tui_o::writer::boot::events()
        .into_iter()
        .filter(|event| event.stage == "stale_backlog")
        .map(|event| event.details.replay.excluded)
        .collect();
    assert_eq!(excluded, [4]);
}

#[tokio::test(start_paused = true)]
async fn a_turn_answered_across_a_restart_posts_its_answer_and_footer_without_a_notice() {
    let _live = live_config_guard();
    for (channel, tools) in [(8_801_111, true), (8_801_112, false)] {
        let (harness, path, bindings) = live_card_fixture(channel);
        let _scene = stale_scene(channel, &harness);
        let spawn = || spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        let (stop, task) = spawn();
        append(&path, &backlog_prompt(1));
        drain_backlog_actor().await;
        halt(stop, task).await;
        assert!(harness.port.posts().is_empty());

        if tools {
            append(&path, &bare_tool("tool-1", "Read"));
        }
        append(&path, &row("answer-1", "R1E5-OK"));
        append_backlog_stop(&path, 1, None);
        let (stop, task) = spawn();
        drain_backlog_actor().await;
        halt(stop, task).await;
        let posts = harness.port.posts();
        let [answer, footer] = &posts[..] else {
            panic!("tools={tools}: {posts:?}");
        };
        assert_eq!(answer, "R1E5-OK", "tools={tools}");
        assert!(footer.starts_with("-# ⏱️ 8초 ("), "tools={tools}: {footer}");
        assert_eq!(harness.alarms.taken(), [], "tools={tools}");
    }
}

#[tokio::test(start_paused = true)]
async fn boot_excludes_the_stale_progress_of_a_failed_turn_and_posts_its_cause() {
    failed_turn_with_quota(8_801_106, Some(4_102_444_837)).await;
    failed_turn_with_quota(8_801_107, None).await;
}

async fn failed_turn_with_quota(channel: u64, reset: Option<i64>) {
    use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
    use crate::services::tui_o::store::restart_end::TurnFailure;

    let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(env_lock);
    let (harness, path, source) = switched_over_on(channel, &[]);
    let _scene = stale_scene(channel, &harness);
    harness.gate.acquired();
    let target = BindingTarget::Source(source);
    let mut binding = bound(1, None, target, BindingCause::Startup, None);
    binding.channel_id = channel;
    binding.execution_nonce = "e".repeat(32);

    append_backlog_turn(&path, 1, "first final answer", None);
    append_backlog_stop(&path, 1, None);
    append_backlog_turn(&path, 2, "second answer", None);
    append_restart_end(
        &harness,
        &path,
        &binding,
        Some(TurnFailure {
            error: Some("rate_limit".into()),
        }),
    );
    let _tmp = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "TMPDIR",
        harness._runtime.path(),
    );
    let root = record_dir();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        record_path(&root, "s1"),
        serde_json::json!({"session_id":"s1", "rate_limits":{
            "five_hour":{"used_percentage":24,"resets_at":reset.map(|at| at - 3600)},
            "seven_day":{"used_percentage":100,"resets_at":reset}
        }})
        .to_string(),
    )
    .unwrap();
    let error = if reset.is_some() {
        "You've hit your weekly limit · resets Dec 29, 4pm (Asia/Seoul) · out of usage credits"
    } else {
        "You've hit your weekly limit · resets 2pm (Asia/Seoul) · out of usage credits"
    };
    append(
        &path,
        &native(serde_json::json!({
            "type": "assistant", "uuid": "error-2", "sessionId": "s1", "isApiErrorMessage": true,
            "error": "rate_limit", "timestamp": "2026-11-01T15:55:29Z",
            "message": {"id": "error-2", "role": "assistant",
                "content": [{"type": "text", "text": error}]}
        })),
    );
    spool_backlog(&harness);
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(binding);

    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    polls(6).await;
    assert_eq!(harness.alarms.taken(), []);
    let posts = harness.port.posts();
    for text in [
        "first final answer",
        "second answer",
        error,
        "계정 사용량 한도에 도달했어요.",
        "-# ⏱️ 8초 (",
    ] {
        let shown = posts.iter().filter(|post| post.contains(text)).count();
        assert_eq!(shown, 1, "{text}: {posts:?}");
    }
    let footer = posts
        .iter()
        .find(|post| post.contains("계정 사용량 한도"))
        .unwrap();
    assert_eq!(
        footer
            .lines()
            .filter(|line| line.starts_with("재설정 시각은"))
            .collect::<Vec<_>>(),
        reset
            .map(|_| "재설정 시각은 2100-01-01 09:00:37 KST입니다.")
            .as_slice(),
    );
    assert_eq!(posts.len(), 5, "{posts:?}");
    let last_completed = card_key(&harness, "tool-1")
        .native_key
        .replace("#card", "#turn_end");
    assert_posted_footer(&harness, last_completed);
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn second_boot_reposts_neither_excluded_progress_nor_answers_or_footers() {
    stale_backlog_case(8_801_102, BacklogCase::SecondBoot).await;
}

#[tokio::test(start_paused = true)]
async fn boot_preserves_the_open_turns_card_and_applies_its_late_result() {
    stale_backlog_case(8_801_103, BacklogCase::OpenCard).await;
}

#[tokio::test(start_paused = true)]
async fn excluded_repl_completion_preserves_following_answer_across_restart() {
    stale_backlog_case(8_801_199, BacklogCase::LateRepl).await;
}

#[tokio::test(start_paused = true)]
async fn late_card_result_does_not_edit_or_post_excluded_progress() {
    stale_backlog_case(8_801_104, BacklogCase::LateResult).await;
}

#[tokio::test(start_paused = true)]
async fn boot_excludes_stale_progress_when_claude_binding_session_id_is_empty() {
    stale_backlog_case(8_801_105, BacklogCase::EmptyBindingSession).await;
    use crate::services::tui_o::writer::deliver::Step;
    use crate::services::tui_o::writer::local_retry;
    use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
    use crate::services::tui_o::writer::test_support::{BOT, Reply, piece};

    let harness = Harness::new();
    harness.gate.acquired();
    harness.port.say(BOT + 1, "readable");
    let mut writer = harness.writer();
    let answer = "answer while the restart witness stays unreadable";
    let footer = Derived::Piece(PieceWork {
        tool_card_members: Vec::new(),
        unit_key: UnitKey {
            channel_id: harness.channel_id,
            provider: ShadowProvider::Claude,
            native_key: "held-body:0#turn_end".into(),
            kind: UnitKind::Tool,
        },
        index: 0,
        payload: "-# ⏱️ 7초 (00:55)".into(),
        notice_origin: None,
        reply: None,
    });
    for item in [piece("held-body", answer), footer] {
        harness
            .port
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Unsent);
        let before = harness.port.posts().len();
        assert_eq!(writer.deliver(&item).await, Step::Done);
        let due = local_retry::pending(writer.store().ledger()).unwrap().due;
        assert_eq!(
            writer
                .retry_local_with_boot_hold(due - chrono::Duration::nanoseconds(1), true)
                .await,
            Step::LeaseBusy
        );
        let step = writer.retry_local_with_boot_hold(due, true).await;
        assert_eq!(step, Step::Done);
        assert_eq!(harness.port.posts().len(), before + 2);
    }
    assert_eq!(
        harness.port.posts(),
        [answer, answer, "-# ⏱️ 7초 (00:55)", "-# ⏱️ 7초 (00:55)"]
    );
}

#[tokio::test(start_paused = true)]
async fn boot_hold_keeps_a_posted_thinking_blocks_retried_piece_after_restart() {
    use crate::services::tui_o::shadow::THINKING_LABEL;
    use crate::services::tui_o::writer::deliver::Step;
    use crate::services::tui_o::writer::local_retry;
    use crate::services::tui_o::writer::pieces::{Derived, PieceWork};
    use crate::services::tui_o::writer::test_support::{BOT, Reply, unit};

    let harness = Harness::new();
    harness.gate.acquired();
    harness.port.say(BOT + 1, "readable");
    let head = format!("{THINKING_LABEL}thinking head");
    let thinking = |index: u32, payload: &str| {
        Derived::Piece(PieceWork {
            tool_card_members: Vec::new(),
            unit_key: unit("thought-tail:0"),
            index,
            payload: payload.into(),
            notice_origin: None,
            reply: None,
        })
    };
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&thinking(0, &head)).await, Step::Done);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    assert_eq!(
        writer.deliver(&thinking(1, "thinking tail")).await,
        Step::Done
    );
    drop(writer);
    let mut writer = harness.writer();
    let (_, head_record) = writer
        .store()
        .ledger()
        .latest_piece(&unit("thought-tail:0"), 0)
        .unwrap();
    assert_eq!(head_record.payload, "");
    let due = local_retry::pending(writer.store().ledger()).unwrap().due;
    assert_eq!(
        writer.retry_local_with_boot_hold(due, true).await,
        Step::LeaseBusy
    );
    assert_eq!(harness.port.posts(), [head.as_str(), "thinking tail"]);
}

fn stale_scene(
    channel: u64,
    harness: &Harness,
) -> (
    crate::config::TestEnvVarGuard,
    crate::config::session_hosts::ForcedSessionHosts,
) {
    let hosts =
        crate::config::session_hosts::force_for_test(Some("mac-mini"), &[(channel, "mac-mini")]);
    (install_writer_config(harness), hosts)
}

async fn released_confirmation_case(channel: u64, rebound: bool) {
    use crate::services::tui_o::writer::test_support::Reply;
    use std::sync::atomic::Ordering;

    let _live = live_config_guard();
    let (harness, mut path, bindings) = live_card_fixture(channel);
    let _scene = stale_scene(channel, &harness);
    let old = harness.channel().cursors().next().unwrap().source.clone();
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    drain_backlog_actor().await;
    assert!(harness.port.posts().is_empty());

    harness.port.unreadable.store(true, Ordering::SeqCst);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    append(&path, &row("blocked", "blocked answer"));
    wait_posts(&harness, &task, 1).await;
    append_backlog_stop(&path, if rebound { 5 } else { 0 }, None);
    if rebound {
        path = path.with_file_name("next.jsonl");
        std::fs::write(&path, b"").unwrap();
        let next = BindingTarget::Source(source_id_for("s2", &path).unwrap());
        let mut hop = bound(2, Some(&old), next, BindingCause::Clear, None);
        hop.channel_id = channel;
        bindings.commit(hop);
    }
    for (turn, answer) in [(1, "first final answer"), (2, "second final answer")] {
        append_backlog_turn(&path, turn, answer, None);
        append_backlog_stop(&path, turn, None);
    }
    for _ in 0..3 {
        drain_backlog_actor().await;
    }
    assert_eq!(harness.port.posts(), ["blocked answer"]);
    harness.port.unreadable.store(false, Ordering::SeqCst);
    for _ in 0..5 {
        drain_backlog_actor().await;
    }

    let posts = harness.port.posts();
    assert_eq!(posts.len(), 6, "{posts:?}");
    let answers: Vec<_> = posts
        .iter()
        .filter(|post| !post.starts_with("-# "))
        .collect();
    assert_eq!(
        answers,
        [
            "blocked answer",
            "first final answer",
            "second final answer"
        ],
        "{posts:?}"
    );
    assert_posted_footer(&harness, "blocked:0#turn_end".into());
    assert_stale_backlog_ledger(&harness);
    assert!(!task.is_finished());
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn released_confirmation_excludes_ended_turn_progress_without_a_restart() {
    released_confirmation_case(8_801_107, false).await;
}

#[tokio::test(start_paused = true)]
async fn released_confirmation_includes_new_binding() {
    released_confirmation_case(8_801_108, true).await;
}

#[tokio::test(start_paused = true)]
async fn released_confirmation_excludes_progress_of_a_turn_whose_process_died() {
    use crate::services::tui_o::writer::test_support::Reply;
    use std::sync::atomic::Ordering;

    let channel = 8_801_109;
    let _live = live_config_guard();
    let (harness, path, source) = switched_over_on(channel, &[]);
    let _scene = stale_scene(channel, &harness);
    harness.gate.acquired();
    let target = BindingTarget::Source(source);
    let mut binding = bound(1, None, target, BindingCause::Startup, None);
    binding.channel_id = channel;
    binding.execution_nonce = "e".repeat(32);
    let bindings = Arc::new(FakeBindings::new());
    bindings.commit(binding.clone());
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings);
    drain_backlog_actor().await;

    harness.port.unreadable.store(true, Ordering::SeqCst);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    append(&path, &row("blocked", "blocked answer"));
    wait_posts(&harness, &task, 1).await;
    append_backlog_stop(&path, 0, None);
    append_backlog_turn(&path, 1, "answer before the process died", None);
    append_restart_end(&harness, &path, &binding, None);
    for _ in 0..8 {
        drain_backlog_actor().await;
    }

    let posts = harness.port.posts();
    assert_eq!(posts.len(), 3, "{posts:?}");
    assert_eq!(posts[0], "blocked answer");
    assert_eq!(posts[2], "answer before the process died", "{posts:?}");
    assert_posted_footer(&harness, "blocked:0#turn_end".into());
    assert!(!task.is_finished());
    halt(stop, task).await;
}

#[tokio::test(start_paused = true)]
async fn restart_posts_the_footer_of_every_turn_ended_while_down() {
    let channel = 8_801_110;
    let _live = live_config_guard();
    let (harness, path, bindings) = live_card_fixture(channel);
    let _scene = stale_scene(channel, &harness);
    let spawn = || spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    let (stop, task) = spawn();
    drain_backlog_actor().await;
    halt(stop, task).await;
    for (turn, answer) in [(1, "first final answer"), (2, "second final answer")] {
        append_backlog_turn(&path, turn, answer, None);
        append_backlog_stop(&path, turn, None);
    }
    for _ in 0..2 {
        let (stop, task) = spawn();
        drain_backlog_actor().await;
        let posts = harness.port.posts();
        assert_eq!(posts.len(), 4, "{posts:?}");
        assert_eq!(posts[0], "first final answer");
        assert!(posts[1].starts_with("-# ⏱️ 8초 ("), "{posts:?}");
        assert_eq!(posts[2], "second final answer");
        assert!(posts[3].starts_with("-# ⏱️ 8초 ("), "{posts:?}");
        assert_stale_backlog_ledger(&harness);
        halt(stop, task).await;
    }
}
