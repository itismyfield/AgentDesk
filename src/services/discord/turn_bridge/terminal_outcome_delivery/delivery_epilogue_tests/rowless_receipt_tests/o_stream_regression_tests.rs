use crate::services::session_host;
use crate::services::agent_protocol::{RuntimeHandoffKind, StreamMessage};
use crate::services::discord::inflight::{self, InflightTurnState};
use crate::services::discord::turn_context::BridgeCompletionSignal;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_test_support::{
    DRIVER_BODY, DRIVER_CHANNEL_ID, DRIVER_CURRENT_MSG_ID, DRIVER_TMUX_SESSION, DRIVER_USER_MSG_ID,
    ReplaceBehaviour, TerminalDeliveryDriver,
};
use crate::services::discord::turn_context::TurnBridgeContext;
use crate::services::discord::turn_bridge::{STREAM_TEST_EVENTS,spawn_turn_bridge};
use crate::services::discord::{health, mailbox_snapshot, mailbox_try_start_turn};
use crate::services::memory::TokenUsage;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_o::{
    cutover::test_override,
    writer::progress::{ChannelProgress, Publisher},
};
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

const CHILD: &str = "ADK_7453_CHILD";

fn isolated(name: &str, owned: bool) -> bool {
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let channels = if owned {
        vec![(
            DRIVER_CHANNEL_ID,
            if name.contains("unclear") {
                RuntimeHandoffKind::ClaudeTui
            } else {
                RuntimeHandoffKind::CodexTui
            },
        )]
    } else {
        vec![]
    };
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
        .env(CHILD, name)
        .env(
            test_override::CHANNELS_ENV,
            serde_json::to_string(&channels).unwrap(),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed; 0 ignored;"));
    false
}

fn assistant(text: &str, id: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type":"response_item", "payload":{"type":"message","id":id,"role":"assistant","content":[{"type":"output_text","text":text}]}})
    )
}

fn producer(path: &std::path::Path) -> Vec<StreamMessage> {
    let (tx, rx) = std::sync::mpsc::channel();
    crate::services::codex_tui::rollout_tail::tail_rollout_file_from_offset(
        path,
        0,
        None,
        tx,
        None,
        || false,
    )
    .unwrap();
    rx.into_iter().collect()
}

