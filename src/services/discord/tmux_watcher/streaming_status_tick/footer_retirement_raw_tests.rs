use super::*;
use crate::services::discord::placeholder_live_events::footer_activity_tests::{
    START, six_tool_fixture,
};

const ANCHOR: &str = "⠋ 계속 처리 중";

#[test]
fn restarted_watcher_reuses_persisted_panel_without_post() {
    use crate::services::discord::inflight::{StatusPanelBindGuard, bind_status_panel};

    if !isolated("restarted_watcher_reuses_persisted_panel_without_post") {
        return;
    }
    let (_lock, guard) = isolate_root();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(5_191_063_270);
    let tmux = "agentdesk-5191-fixture-63270".to_string();
    let output_path = guard.root.path().join("fixture-63270.jsonl");
    std::fs::write(&output_path, b"").unwrap();
    let output_path = output_path.to_string_lossy().into_owned();
    assert!(reacquire_watcher_inflight_for_active_stream(
        &provider,
        channel,
        &tmux,
        &output_path,
        0,
        None,
        msg(PLACEHOLDER_MSG),
        None,
    ));
    assert_eq!(
        bind_status_panel(
            &provider,
            channel.get(),
            PANEL_MSG,
            &StatusPanelBindGuard {
                bump_status_panel_generation: true,
                ..Default::default()
            },
        )
        .bound_status_panel_generation(),
        Some(1)
    );
    let row = load_inflight_state(&provider, channel.get()).unwrap();
    let fx = Fixture {
        provider,
        channel,
        tmux,
        output_path,
        identity: InflightTurnIdentity::from_state(&row),
        nonce: row.turn_nonce.clone(),
    };

    capture_warns(async {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .unwrap()
            .ui
            .two_message_panel_enabled = true;
        let rec = recorder(fx.channel, true).await;
        // The watcher already has its answer anchor, but has yet to read the panel
        // handle and turn identity from disk.
        let mut locals = tick_locals(&fx, Some(row.current_msg_id));
        locals.restored = true;
        locals.pin = None;
        for _ in 0..2 {
            run_tick_with_tools(
                &mut locals,
                &rec,
                &shared,
                &fx,
                TRAILING_BODY,
                &WatcherToolState::new(),
            )
            .await;
        }

        assert_eq!(locals.panel_id, msg(PANEL_MSG));
        assert!(locals.external);
        assert_eq!(locals.pin.as_ref(), Some(&fx.identity));
        assert!(rec.seen("POST").is_empty());
        assert!(rec.seen("DELETE").is_empty());
        assert_eq!(
            rec.seen("PATCH"),
            [fx.uri(row.current_msg_id), fx.uri(PANEL_MSG)]
        );
        let persisted = load_inflight_state(&fx.provider, fx.channel.get()).unwrap();
        assert_eq!(persisted.status_message_id, row.status_message_id);
        assert_eq!(
            persisted.status_panel_generation,
            row.status_panel_generation
        );
    });
}

