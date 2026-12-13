use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

const TMUX: &str = "AgentDesk-claude-routine-path-b";
const CHANNEL: u64 = 5_707_401;
const LATER_DISPATCH: &str = "dispatch-B-created-after-A";

fn row(user_msg_id: u64, turn_start_offset: u64) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Claude,
        CHANNEL,
        None,
        7,
        user_msg_id,
        user_msg_id + 1,
        "routine prompt".into(),
        None,
        Some(TMUX.into()),
        None,
        None,
        turn_start_offset,
    );
    state.turn_start_offset = Some(turn_start_offset);
    state
}

async fn create_pool() -> (
    crate::db::dispatch_test_db::DispatchPostgresTestDb,
    sqlx::PgPool,
) {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_path_b_dispatch_5707",
        "watcher path b dispatch attribution",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    (db, pool)
}

async fn stored(pool: &sqlx::PgPool, user_msg_id: u64) -> (Option<String>, String) {
    sqlx::query_as::<_, (Option<String>, String)>(
        "SELECT dispatch_id, assistant_message FROM session_transcripts WHERE turn_id = $1",
    )
    .bind(format!("discord:{CHANNEL}:{user_msg_id}"))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn persist(pool: &sqlx::PgPool, record: &PathBRecord<'_>, fallback_called: &AtomicBool) {
    record
        .persist_transcript(
            PathBTranscript {
                pool: Some(pool),
                channel_id: ChannelId::new(CHANNEL),
                provider: &ProviderKind::Claude,
                agent_id: None,
                assistant_message: "watcher body",
                events: &[],
                channel_effects: crate::services::discord::channel_effects::ChannelEffects::Allowed,
                native_held: (false, false),
            },
            || {
                fallback_called.store(true, Ordering::SeqCst);
                async { Some(LATER_DISPATCH.to_string()) }
            },
        )
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pinned_record_never_borrows_a_later_thread_dispatch_pg() {
    let (db, pool) = create_pool().await;
    let called = AtomicBool::new(false);

    // Turn A had no dispatch; B is the thread's newer pending dispatch.
    let a = row(1_420_000_000_000_000_001, 10);
    persist(
        &pool,
        &PathBRecord::select(None, Some(&a), TMUX, 100).unwrap(),
        &called,
    )
    .await;
    assert_eq!(stored(&pool, a.user_msg_id).await.0, None);
    assert!(
        !called.load(Ordering::SeqCst),
        "a pinned record must not consult the thread"
    );

    // A dispatch another writer already stored for the turn survives a pinned rewrite.
    let b = row(1_420_000_000_000_000_002, 10);
    crate::db::session_transcripts::persist_turn_db(
        Some(&pool),
        crate::db::session_transcripts::PersistSessionTranscript {
            turn_id: &format!("discord:{CHANNEL}:{}", b.user_msg_id),
            session_key: None,
            channel_id: Some(&CHANNEL.to_string()),
            agent_id: None,
            provider: Some("claude"),
            dispatch_id: Some("dispatch-A"),
            user_message: "routine prompt",
            assistant_message: "bridge body",
            events: &[],
            duration_ms: None,
            turn_started_at_millis: None,
        },
    )
    .await
    .unwrap();
    persist(
        &pool,
        &PathBRecord::select(None, Some(&b), TMUX, 100).unwrap(),
        &called,
    )
    .await;
    assert_eq!(
        stored(&pool, b.user_msg_id).await,
        (Some("dispatch-A".to_string()), "watcher body".to_string())
    );

    // The pin's own dispatch, or its prompt's DISPATCH: prefix, is the turn's.
    let mut c = row(1_420_000_000_000_000_003, 10);
    c.dispatch_id = Some("dispatch-A".into());
    persist(
        &pool,
        &PathBRecord::select(None, Some(&c), TMUX, 100).unwrap(),
        &called,
    )
    .await;
    assert_eq!(
        stored(&pool, c.user_msg_id).await.0.as_deref(),
        Some("dispatch-A")
    );
    let mut d = row(1_420_000_000_000_000_004, 10);
    d.user_text = "DISPATCH:dispatch-D - title".into();
    persist(
        &pool,
        &PathBRecord::select(None, Some(&d), TMUX, 100).unwrap(),
        &called,
    )
    .await;
    assert_eq!(
        stored(&pool, d.user_msg_id).await.0.as_deref(),
        Some("dispatch-D")
    );
    assert!(!called.load(Ordering::SeqCst));

    // A late row keeps the thread fallback it always had.
    let e = row(1_420_000_000_000_000_005, 10);
    persist(
        &pool,
        &PathBRecord::select(Some(&e), None, TMUX, 100).unwrap(),
        &called,
    )
    .await;
    assert_eq!(
        stored(&pool, e.user_msg_id).await.0.as_deref(),
        Some(LATER_DISPATCH)
    );
    assert!(called.load(Ordering::SeqCst));

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_codex_tool_offsets_persist_pg() {
    use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder;
    use crate::services::discord::tmux::{WatcherToolState, process_watcher_lines_for_turn};
    use serde_json::json;
    let (db, pool) = create_pool().await;
    let base = chrono::DateTime::parse_from_rfc3339("2026-12-12T00:01:00Z").unwrap();
    let line = |at, kind, payload| {
        let timestamp = (base + chrono::Duration::microseconds(at)).to_rfc3339();
        format!(
            "{}\n",
            json!({"timestamp": timestamp, "type": kind, "payload": payload})
        )
    };
    let task = |at, turn, kind| {
        line(
            at,
            "event_msg",
            json!({"type": kind, "turn_id": turn,
            "last_agent_message": format!("{turn} done")}),
        )
    };
    let call = |at, id, key: &str| {
        let mut payload = json!({"type": "function_call", "name": "shell",
            "arguments": {"command": ["ls"]}});
        payload[key] = json!(id);
        if id == "foreign-triplet" {
            payload["turn_id"] = json!("turn-old");
        }
        line(at, "response_item", payload)
    };
    let output = |at, id, key: &str| {
        let mut payload = json!({"type": "function_call_output", "output": "ok"});
        payload[key] = json!(id);
        line(at, "response_item", payload)
    };
    let marker = |at, phase, id| {
        let turn = match (id, phase) {
            ("call-old" | "foreign-triplet", _) | ("other-turn", "end") => Some("turn-old"),
            ("unnamed-turn", "begin") => None,
            _ => Some("turn-new"),
        };
        line(
            at,
            "event_msg",
            json!({"type": format!("exec_command_{phase}"),
            "turn_id": turn, "call_id": id, "synthetic": id == "synthetic"}),
        )
    };
    let previous = [
        task(-2_000_000, "turn-old", "task_started"),
        call(-1_900_000, "call-old", "call_id"),
        marker(-1_880_000, "begin", "call-old"),
        marker(-1_850_000, "end", "call-old"),
        output(-1_800_000, "call-old", "call_id"),
        task(-1_700_000, "turn-old", "task_complete"),
    ]
    .concat();
    let first = [
        task(0, "turn-new", "task_started"),
        call(2_345_000, "call-new", "call_id"),
        marker(2_500_000, "begin", "call-new"),
    ]
    .concat();
    let mut second = [
        marker(2_910_000, "end", "call-new"),
        output(3_000_000, "call-new", "call_id"),
        call(3_200_000, "call-new", "id"),
        output(3_300_000, "call-new", "id"),
        call(3_400_000, "fallback-only", "id"),
        marker(3_500_000, "begin", "fallback-only"),
        marker(3_600_000, "end", "fallback-only"),
        output(3_700_000, "fallback-only", "id"),
    ]
    .concat();
    let mut expected = vec![
        ("call-new", 2345, Some(410)),
        ("call-new", 3200, None),
        ("fallback-only", 3400, None),
    ];
    for (index, (id, begin, end, duration)) in [
        ("missing-begin", None, Some(900), None),
        ("missing-end", Some(100), None, None),
        ("other-turn", Some(100), Some(900), None),
        ("foreign-triplet", Some(100), Some(900), None),
        ("unnamed-turn", Some(100), Some(900), None),
        ("reversed-sub-ms", Some(900), Some(100), None),
        ("synthetic", Some(100), Some(900), None),
        ("duplicate-begin", Some(100), Some(900), None),
        ("duplicate-end", Some(100), Some(900), None),
        ("duplicate-call", Some(100), Some(900), None),
        ("zero", Some(100), Some(900), Some(0)),
        ("after-restore", Some(100), Some(20_100), Some(20)),
    ]
    .into_iter()
    .enumerate()
    {
        let at = 4_000_000 + index as i64 * 1_000_000;
        second.push_str(&call(at, id, "call_id"));
        expected.push((id, at / 1000, duration));
        for (phase, offset) in [("begin", begin), ("end", end)] {
            if let Some(offset) = offset {
                let evidence = marker(at + offset, phase, id);
                second.push_str(&evidence);
                if matches!(
                    (id, phase),
                    ("duplicate-begin", "begin") | ("duplicate-end", "end")
                ) {
                    second.push_str(&evidence);
                }
            }
        }
        if id == "duplicate-call" {
            second.push_str(&call(at + 1000, id, "call_id"));
            expected.push((id, at / 1000 + 1, duration));
        }
        second.push_str(&output(at + 30_000, id, "call_id"));
    }
    second.push_str(&task(17_000_000, "turn-new", "task_complete"));
    let start = previous.len() as u64;
    let subsequent = start + first.len() as u64;
    let parse = |restored, source, epoch| {
        let mut state = crate::services::session_backend::StreamLineState::new();
        let mut response = String::new();
        let mut tools = WatcherToolState::new();
        tools.set_provider(&ProviderKind::Codex);
        let prefix = if restored { first.as_bytes() } else { &[] };
        tools.restore_native_codex(
            RolloutRecordDecoder::from_reader(prefix).unwrap(),
            &mut response,
        );
        if !restored {
            tools.set_native_codex_read_source(Some((1, 2)), (1, 0));
            let mut buffer = format!("{previous}{first}");
            let outcome = process_watcher_lines_for_turn(
                &mut buffer,
                &mut state,
                &mut response,
                &mut tools,
                Some(0),
                Some(start),
            );
            assert!(!outcome.found_result);
            assert!(buffer.is_empty());
        }
        tools.set_native_codex_read_source(source, epoch);
        let mut buffer = second.clone();
        let outcome = process_watcher_lines_for_turn(
            &mut buffer,
            &mut state,
            &mut response,
            &mut tools,
            Some(subsequent),
            Some(start),
        );
        assert!(outcome.found_result);
        assert!(buffer.is_empty());
        assert_eq!(response, "turn-new done");
        (tools, response)
    };
    for (source, epoch) in [
        (Some((1, 3)), (1, 0)),
        (Some((1, 2)), (1, 1)),
        (Some((1, 2)), (0, 0)),
        (None, (1, 0)),
    ] {
        let (tools, _) = parse(false, source, epoch);
        assert!(
            tools
                .transcript_events
                .iter()
                .all(|event| event.exec_ms.is_none())
        );
    }
    let (restored, _) = parse(true, Some((1, 2)), (1, 0));
    let restored_durations: Vec<_> = restored
        .transcript_events
        .iter()
        .filter_map(|event| {
            event
                .exec_ms
                .map(|ms| (event.span_id.as_deref().unwrap(), event.offset_ms, ms))
        })
        .collect();
    assert_eq!(
        restored_durations,
        [("zero", None, 0), ("after-restore", None, 20)]
    );
    assert!(restored.transcript_events.iter().any(|event| {
        event.span_id.as_deref() == Some("foreign-triplet") && event.exec_ms.is_none()
    }));
    let (tools, response) = parse(false, Some((1, 2)), (1, 0));
    let turn = row(1_420_000_000_000_000_031, start);
    PathBRecord::select(None, Some(&turn), TMUX, subsequent + second.len() as u64)
        .unwrap()
        .persist_transcript(
            PathBTranscript {
                pool: Some(&pool),
                channel_id: ChannelId::new(CHANNEL),
                provider: &ProviderKind::Codex,
                agent_id: None,
                assistant_message: &response,
                events: &tools.transcript_events,
                channel_effects: crate::services::discord::channel_effects::ChannelEffects::Allowed,
                native_held: (false, false),
            },
            || async { None },
        )
        .await;
    let events: String =
        sqlx::query_scalar("SELECT events_json::text FROM session_transcripts WHERE turn_id = $1")
            .bind(format!("discord:{CHANNEL}:{}", turn.user_msg_id))
            .fetch_one(&pool)
            .await
            .unwrap();
    let events: Vec<serde_json::Value> = serde_json::from_str(&events).unwrap();
    let calls: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "tool_use")
        .map(|event| {
            (
                event["span_id"].as_str().unwrap(),
                event["offset_ms"].as_i64().unwrap(),
                event.get("exec_ms").map(|value| value.as_i64().unwrap()),
            )
        })
        .collect();
    assert_eq!(calls, expected);
    assert!(
        events
            .iter()
            .filter(|event| event["kind"] != "tool_use")
            .all(|event| event.get("exec_ms").is_none())
    );
    pool.close().await;
    db.drop().await;
}

/// Recovery and watcher share one elapsed-time parser; pin its contract.
#[test]
fn inflight_duration_ms_contract_8705() {
    let past = (chrono::Local::now() - chrono::Duration::seconds(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let future = (chrono::Local::now() + chrono::Duration::hours(1))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let padded = format!("  {past}\n");
    assert!(
        matches!(inflight_duration_ms(Some(&padded)), Some(ms) if (4_000..60_000).contains(&ms))
    );
    for (input, want) in [
        (None, None),
        (Some("   "), None),
        (Some("2026-13-40 99:00:00"), None),
        (Some(future.as_str()), Some(0)),
    ] {
        assert_eq!(inflight_duration_ms(input), want, "{input:?}");
    }
}