async fn wait_saved(body: &str, sent: usize) -> InflightTurnState {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(row) =
                inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
            {
                assert!(
                    row.response_sent_offset <= row.full_response.len(),
                    "invalid pair: {}/{}",
                    row.full_response.len(),
                    row.response_sent_offset
                );
                if row.full_response == body && row.response_sent_offset == sent {
                    break row;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("stream progress saved before the next frame")
}

fn context(driver: &TerminalDeliveryDriver) -> TurnBridgeContext {
    TurnBridgeContext {
        provider: ProviderKind::Codex,
        gateway: driver.gateway.clone(),
        channel_id: ChannelId::new(DRIVER_CHANNEL_ID),
        user_msg_id: Some(MessageId::new(DRIVER_USER_MSG_ID)),
        user_text_owned: "driver prompt".into(),
        request_owner_name: String::new(),
        role_binding: None,
        adk_session_key: None,
        adk_session_name: None,
        adk_session_info: None,
        adk_cwd: None,
        dispatch_id: None,
        dispatch_kind: None,
        memory_recall_usage: TokenUsage::default(),
        context_window_tokens: 0,
        context_compact_percent: 0,
        current_msg_id: Some(MessageId::new(DRIVER_CURRENT_MSG_ID)),
        response_sent_offset: 0,
        full_response: String::new(),
        tmux_last_offset: None,
        new_session_id: None,
        defer_watcher_resume: false,
        reuse_status_panel_message: false,
        completion_tx: None,
        is_external_input_tui_direct: false,
        inflight_state: driver.inflight.clone(),
    }
}

async fn watchdog(driver: &TerminalDeliveryDriver, open: bool) {
    let channel = ChannelId::new(DRIVER_CHANNEL_ID);
    let mailbox = driver.shared.mailbox_peek(channel).unwrap();
    if open {
        mailbox
            .age_active_turn_for_test(Duration::from_secs(1800))
            .await;
    }
    let output = driver._temp.path().join("driver.jsonl");
    filetime::set_file_mtime(
        output,
        filetime::FileTime::from_unix_time(chrono::Utc::now().timestamp() - 1800, 0),
    )
    .unwrap();
    if let Some(watcher) = driver.shared.tmux_watchers.get(&channel) {
        watcher.last_heartbeat_ts_ms.store(0, Ordering::Relaxed);
    }
    let publisher = Publisher::new(channel.get());
    publisher.publish(ChannelProgress {
        debt: 0,
        unsealed: false,
        serial: 96,
        ..ChannelProgress::default()
    });
    health::o_witness_backdate_for_tests(channel.get(), 96, 400);
    let mut registry = health::HealthRegistry::new();
    registry.age_for_tests(3600);
    registry
        .register("codex".into(), driver.shared.clone())
        .await;
    let snapshot = registry
        .snapshot_watcher_state_for_provider(&ProviderKind::Codex, channel.get())
        .await;
    assert_eq!(
        health::run_stall_watchdog_pass(&registry, &ProviderKind::Codex).await,
        0
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM message_outbox WHERE source = 'stall_watchdog'")
            .fetch_one(driver.shared.pg_pool.as_ref().expect("PG is required"))
            .await
            .unwrap();
    eprintln!(
        "watchdog open={open} verdict={:?} alive={:?} outbox={count}",
        snapshot.as_ref().map(|s| s.transcript_binding_stall),
        snapshot.as_ref().and_then(|s| s.tmux_session_alive)
    );
    assert_eq!(count, i64::from(open));
    let snapshot = snapshot.expect("registered watcher snapshot");
    assert!(
        driver
            .shared
            .tmux_watchers
            .channel_binding(&channel)
            .is_some()
    );
    assert_eq!(
        snapshot.transcript_binding_stall == "o_drained_turn_open",
        open,
        "{}",
        snapshot.transcript_binding_stall
    );
}

async fn live_case(mut body: String, tool: bool, control: &str) {
    let mut driver =
        TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 0);
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_i7453_live",
        "O stream finalization regression",
    )
    .await
    .expect("PG required, never skip");
    let pool = db.connect_and_migrate().await;
    Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(pool);
    let _rest = crate::services::discord::shared_state::test_rest::recording_mock(
        4_600_000,
        DRIVER_CHANNEL_ID,
    )
    .await;
    let fake =
        crate::services::provider_teardown::test_support::FakeTmux::install(DRIVER_TMUX_SESSION);
    fake.enable_fixture_launch();
    inflight::clear_inflight_state(&ProviderKind::Claude, DRIVER_CHANNEL_ID);
    driver.inflight.provider = "codex".into();
    driver.inflight.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    driver.inflight.turn_start_offset = Some(0);
    driver.inflight.started_at = (chrono::Local::now() - chrono::Duration::minutes(30))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let path = driver._temp.path().join("driver.jsonl");
    let raw = format!(
        "{}{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n",
        if control == "partial5311" {
            format!(
                "{}{}",
                assistant(&body, "message-7453"),
                assistant(&"tail".repeat(1000), "tail-7453")
            )
        } else if control == "nonprefix" {
            format!(
                "{}{}",
                assistant(&body, "message-7453"),
                assistant("replacement 답", "final-7453")
            )
        } else {
            assistant(&body, "message-7453")
        }
    );
    let raw = format!(
        "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"native-7453\"}}}}\n{raw}"
    );
    std::fs::write(&path, &raw).unwrap();
    driver.inflight.output_path = Some(path.display().to_string());
    driver.inflight.last_offset = raw.len() as u64;
    if control == "unclear" {
        driver.inflight.full_response = body[..6].to_string();
        driver.inflight.response_sent_offset = 6;
    }
    inflight::save_inflight_state(&driver.inflight).unwrap();
    std::fs::write(
        session_host::session_temp_path(DRIVER_TMUX_SESSION, "generation"),
        "g",
    )
    .unwrap();
    tui_prompt_dedupe::register_tmux_runtime_binding(
        DRIVER_TMUX_SESSION,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: raw.len() as u64,
            relay_last_offset: None,
        },
    );
    let (posted, ledger) =
        crate::services::tui_o::writer::test_support::post_codex_records_for_test(
            DRIVER_CHANNEL_ID,
            &raw,
        )
        .await;
    assert!(!posted.is_empty());
    assert!(ledger.contains("posted"));
    assert!(ledger.contains("#turn_end"));
    let footers: Vec<_> = posted
        .iter()
        .filter(|text| text.starts_with("-# "))
        .collect();
    assert_eq!(footers.len(), 1, "the real O writer posts one footer");
    let footer = footers[0];
    if control == "nonprefix" {
        assert!(posted.iter().any(|text| text.contains("replacement 답")));
    }
    assert!(
        posted
            .join("\n")
            .contains(&body.trim()[..body.trim().len().min(100)])
    );
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(
        driver.inflight.turn_nonce.clone(),
    ));
    assert!(
        mailbox_try_start_turn(
            &driver.shared,
            ChannelId::new(DRIVER_CHANNEL_ID),
            actor.clone(),
            UserId::new(1),
            MessageId::new(DRIVER_USER_MSG_ID)
        )
        .await
    );
    crate::services::discord::increment_global_active(
        &driver.shared,
        "stream regression admission",
    );
    driver
        .shared
        .mailbox_peek(ChannelId::new(DRIVER_CHANNEL_ID))
        .unwrap()
        .age_active_turn_for_test(Duration::from_secs(1800))
        .await;
    STREAM_TEST_EVENTS
        .lock()
        .unwrap()
        .retain(|(ch, _)| *ch != DRIVER_CHANNEL_ID);
    if control == "watchdog" {
        watchdog(&driver, true).await;
        return;
    }
    let mut bridge = context(&driver);
    if control == "unclear" {
        bridge.full_response = driver.inflight.full_response.clone();
        bridge.response_sent_offset = 6;
    }
    let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
    bridge.completion_tx = Some(completed_tx);
    let (tx, rx) = std::sync::mpsc::channel();
    let frames = producer(&path);
    assert!(
        frames
            .iter()
            .any(|m| matches!(m, StreamMessage::Done { .. }))
    );
    for message in frames
        .iter()
        .filter(|m| matches!(m, StreamMessage::Text { .. }))
        .take(if control == "empty_stream" {
            0
        } else if control == "nonprefix" || control == "partial5311" {
            1
        } else {
            usize::MAX
        })
    {
        if let StreamMessage::Text { content } = message {
            tx.send(StreamMessage::Text {
                content: if control == "unclear" {
                    content[6..].to_string()
                } else {
                    content.clone()
                },
            })
            .unwrap();
        }
    }
    spawn_turn_bridge(driver.shared.clone(), actor.clone(), rx, bridge);
    let mut saved = wait_saved(
        if control == "empty_stream" { "" } else { &body },
        if control == "empty_stream" {
            0
        } else if control == "unclear" {
            6
        } else {
            body.len()
        },
    )
    .await;
    if control == "partial5311" {
        assert_eq!(saved.response_sent_offset, 5311);
        for message in frames
            .iter()
            .filter(|m| matches!(m, StreamMessage::Text { .. }))
            .skip(1)
        {
            if let StreamMessage::Text { content } = message {
                tx.send(StreamMessage::Text {
                    content: content.clone(),
                })
                .unwrap();
            }
        }
        body = frames
            .iter()
            .find_map(|m| {
                if let StreamMessage::Done { result, .. } = m {
                    Some(result.clone())
                } else {
                    None
                }
            })
            .unwrap();
    }
    if control == "foreign" {
        saved.turn_nonce = Some("another-owner".into());
        saved.user_msg_id += 1;
        inflight::save_inflight_state(&saved).unwrap();
    }
    if tool {
        tx.send(StreamMessage::ToolUse {
            name: "exec_command".into(),
            input: r#"{"cmd":"true"}"#.into(),
            tool_use_id: Some("call-7453".into()),
        })
        .unwrap();
        let tool_body = if body.ends_with("\n\n") {
            body.clone()
        } else {
            format!("{body}\n\n")
        };
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let row = wait_saved(&tool_body, tool_body.len()).await;
                if row.any_tool_used {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("ToolUse saved before Done");
        tx.send(StreamMessage::ToolResult {
            content: "ok".into(),
            is_error: false,
            tool_use_id: Some("call-7453".into()),
        })
        .unwrap();
    }
    if control == "cancel" {
        actor.cancelled.store(true, Ordering::Relaxed);
    }
    for message in frames {
        if let StreamMessage::Done { result, session_id } = message {
            let message =
                if control == "native" || control == "nonprefix" || control == "empty_stream" {
                    use std::os::unix::fs::MetadataExt;
                    let metadata = std::fs::metadata(&path).unwrap();
                    StreamMessage::CodexTuiTerminalDone {
                    result: if control == "nonprefix" {
                        "replacement 답".into()
                    } else {
                        result
                    },
                    session_id,
                    rollout_path: path.display().to_string(),
                    tmux_session_name: DRIVER_TMUX_SESSION.into(),
                    turn_nonce: actor.turn_nonce().unwrap().into(),
                    source_start: 0,
                    complete_record_end: metadata.len(),
                    captured_source: Some(
                        crate::services::agent_protocol::CapturedTuiTerminalSource {
                            generation_mtime_ns:
                                crate::services::discord::turn_stop::tmux_generation_file_mtime_ns(
                                    DRIVER_TMUX_SESSION,
                                ),
                            source_file_dev: metadata.dev(),
                            source_file_ino: metadata.ino(),
                            actor: Arc::downgrade(&actor),
                        },
                    ),
                    kind: crate::services::agent_protocol::NativeTerminalKind::Completed,
                    error: None,
                }
                } else {
                    StreamMessage::Done { result, session_id }
                };
            tx.send(message).unwrap();
        }
    }
    drop(tx);
    let signal = tokio::time::timeout(Duration::from_secs(12), completed_rx)
        .await
        .expect("bridge completion")
        .expect("signal");
    assert!(
        driver
            .published_bodies
            .lock()
            .unwrap()
            .iter()
            .all(|text| !text.contains(footer)),
        "bridge duplicated O's footer"
    );
    let events = STREAM_TEST_EVENTS
        .lock()
        .unwrap()
        .iter()
        .filter(|(ch, _)| *ch == DRIVER_CHANNEL_ID)
        .map(|(_, event)| event.clone())
        .collect::<Vec<_>>();
    if control == "foreign" {
        assert_ne!(signal, BridgeCompletionSignal::Finalized);
        assert_eq!(events.iter().filter(|e| *e == "finalize").count(), 0);
        assert_eq!(
            inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
                .unwrap()
                .turn_nonce,
            Some("another-owner".into())
        );
        return;
    }
    if control == "cancel" {
        assert_eq!(signal, BridgeCompletionSignal::Unresolved);
        assert_eq!(events.iter().filter(|e| *e == "finalize").count(), 1);
        assert!(events.contains(&"cancel-finalize".to_string()));
        assert!(
            inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID).is_none(),
            "cancel leaves a row"
        );
        assert!(
            mailbox_snapshot(&driver.shared, ChannelId::new(DRIVER_CHANNEL_ID))
                .await
                .cancel_token
                .is_none(),
            "cancel leaves an active mailbox"
        );
        assert!(
            driver
                .published_bodies
                .lock()
                .unwrap()
                .iter()
                .all(|text| !text.contains(body.trim()))
        );
        watchdog(&driver, false).await;
        return;
    }
    if control == "native" || control == "nonprefix" || control == "empty_stream" {
        assert!(
            events.contains(&"admission-peek=Ok(true)".to_string()),
            "{events:?}"
        );
    }
    if control == "unclear" {
        assert_ne!(signal, BridgeCompletionSignal::Finalized);
        assert_eq!(events.iter().filter(|e| *e == "finalize").count(), 1);
        assert_eq!(events.iter().filter(|e| *e == "replay").count(), 0);
        let retained =
            inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID).unwrap();
        assert_eq!(retained.response_sent_offset, 6);
        assert!(!retained.terminal_delivery_committed);
        assert!(
            driver
                .published_bodies
                .lock()
                .unwrap()
                .iter()
                .all(|b| !b.contains("long answer"))
        );
        return;
    }
    let expected_body = if tool && !body.ends_with("\n\n") {
        format!("{body}\n\n")
    } else {
        body.clone()
    };
    assert!(
        events.contains(&format!(
            "done-body={expected_body:?}/{}",
            if control == "empty_stream" {
                0
            } else if control == "partial5311" {
                5311
            } else {
                expected_body.len()
            }
        )),
        "Done changed the stream representation: {events:?}"
    );
    if control == "native" || control == "nonprefix" || control == "empty_stream" {
        assert!(
            events.contains(&format!(
                "admission-body={:?}/{}",
                if control == "empty_stream" {
                    ""
                } else {
                    &expected_body
                },
                if control == "empty_stream" {
                    0
                } else {
                    expected_body.len()
                }
            )),
            "admission changed the stream representation: {events:?}"
        );
    }
    assert_eq!(signal, BridgeCompletionSignal::Finalized, "{events:?}");
    assert_eq!(events.iter().filter(|e| *e == "finalize").count(), 1);
    assert_eq!(
        events.iter().any(|e| e == "cancel-finalize"),
        control == "cancel"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "replay").count(),
        0,
        "O replay requests"
    );
    assert!(inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID).is_none());
    assert!(
        mailbox_snapshot(&driver.shared, ChannelId::new(DRIVER_CHANNEL_ID))
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        !driver
            .published_bodies
            .lock()
            .unwrap()
            .iter()
            .any(|text| text.contains(body.trim())),
        "bridge reposted O's body"
    );
    if control == "nonprefix" {
        assert!(
            driver
                .published_bodies
                .lock()
                .unwrap()
                .iter()
                .all(|text| !text.contains("replacement 답"))
        );
    }
    assert_eq!(
        driver.shared.restart.global_active.load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        driver
            .shared
            .restart
            .finalizing_turns
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        driver
            .shared
            .restart
            .global_finalizing
            .load(Ordering::Relaxed),
        0
    );
    watchdog(&driver, false).await;
}