fn isolated(test: &str) -> bool {
    const CHILD: &str = "AGENTDESK_FOOTER_RETIRED_RAW_WATCHER_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let name = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(CHILD, "1")
        .env("AGENTDESK_SINGLE_MESSAGE_PANEL", "1")
        .env(
            crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
            "[]",
        )
        .output()
        .unwrap();
    assert!(output.status.success(), "raw watcher child: {output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
    false
}

fn assert_history_is_body_or_anchor(contents: &[String]) {
    assert!(
        !contents.is_empty(),
        "the actual REST seam must be exercised"
    );
    for content in contents {
        assert!(
            !content.contains("fixture"),
            "rich tool footer leaked: {content}"
        );
        assert!(
            !content.contains("진행 중 —"),
            "rich header leaked: {content}"
        );
        assert!(
            !content.contains("<t:"),
            "rich elapsed timestamp leaked: {content}"
        );
        assert_ne!(content.trim(), "…");
        assert_ne!(content.trim(), "...");
        if content.contains("계속 처리 중") {
            assert_eq!(
                content, ANCHOR,
                "only the minimal pre-answer anchor is allowed"
            );
        }
    }
}

#[test]
fn retired_watcher_rollover_raw_history_keeps_rich_budget_and_visible_progress() {
    if !isolated("retired_watcher_rollover_raw_history_keeps_rich_budget_and_visible_progress") {
        return;
    }
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 63_271, false, false);
    capture_warns(async {
        let shared = six_tool_fixture(crate::config::ToolActivityDisplay::Summary, fx.channel);
        let rec = recorder(fx.channel, true).await;
        let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
        let body = "x".repeat(3700);
        let budget = build_watcher_single_message_panel_status_block(
            &shared,
            fx.channel,
            &fx.provider,
            START,
            "⠋",
            None,
            None,
            &body,
            None,
        );
        assert!(
            budget.contains("마지막 도구"),
            "this must be a rich budget fixture"
        );
        assert!(budget.len() > ANCHOR.len());
        let mut expected = Vec::new();
        let mut sent = 0;
        {
            while let Some((plan, split)) = plan_watcher_streaming_rollover_with_session_banner(
                &shared,
                fx.channel,
                &fx.provider,
                fx.identity.user_msg_id,
                Some(&fx.identity.started_at),
                fx.identity.turn_start_offset,
                sent,
                &body[sent..],
                &budget,
            ) {
                expected.push(plan.frozen_chunk);
                sent += split;
            }
        }
        assert!(!expected.is_empty(), "fixture must traverse rollover POST");
        let spinner_plan = plan_watcher_streaming_rollover_with_session_banner(
            &shared,
            fx.channel,
            &fx.provider,
            fx.identity.user_msg_id,
            Some(&fx.identity.started_at),
            fx.identity.turn_start_offset,
            0,
            &body,
            ANCHOR,
        )
        .unwrap();
        assert_ne!(
            expected[0], spinner_plan.0.frozen_chunk,
            "spinner budget must be a detectable mutant"
        );
        assert_eq!(
            run_tick_with_tools(
                &mut locals,
                &rec,
                &shared,
                &fx,
                &body,
                &WatcherToolState::new()
            )
            .await,
            FALLTHROUGH,
        );
        let contents = rec.bodies.lock().unwrap().clone();
        assert_history_is_body_or_anchor(&contents);
        let mut expected_history = Vec::new();
        for frozen in &expected {
            expected_history.push(frozen.clone());
            expected_history.push(ANCHOR.to_string());
        }
        let tail = crate::services::discord::formatting::format_for_discord_with_status_panel(
            &body[sent..],
            &fx.provider,
        );
        expected_history.push(tail.clone());
        assert_eq!(
            contents, expected_history,
            "all raw POST/PATCH bodies must match"
        );
        assert_eq!(rec.seen("POST").len(), expected.len());
        assert_eq!(locals.sent, sent);
        assert_eq!(
            locals.edit, tail,
            "last-edit cache records the visible bytes"
        );
        assert_eq!(locals.frozen.len(), expected.len());
        assert_eq!(locals.frozen[0], serenity::MessageId::new(PLACEHOLDER_MSG));
        assert_eq!(locals.placeholder, msg(SERVER_MSG));
        let row = load_inflight_state(&fx.provider, fx.channel.get()).unwrap();
        assert_eq!(row.response_sent_offset, sent);
        assert_eq!(row.current_msg_id, SERVER_MSG);
        assert_eq!(row.full_response, body);
        use crate::services::discord::outbound::raw_output::tests as recording;
        let log = recording::journal().await;
        for (case, fail_post, marker, expect_wire) in [
            (63_280, false, "", true),
            (63_281, true, "", true),
            (
                63_282,
                false,
                "[SYSTEM NOTIFICATION - NOT USER INPUT] <output-file>/private/x</output-file>",
                true,
            ),
            (63_283, false, "[SYSTEM NOTIF", false),
        ] {
            let fx = seed_row(guard.root.path(), case, false, false);
            let mut row = load_inflight_state(&fx.provider, fx.channel.get()).unwrap();
            row.runtime_kind =
                Some(crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper);
            save_inflight_state(&row).unwrap();
            let shared = six_tool_fixture(crate::config::ToolActivityDisplay::Summary, fx.channel);
            let rec = recorder(fx.channel, true).await;
            rec.fail_next_post.store(fail_post, Ordering::Release);
            let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
            let body = format!("{}{}", "x".repeat(2100), marker);
            let lock = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(log.parent().unwrap().join("writer.lock"))
                .unwrap();
            lock.lock().unwrap();
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                run_tick_with_tools(
                    &mut locals,
                    &rec,
                    &shared,
                    &fx,
                    &body,
                    &WatcherToolState::new(),
                ),
            )
            .await;
            let completed_while_locked = result.is_ok();
            let wire = rec.total();
            drop(lock);
            assert!(
                completed_while_locked,
                "journal delayed watcher case {case}; wire={wire}"
            );
            assert_eq!(wire > 0, expect_wire, "case {case}");
            if fail_post {
                assert!(
                    rec.seen("PATCH").len() >= 2,
                    "freeze and failed-POST restoration must both reach HTTP"
                );
            }
            recording::flushed().await;
            let rows: Vec<serde_json::Value> = std::fs::read_to_string(&log)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|row| row["kind"] == "target" && row["channel"] == fx.channel.get())
                .collect();
            let body_requests = rec
                .bodies
                .lock()
                .unwrap()
                .iter()
                .filter(|body| body.as_str() != ANCHOR)
                .count();
            assert_eq!(
                rows.len(),
                body_requests * 2,
                "every body HTTP request, including restoration, is observed once: case {case}"
            );
            assert!(
                rows.iter()
                    .all(|row| row["census"]["binding_mode"] == "NON_TUI"
                        && row["census"]["output_class"] == "LegacyBody")
            );
            assert!(
                rows.iter()
                    .all(|row| !row["census"]["read_source"]["file"].is_null())
            );
            assert!(
                rows.iter()
                    .all(|row| row["census"]["source_incarnation"]["file"]
                        == row["census"]["read_source"]["file"]
                        && row["census"]["source_incarnation"]["generation"] == 1
                        && row["census"]["source_incarnation"]["reset_incarnation"] == 0)
            );
            assert!(rows.iter().all(|row| row["census"]["site"] == "W02"
                || (!marker.is_empty() && row["census"]["site"] == "W02b")));
            if !marker.is_empty() && expect_wire {
                assert!(rows.iter().any(|row| row["census"]["site"] == "W02b"));
                assert!(
                    rec.bodies
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|body| !body.contains("<output-file>"))
                );
            }
        }
    });
}

