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
                channel_effects: crate::services::discord::scheduled_turn::ChannelEffects::Allowed,
                completion_range: ("", 0),
                settle_pin: None,
                native_held: (false, false),
                herdr_held: false,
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
    let line = |timestamp: &str, kind: &str, payload: serde_json::Value| {
        format!(
            "{}\n",
            json!({"timestamp": timestamp, "type": kind, "payload": payload})
        )
    };
    let run = |turn: &str, call: &str, at: [&str; 4]| {
        [
            line(
                at[0],
                "event_msg",
                json!({"type": "task_started", "turn_id": turn}),
            ),
            line(
                at[1],
                "response_item",
                json!({"type": "function_call", "name": "shell",
                "arguments": "{\"command\":[\"ls\"]}", "call_id": call}),
            ),
            line(
                at[2],
                "response_item",
                json!({"type": "function_call_output",
                "call_id": call, "output": "ok"}),
            ),
            line(
                at[3],
                "event_msg",
                json!({"type": "task_complete", "turn_id": turn,
                "last_agent_message": format!("{turn} done")}),
            ),
        ]
        .concat()
    };
    let previous = run(
        "turn-old",
        "call-old",
        [
            "2026-12-12T00:00:00.000Z",
            "2026-12-12T00:00:00.100Z",
            "2026-12-12T00:00:00.200Z",
            "2026-12-12T00:00:00.300Z",
        ],
    );
    let current = run(
        "turn-new",
        "call-new",
        [
            "2026-12-12T00:01:00.000Z",
            "2026-12-12T00:01:02.345Z",
            "2026-12-12T00:01:03.000Z",
            "2026-12-12T00:01:04.000Z",
        ],
    );
    let start = previous.len() as u64;
    let mut buffer = format!("{previous}{current}");
    let mut state = crate::services::session_backend::StreamLineState::new();
    let mut response = String::new();
    let mut tools = WatcherToolState::new();
    tools.set_provider(&ProviderKind::Codex);
    let prefix = RolloutRecordDecoder::from_reader(std::io::empty()).unwrap();
    tools.restore_native_codex(prefix, &mut response);
    let outcome = process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut response,
        &mut tools,
        Some(0),
        Some(start),
    );
    assert!(outcome.found_result);
    let turn = row(1_420_000_000_000_000_031, start);
    PathBRecord::select(None, Some(&turn), TMUX, start + current.len() as u64)
        .unwrap()
        .persist_transcript(
            PathBTranscript {
                pool: Some(&pool),
                channel_id: ChannelId::new(CHANNEL),
                provider: &ProviderKind::Codex,
                agent_id: None,
                assistant_message: &response,
                events: &tools.transcript_events,
                channel_effects: crate::services::discord::scheduled_turn::ChannelEffects::Allowed,
                completion_range: ("", 0),
                settle_pin: None,
                native_held: (false, false),
                herdr_held: false,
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
        .map(|event| (event["span_id"].clone(), event["offset_ms"].clone()))
        .collect();
    assert_eq!(calls, vec![(json!("call-new"), json!(2345))]);
    pool.close().await;
    db.drop().await;
}

fn marked(user_msg_id: u64, start: u64, turn_id: Option<&str>) -> InflightTurnState {
    let mut state = row(user_msg_id, start);
    state.scheduled = match turn_id {
        Some(turn_id) => crate::services::discord::scheduled_turn::ScheduledTurnMark::Scheduled {
            turn_id: turn_id.to_string(),
            isolated: true,
            outcome: None,
        },
        None => crate::services::discord::scheduled_turn::ScheduledTurnMark::NotScheduled,
    };
    state
}

/// The committed range settles the turn pinned before its relay, else the late
/// row, and only a turn that started inside the range.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_b_settles_only_the_scheduled_turn_that_owns_the_committed_range_pg() {
    use crate::services::discord::scheduled_turn::ChannelEffects;
    use crate::services::scheduled_messages::turn_completion::tests::{
        launch_agent_delivery, stored_outcome,
    };
    let (db, pool) = create_pool().await;
    for turn in ["pin-a", "late-b", "newer-c", "late-d"] {
        launch_agent_delivery(&pool, turn, turn, true, "fail").await;
    }
    let settle = |late: Option<InflightTurnState>, pin: Option<InflightTurnState>| {
        let pool = pool.clone();
        async move {
            let record = PathBRecord::select(late.as_ref(), pin.as_ref(), TMUX, 100);
            let record = record.unwrap_or(PathBRecord {
                state: late.as_ref().or(pin.as_ref()).unwrap(),
                source: PathBSource::Late,
            });
            record
                .persist_transcript(
                    PathBTranscript {
                        pool: Some(&pool),
                        channel_id: ChannelId::new(CHANNEL),
                        provider: &ProviderKind::Claude,
                        agent_id: None,
                        assistant_message: "watcher body",
                        events: &[],
                        channel_effects: ChannelEffects::Suppressed,
                        completion_range: (TMUX, 100),
                        settle_pin: pin.as_ref(),
                        native_held: (false, false),
                        herdr_held: false,
                    },
                    || async { None },
                )
                .await;
        }
    };

    // A snapshot pin A owns the range even when a live late row B was re-read.
    settle(
        Some(marked(1_420_000_000_000_000_011, 50, None)),
        Some(marked(1_420_000_000_000_000_012, 10, Some("pin-a"))),
    )
    .await;
    assert_eq!(
        stored_outcome(&pool, "pin-a").await.as_deref(),
        Some("delivered")
    );
    // A live pin keeps a snapshot late row B from taking this range's outcome.
    settle(
        Some(marked(1_420_000_000_000_000_013, 10, Some("late-b"))),
        Some(marked(1_420_000_000_000_000_014, 10, None)),
    )
    .await;
    assert_eq!(stored_outcome(&pool, "late-b").await, None);
    // A pin that starts at the range end is a newer turn, not this range's owner.
    settle(
        None,
        Some(marked(1_420_000_000_000_000_015, 100, Some("newer-c"))),
    )
    .await;
    assert_eq!(stored_outcome(&pool, "newer-c").await, None);
    // Without a pin the late row settles when it owns the range.
    settle(
        Some(marked(1_420_000_000_000_000_016, 10, Some("late-d"))),
        None,
    )
    .await;
    assert_eq!(
        stored_outcome(&pool, "late-d").await.as_deref(),
        Some("delivered")
    );

    let transcripts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_transcripts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        transcripts, 0,
        "a suppressed completion writes no channel transcript"
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_b_checks_native_custody_on_the_pin_and_late_rows_separately_pg() {
    use crate::services::discord::scheduled_turn::ChannelEffects;
    use crate::services::scheduled_messages::turn_completion::tests::{
        launch_agent_delivery, stored_outcome,
    };
    let (db, pool) = create_pool().await;
    for (index, pin_held) in [true, false].into_iter().enumerate() {
        let turn = format!("custody-pin-{index}");
        launch_agent_delivery(&pool, &turn, &turn, false, "fail").await;
        let pin = marked(1_420_000_000_000_000_021, 10, Some(&turn));
        let late = marked(1_420_000_000_000_000_022 + index as u64, 50, None);
        settle_committed_range(Some(&pool), (&pin, pin_held), (TMUX, 100), "NO_REPLY", &[]).await;
        PathBRecord::select(Some(&late), Some(&pin), TMUX, 100)
            .unwrap()
            .persist_transcript(
                PathBTranscript {
                    pool: Some(&pool),
                    channel_id: ChannelId::new(CHANNEL),
                    provider: &ProviderKind::Claude,
                    agent_id: None,
                    assistant_message: "watcher body",
                    events: &[],
                    channel_effects: ChannelEffects::Allowed,
                    completion_range: (TMUX, 100),
                    settle_pin: Some(&pin),
                    native_held: (pin_held, !pin_held),
                    herdr_held: false,
                },
                || async { None },
            )
            .await;
        let body: Option<String> = sqlx::query_scalar(
            "SELECT assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(format!("discord:{CHANNEL}:{}", late.user_msg_id))
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert_eq!(body.as_deref(), pin_held.then_some("watcher body"));
        assert_eq!(
            stored_outcome(&pool, &turn).await.as_deref(),
            (!pin_held).then_some("no_reply")
        );
    }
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