#[tokio::test]
async fn i7453_o_long_done_finishes_once_without_replay_pg() {
    let name = concat!(
        module_path!(),
        "::i7453_o_long_done_finishes_once_without_replay_pg"
    );
    if isolated(name, true) {
        live_case("long answer ".repeat(900), false, "normal").await;
    }
}

#[tokio::test]
async fn i7453_foreign_owner_stops_before_finalize_pg() {
    let name = concat!(
        module_path!(),
        "::i7453_foreign_owner_stops_before_finalize_pg"
    );
    if isolated(name, true) {
        live_case("answer".into(), false, "foreign").await;
    }
}

#[tokio::test]
async fn i7453_o_done_after_saved_frontier_5311_pg() {
    let name = concat!(
        module_path!(),
        "::i7453_o_done_after_saved_frontier_5311_pg"
    );
    if isolated(name, true) {
        live_case("a".repeat(5311), false, "partial5311").await;
    }
}

async fn enqueue_waiting_input(driver: &TerminalDeliveryDriver, provider: &ProviderKind) {
    let queued = crate::services::turn_orchestrator::Intervention {
        author_id: UserId::new(3),
        author_is_bot: false,
        message_id: MessageId::new(DRIVER_USER_MSG_ID + 70),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(DRIVER_USER_MSG_ID + 70)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "queued behind the unowned answer".into(),
        mode: crate::services::turn_orchestrator::InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    };
    let enqueued = crate::services::discord::mailbox_enqueue_intervention(
        &driver.shared,
        provider,
        ChannelId::new(DRIVER_CHANNEL_ID),
        queued,
    )
    .await;
    assert!(enqueued.enqueued && enqueued.persistence_error.is_none());
}