#[test]
fn retired_watcher_failed_tail_patch_keeps_the_visible_rollover_anchor_in_cache() {
    if !isolated("retired_watcher_failed_tail_patch_keeps_the_visible_rollover_anchor_in_cache") {
        return;
    }
    let (_lock, guard) = isolate_root();
    let fx = seed_row(guard.root.path(), 63_276, false, false);
    capture_warns(async {
        let shared = six_tool_fixture(crate::config::ToolActivityDisplay::Summary, fx.channel);
        let rec = recorder_with_failed_tail(fx.channel).await;
        let mut locals = tick_locals(&fx, Some(PLACEHOLDER_MSG));
        let body = "x".repeat(2100);
        let budget = build_watcher_single_message_panel_status_block(
            &shared,
            fx.channel,
            &fx.provider,
            START,
            "⠋",
            None,
            None,
            &body,
            None,
        );
        let (plan, split) = {
            plan_watcher_streaming_rollover_with_session_banner(
                &shared,
                fx.channel,
                &fx.provider,
                fx.identity.user_msg_id,
                Some(&fx.identity.started_at),
                fx.identity.turn_start_offset,
                0,
                &body,
                &budget,
            )
            .unwrap()
        };
        assert!(
            body.len() - split < split,
            "fixture must have only one rollover"
        );
        run_tick_with_tools(
            &mut locals,
            &rec,
            &shared,
            &fx,
            &body,
            &WatcherToolState::new(),
        )
        .await;
        let contents = rec.bodies.lock().unwrap().clone();
        assert_history_is_body_or_anchor(&contents);
        assert_eq!(
            contents,
            vec![
                plan.frozen_chunk,
                ANCHOR.to_string(),
                body[split..].to_string()
            ]
        );
        assert_eq!(
            locals.edit, ANCHOR,
            "failed PATCH must not cache a rich budget that was never posted"
        );
        assert_eq!(
            locals.sent, split,
            "only the successfully frozen raw prefix advances"
        );
        assert_eq!(locals.placeholder, msg(SERVER_MSG));
        assert_eq!(
            rec.visible
                .lock()
                .unwrap()
                .get(&SERVER_MSG)
                .map(String::as_str),
            Some(ANCHOR)
        );
        let row = load_inflight_state(&fx.provider, fx.channel.get()).unwrap();
        assert_eq!(row.response_sent_offset, split);
        assert_eq!(row.current_msg_id, SERVER_MSG);
    });
}