/// A TUI-direct answer without an O writer retains its body and queued input for recovery.
async fn unowned_long_synthetic_case() {
    use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
    use crate::services::tui_o::cutover::intake_route::{IntakeRoute, route};

    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "writer", "name": "Writer", "channels": {
            "codex": {"id": DRIVER_CHANNEL_ID.to_string(), "runtime": "tui"}
        }}],
        "tui_o": {"writer": {"channels": [DRIVER_CHANNEL_ID], "late_adopt": true}}
    }))
    .unwrap();
    let boot = BootChannels::validate(&config)
        .unwrap()
        .seeded_for_test(&config, |_, _| {
            Ok([(DRIVER_CHANNEL_ID, Adoption::Pending)].into())
        })
        .unwrap();
    assert_eq!(
        boot.candidate(DRIVER_CHANNEL_ID).unwrap().peek(),
        Adoption::Deferred
    );
    let _boot = test_override::force_boot(boot);
    assert_eq!(route("codex", DRIVER_CHANNEL_ID), IntakeRoute::Unselected);

    let mut driver =
        TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 0);
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
        "agentdesk_i7651_unowned_synth",
        "unowned long synthetic actor",
    )
    .await
    .expect("PG required, never skip");
    Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(db.connect_and_migrate().await);
    let _rest = crate::services::discord::shared_state::test_rest::recording_mock(
        4_600_000,
        DRIVER_CHANNEL_ID,
    )
    .await;
    let fake =
        crate::services::provider_teardown::test_support::FakeTmux::install(DRIVER_TMUX_SESSION);
    fake.enable_fixture_launch();
    *driver.queued_dispatches.lock().unwrap() = Some(0);
    let channel = ChannelId::new(DRIVER_CHANNEL_ID);
    let synthetic =
        crate::services::discord::tui_direct_pending_start::TUI_DIRECT_SYNTHETIC_OWNER_USER_ID;
    inflight::clear_inflight_state(&ProviderKind::Claude, DRIVER_CHANNEL_ID);
    let body = "long answer ".repeat(900);
    let path = driver._temp.path().join("driver.jsonl");
    let raw = format!(
        "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"native-7651\"}}}}\n{}{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n",
        assistant(&body, "message-7651")
    );
    std::fs::write(&path, &raw).unwrap();
    driver.inflight.provider = "codex".into();
    driver.inflight.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
    driver.inflight.turn_start_offset = Some(0);
    driver.inflight.output_path = Some(path.display().to_string());
    driver.inflight.last_offset = raw.len() as u64;
    driver.inflight.turn_source = inflight::TurnSource::ExternalInput;
    driver.inflight.external_turn_id = Some("external-7651".into());
    driver.inflight.injected_prompt_message_id = Some(DRIVER_USER_MSG_ID);
    driver.inflight.request_owner_user_id = synthetic;
    inflight::save_inflight_state(&driver.inflight).unwrap();
    let actor = Arc::new(CancelToken::from_persisted_turn_nonce(
        driver.inflight.turn_nonce.clone(),
    ));
    assert!(
        mailbox_try_start_turn(
            &driver.shared,
            channel,
            actor.clone(),
            UserId::new(synthetic),
            MessageId::new(DRIVER_USER_MSG_ID)
        )
        .await
    );
    crate::services::discord::increment_global_active(&driver.shared, "unowned long synthetic");
    enqueue_waiting_input(&driver, &ProviderKind::Claude).await;
    let mut bridge = context(&driver);
    bridge.is_external_input_tui_direct = true;
    let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
    bridge.completion_tx = Some(completed_tx);
    let (tx, rx) = std::sync::mpsc::channel();
    for message in producer(&path) {
        tx.send(message).unwrap();
    }
    spawn_turn_bridge(driver.shared.clone(), actor.clone(), rx, bridge);
    // The TUI-direct forwarder keeps its sender while it drains frames after Done.
    let signal = tokio::time::timeout(Duration::from_secs(12), completed_rx)
        .await
        .expect("bridge completion")
        .expect("signal");
    drop(tx);
    let events: Vec<_> = STREAM_TEST_EVENTS
        .lock()
        .unwrap()
        .iter()
        .filter(|(ch, _)| *ch == DRIVER_CHANNEL_ID)
        .map(|(_, event)| event.clone())
        .filter(|event| !event.starts_with("done-body="))
        .collect();
    // Legacy POST 0 and no fake receipt or offset advance.
    assert!(
        !driver
            .published_bodies
            .lock()
            .unwrap()
            .iter()
            .any(|text| text.contains("long answer")),
        "unowned long body reached the legacy bridge post"
    );
    assert_eq!(driver.shared.committed_relay_offset(channel), 0);
    assert_eq!(signal, BridgeCompletionSignal::Unresolved, "{events:?}");
    let retained = inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
        .expect("the unowned answer must remain recoverable");
    assert_eq!(retained.full_response.trim(), body.trim());
    assert!(!retained.terminal_delivery_committed);
    assert_eq!(*driver.queued_dispatches.lock().unwrap(), Some(0));
    let mailbox = mailbox_snapshot(&driver.shared, channel).await;
    assert_eq!(mailbox.intervention_queue.len(), 1);
}

#[tokio::test]
async fn i7651_tui_direct_unowned_long_preserves_answer_and_queue_pg() {
    let name = concat!(
        module_path!(),
        "::i7651_tui_direct_unowned_long_preserves_answer_and_queue_pg"
    );
    if isolated(name, false) {
        unowned_long_synthetic_case().await;
    }
}

async fn live_pinned_unowned_case() {
    use crate::services::discord::outbound::delivery_record as dr;
    use crate::services::discord::turn_bridge::terminal_outcome_delivery::rowless_receipt_test_support::{
        receipt_parts, run, run_postlude,
    };
    let channel = ChannelId::new(DRIVER_CHANNEL_ID);
    for body in [DRIVER_BODY.to_string(), "long answer ".repeat(700)] {
        let mut driver =
            TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 1)
                .with_body(body.clone());
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_i7651_live_pinned",
            "live pinned unowned answer",
        )
        .await
        .expect("PG required, never skip");
        Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(db.connect_and_migrate().await);
        *driver.queued_dispatches.lock().unwrap() = Some(0);
        let (ctx, mut state, source) = receipt_parts(&driver, ProviderKind::Codex);
        let rollout = std::fs::metadata(state.inflight_state.output_path.as_deref().unwrap());
        let pinned = crate::services::tui_o::shadow::capture::file_identity(&rollout.unwrap());
        state.inflight_state.tui_terminal_source_file_identity = Some(pinned);
        state.inflight_state.full_response = body.clone();
        inflight::save_inflight_state(&state.inflight_state).unwrap();
        enqueue_waiting_input(&driver, &ProviderKind::Codex).await;
        let output = run(ctx, state).await;
        assert!(!output.terminal_delivery_committed);
        run_postlude(&driver, output, false, false).await;
        assert_eq!(driver.completed_publications(), 0, "bridge body POST/PATCH");
        assert!(
            driver.observations().is_empty(),
            "{:?}",
            driver.observations()
        );
        let retained = inflight::load_inflight_state(&ProviderKind::Codex, DRIVER_CHANNEL_ID)
            .expect("the unowned answer must remain recoverable");
        assert_eq!(retained.full_response, body);
        assert!(!retained.terminal_delivery_committed);
        assert_eq!(retained.response_sent_offset, 0);
        assert!(!dr::confirmed_delivery_receipt_exists(
            &ProviderKind::Codex,
            channel,
            DRIVER_CURRENT_MSG_ID,
            &source,
        ));
        assert_eq!(*driver.queued_dispatches.lock().unwrap(), Some(0));
        let mailbox = mailbox_snapshot(&driver.shared, channel).await;
        assert_eq!(mailbox.intervention_queue.len(), 1);
    }
}