async fn recorder_with_failed_tail(channel: ChannelId) -> Recorder {
    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use axum::{Json, Router, routing::any};
    let calls = Arc::new(Mutex::new(Vec::new()));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let visible = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
    let (captured_calls, captured_bodies, captured_visible) =
        (calls.clone(), bodies.clone(), visible.clone());
    let patches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = Router::new().fallback(any(move |method: Method, uri: Uri, body: Bytes| {
        let (calls, bodies, visible, patches) = (
            captured_calls.clone(),
            captured_bodies.clone(),
            captured_visible.clone(),
            patches.clone(),
        );
        async move {
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let content = payload["content"].as_str().unwrap_or_default().to_string();
            calls
                .lock()
                .unwrap()
                .push((method.to_string(), uri.to_string()));
            bodies.lock().unwrap().push(content.clone());
            if method == Method::PATCH && patches.fetch_add(1, Ordering::AcqRel) == 1 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "code": 50035, "message": "fixture rejects only the tail PATCH"
                    })),
                )
                    .into_response();
            }
            let id = if method == Method::PATCH {
                uri.path()
                    .rsplit('/')
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap()
            } else {
                SERVER_MSG
            };
            visible.lock().unwrap().insert(id, content.clone());
            Json(serde_json::json!({
                "id": id.to_string(), "channel_id": channel.get().to_string(), "content": content,
                "author": {"id":"1","username":"t","discriminator":"0001","avatar":null},
                "timestamp":"2026-10-19T00:00:00+00:00", "edited_timestamp":null,
                "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                "attachments":[], "embeds":[], "pinned":false, "type":0
            }))
            .into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Recorder {
        fail_next_post: Arc::new(AtomicBool::new(false)),
        calls,
        bodies,
        visible,
        http,
        server: server.abort_handle(),
        terminal_gate: Arc::new(tokio::sync::Notify::new()),
        check: Arc::new(std::sync::OnceLock::new()),
    }
}

async fn run_tick_with_tools(
    locals: &mut TickLocals,
    rec: &Recorder,
    shared: &Arc<SharedData>,
    fx: &Fixture,
    body: &str,
    tools: &WatcherToolState,
) -> StreamingStatusTickOutcome {
    locals.last = tokio::time::Instant::now()
        - crate::services::discord::status_update_interval()
        - Duration::from_millis(1);
    let delivered_flag = Arc::new(AtomicBool::new(false));
    let full = body.to_string();
    let ctx = StreamingStatusTickContext {
        turn_identity: None,
        turn_nonce: None,
        http: &rec.http,
        shared,
        channel_id: fx.channel,
        watcher_provider: &fx.provider,
        tmux_session_name: &fx.tmux,
        output_path: &fx.output_path,
        source_authority: WatcherSourceAuthority {
            source_file: crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(
                &std::fs::File::open(&fx.output_path).unwrap(),
            ),
            generation_mtime_ns: 1,
            reset_incarnation: 0,
            source_stamp: None,
            claude_read: None,
        },
        turn_delivered: &delivered_flag,
        host: &HostSnapshot::new(WatchHost::Legacy),
    };
    let turn = StreamingStatusTickTurn {
        data_start_offset: 0,
        current_offset: full.len() as u64,
        full_response: &full,
        tool_state: tools,
        task_notification_kind: None,
        status_panel_started_at: START,
        single_message_panel_footer_mode: false,
        restored_injected_prompt_message_id: None,
    };
    let mut render = StreamingRenderState {
        last_status_update: &mut locals.last,
        spin_idx: &mut locals.spin,
        placeholder_msg_id: &mut locals.placeholder,
        placeholder_from_restored_inflight: &mut locals.restored,
        last_edit_text: &mut locals.edit,
        response_sent_offset: &mut locals.sent,
        watcher_streaming_rollover_frozen_msg_ids: &mut locals.frozen,
    };
    let mut panel = StatusPanelState {
        status_panel_msg_id: &mut locals.panel_id,
        last_status_panel_text: &mut locals.panel_text,
    };
    let mut suppress = StreamingSuppressState {
        suppress_tui_body: &mut false,
        turn_is_external_input_for_session: &mut locals.external,
        turn_identity_for_panel: &mut locals.pin,
        streaming_suppressed_by_recent_stop: &mut locals.recent_stop,
        streaming_suppressed_by_missing_inflight: &mut locals.missing,
        active_stream_inflight_reacquire_logged: &mut locals.reacquire,
    };
    update_streaming_status_tick(&ctx, turn, &mut render, &mut panel, &mut suppress).await
}

mod native_collector_mailbox {

    /// The inflight-gate debug event below the mailbox gate witnesses that a call
    /// got past it: idle mailboxes must reach it, busy/unreachable ones must not.
    #[test]
    fn watcher_direct_idle_commit_passes_mailbox_gate_only_when_idle() {
        use crate::services::provider::CancelToken;
        use poise::serenity_prelude::{MessageId, UserId};
        use tracing_subscriber::layer::SubscriberExt;
        struct Liveness(std::sync::Arc<std::sync::Mutex<usize>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Liveness {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if event
                    .metadata()
                    .target()
                    .ends_with("tmux_watcher::liveness")
                {
                    *self.0.lock().unwrap() += 1;
                }
            }
        }

        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let tmp = tempfile::tempdir().expect("tempdir");
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            tmp.path(),
        );
        let provider = crate::services::provider::ProviderKind::Claude;
        let (idle, busy, dead) = (
            poise::serenity_prelude::ChannelId::new(6_046_101),
            poise::serenity_prelude::ChannelId::new(6_046_102),
            poise::serenity_prelude::ChannelId::new(6_046_103),
        );
        for channel in [idle, busy, dead] {
            let state = crate::services::discord::inflight::InflightTurnState::new(
                provider.clone(),
                channel.get(),
                Some("adk-cc".to_string()),
                7,
                1001,
                1002,
                "prompt".to_string(),
                None,
                Some("s".to_string()),
                None,
                None,
                0,
            );
            crate::services::discord::inflight::save_inflight_state(&state).expect("save inflight");
        }

        let events = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let subscriber =
            tracing_subscriber::registry().with(Liveness(std::sync::Arc::clone(&events)));
        crate::logging::test_capture::pin_callsite_interest();
        let _guard = tracing::subscriber::set_default(subscriber);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("current-thread runtime");
        runtime.block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            assert!(
                shared
                    .mailbox(busy)
                    .try_start_turn(
                        std::sync::Arc::new(CancelToken::new()),
                        UserId::new(7),
                        MessageId::new(77)
                    )
                    .await
            );
            shared.mailboxes.insert_unreachable_for_test(dead);
            let commit = |channel| {
                crate::services::discord::tmux::tmux_watcher::liveness::commit_watcher_direct_terminal_session_idle(
                    &shared, &provider, channel, "s", None, 0, 0,
                )
            };

            assert!(!commit(idle).await);
            assert_eq!(
                *events.lock().unwrap(),
                1,
                "idle must reach the inflight gate"
            );
            assert!(!commit(busy).await);
            assert!(!commit(dead).await);
            assert_eq!(
                *events.lock().unwrap(),
                1,
                "busy/unreachable must stop at the mailbox gate"
            );
        });
    }
}