#[tokio::test]
async fn i7651_live_pinned_terminal_keeps_unowned_answer_pg() {
    let name = concat!(
        module_path!(),
        "::i7651_live_pinned_terminal_keeps_unowned_answer_pg"
    );
    if isolated(name, false) {
        live_pinned_unowned_case().await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn terminal_error_live_notice_survives_mirror_and_settles_failed_pg() {
    let name = concat!(
        module_path!(),
        "::terminal_error_live_notice_survives_mirror_and_settles_failed_pg"
    );
    if !isolated(name, false) {
        return;
    }

    use crate::services::discord::turn_finalizer::{FinalizeContext, SyntheticClaimSnapshot, TerminalEvent, TurnKey};
    use crate::services::agent_protocol::{CodexTurnError, NativeTerminalKind};
    use crate::services::discord::{recovery_engine::o_cut_recorder, shared_state::test_rest};
    use crate::services::discord::turn_bridge::terminal_outcome_delivery::rowless_receipt_test_support::{
        run, run_postlude,
    };

    use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_test_support::DriverCall;

    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(DRIVER_CHANNEL_ID);
    for (i, (owned, anchor, published_prefix)) in [
        (true, 0, ""),
        (true, DRIVER_CURRENT_MSG_ID, ""),
        (false, 0, ""),
        (false, DRIVER_CURRENT_MSG_ID, ""),
        (false, DRIVER_CURRENT_MSG_ID, "already published"),
        (false, DRIVER_USER_MSG_ID, ""),
    ]
    .into_iter()
    .enumerate()
    {
        let channels = [(DRIVER_CHANNEL_ID, RuntimeHandoffKind::CodexTui)];
        let _o = test_override::force_channels(if owned { &channels } else { &[] });
        let mut driver =
            TerminalDeliveryDriver::new_on(make_shared_data_for_tests, ReplaceBehaviour::Edited, 0)
                .with_body(published_prefix.to_owned());
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_i9075_live",
            "terminal quota notice",
        )
        .await
        .expect("PG required");
        let pool = db.connect_and_migrate().await;
        Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(pool.clone());
        let discord = o_cut_recorder::start(DRIVER_CHANNEL_ID).await;
        let _rest = test_rest::install(discord.http.clone());
        let dispatch = (i == 0).then_some("quota-work");
        let _database = if let Some(id) = dispatch {
            let config = driver._temp.path().join("config");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(
                config.join("agentdesk.yaml"),
                "server: {}\ndatabase:\n  enabled: true\n",
            )
            .unwrap();
            let url = format!(
                "{}/{}",
                crate::db::dispatch_test_db::postgres_base_database_url(),
                db.database_name()
            );
            sqlx::query("INSERT INTO task_dispatches (id, status, dispatch_type) VALUES ($1, 'dispatched', 'implementation')")
                .bind(id).execute(&pool).await.unwrap();
            Some(driver.isolate_database_url(&url))
        } else {
            None
        };
        driver.inflight.current_msg_id = anchor;
        driver.inflight.status_message_id = Some(DRIVER_CURRENT_MSG_ID + 30);
        driver.inflight.provider = provider.as_str().into();
        driver.inflight.runtime_kind = Some(RuntimeHandoffKind::CodexTui);
        let (mut ctx, mut state) = driver.parts_for_long_delivery(provider.clone(), None, dispatch);
        let user = MessageId::new(if anchor == DRIVER_USER_MSG_ID {
            anchor
        } else {
            DRIVER_USER_MSG_ID + 100 + i as u64
        });
        let origin = format!("terminal-quota-{i}");
        ctx.user_msg_id = Some(user);
        state.response_sent_offset = published_prefix.len();
        let row = &mut state.inflight_state;
        row.user_msg_id = user.get();
        row.full_response = published_prefix.to_owned();
        row.response_sent_offset = published_prefix.len();
        row.input_origin_ids = vec![origin.clone()];
        row.anchorless_turn_mode = anchor == 0;
        row.turn_nonce = Some(origin.clone());
        row.tui_terminal_kind = Some(NativeTerminalKind::Completed);
        row.tui_terminal_error = Some(CodexTurnError {
            message: "Usage limit reached. Try again at Dec 13th, 2026 10:29 AM.".into(),
            code: "usage_limit_exceeded".into(),
        });
        let error = row.tui_terminal_error.clone();
        state.cancel_token = Arc::new(CancelToken::from_persisted_turn_nonce(
            row.turn_nonce.clone(),
        ));
        inflight::save_inflight_state(row).unwrap();
        let load = || inflight::load_inflight_state(&provider, DRIVER_CHANNEL_ID);
        *row = load().unwrap();
        let generation = row.save_generation;
        assert!(
            mailbox_try_start_turn(
                &driver.shared,
                channel,
                state.cancel_token.clone(),
                UserId::new(1),
                user
            )
            .await
        );
        crate::services::discord::increment_global_active(&driver.shared, "live quota");
        driver
            .shared
            .turn_finalizer
            .submit_terminal_with_claim_snapshot(
                TurnKey::new(
                    channel,
                    user.get(),
                    driver.shared.restart.current_generation,
                ),
                provider.clone(),
                TerminalEvent::Complete,
                FinalizeContext::bridge(),
                Some(SyntheticClaimSnapshot::from_row(row)),
                driver.shared.clone(),
            )
            .await;
        assert!(state.cancel_token.is_completion_cleanup());
        let output = run(ctx, state).await;
        let notices = discord.contents();
        assert_eq!(notices.len(), 1, "O={owned}, anchor={anchor}: {notices:?}");
        assert!(notices[0].contains("Codex 계정 사용량 한도에 도달"));
        assert!(notices[0].contains("2026-12-13 10:29:00 KST"));
        assert!(!notices[0].contains("응답 내용 없이"));
        assert_eq!(discord.calls()[0].reply_to, Some(user.to_string()));
        assert_eq!(driver.completed_publications(), 0);
        let deletes = driver
            .observations()
            .into_iter()
            .filter(|call| call.call == DriverCall::Delete)
            .count();
        assert_eq!(
            deletes,
            usize::from(anchor != 0 && anchor != user.get() && published_prefix.is_empty()),
            "O={owned}, anchor={anchor}, published_prefix={published_prefix:?}"
        );
        assert!(!output.preserves_inflight());
        assert!(output.status_panel_terminal_committed());
        if let Some(id) = dispatch {
            let status: String =
                sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(status, "failed");
        }
        let durable = load().expect("notice ACK before postlude");
        assert_eq!(
            durable
                .terminal_receipt
                .unwrap()
                .codex_quota_ack
                .unwrap()
                .message_id
                .get(),
            900_001
        );
        assert!(durable.save_generation >= generation + 2);
        assert_eq!(output.inflight_state.tui_terminal_error, error);
        assert_eq!(
            output.inflight_state.terminal_receipt.unwrap().outcome,
            crate::db::turns::TerminalOutcome::Failed
        );
        assert_eq!(
            durable.save_generation,
            output.inflight_state.save_generation
        );
        assert_eq!(durable.tui_terminal_error, error);
        assert_eq!(
            durable.terminal_receipt.unwrap().outcome,
            crate::db::turns::TerminalOutcome::Failed
        );
        assert!(!durable.terminal_delivery_committed);
        assert_eq!(durable.response_sent_offset, published_prefix.len());
        assert_eq!(durable.full_response, published_prefix);
        run_postlude(&driver, output, false, false).await;
        let edits = driver
            .observations()
            .into_iter()
            .filter(|o| o.call == DriverCall::Edit)
            .collect::<Vec<_>>();
        assert_eq!(edits.len(), 1, "{edits:?}");
        #[cfg(unix)]
        assert!(edits[0].content.contains("실패"));
        assert!(load().is_none());
        assert!(
            mailbox_snapshot(&driver.shared, channel)
                .await
                .cancel_token
                .is_none()
        );
        let receipt = crate::db::turns::find_origin_receipt(
            &pool,
            &origin,
            "",
            &[DRIVER_CHANNEL_ID.to_string()],
        )
        .await
        .unwrap()
        .expect("durable terminal receipt");
        assert_eq!(receipt.terminal_outcome, "failed");
        assert_eq!(
            receipt.terminal_confirmed_at.timestamp_micros(),
            durable
                .terminal_receipt
                .unwrap()
                .confirmed_at
                .timestamp_micros()
        );
        assert_eq!(discord.contents(), notices);
        assert!(driver.publish_entries().is_empty());
        let summaries = driver.published_bodies.lock().unwrap();
        assert_eq!(
            summaries.len(),
            usize::from(!owned),
            "O={owned}, anchor={anchor}: {summaries:?}"
        );
        assert!(
            summaries
                .iter()
                .all(|text| text.starts_with("-# ⚠️ 오류 · ")),
            "{summaries:?}"
        );
    }
}
