use super::*;
use crate::services::discord::admin_host_guard::tests::{Recorder, api_child};
use crate::services::discord::tmux::tmux_watcher::{WatcherDispatch, finalize_dispatch};
use crate::services::discord::turn_bridge::RuntimeDatabase;
use axum::http::StatusCode;

const WORK: &str = "native-work";

async fn seed(pool: &sqlx::PgPool, id: &str, kind: &str) {
    sqlx::query("INSERT INTO agents (id,name) VALUES ('worker','worker') ON CONFLICT DO NOTHING")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO kanban_cards (id,title,status,assigned_agent_id) VALUES ($1,$1,'in_progress','worker')")
        .bind(id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO task_dispatches (id,kanban_card_id,to_agent_id,dispatch_type,status) VALUES ($1,$1,'worker',$2,'pending')")
        .bind(id).bind(kind).execute(pool).await.unwrap();
}

async fn state(pool: &sqlx::PgPool, id: &str) -> (String, Option<String>, Option<String>, i64) {
    sqlx::query_as(
        "SELECT status, result::jsonb->>'completion_source', result::jsonb->>'completed_commit',
        (SELECT count(*) FROM dispatch_events WHERE dispatch_id=$1 AND to_status='completed')
        FROM task_dispatches WHERE id=$1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

struct WorkFixture {
    // The live DB configuration must be restored while the ROOT lock still belongs to the fixture.
    live: RuntimeDatabase,
    completion: CompletionFixture,
}

impl WorkFixture {
    async fn new() -> Self {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let completion = CompletionFixture::in_runtime(runtime).await;
        let live = RuntimeDatabase::after_env_lock();
        live.install(&completion.db.database_url);
        Self { live, completion }
    }

    async fn close(self) {
        drop(self.live);
        self.completion.close().await;
    }
}

async fn watcher(
    shared: &SharedData,
    row: &inflight::InflightTurnState,
    held: bool,
    body: &str,
) -> (Option<String>, bool) {
    finalize_dispatch(WatcherDispatch {
        shared,
        channel_id: ChannelId::new(row.channel_id),
        watcher_provider: &ProviderKind::Claude,
        tmux_session_name: row.tmux_session_name.as_deref().unwrap(),
        pin: (held, Some(row)),
        late: (held, Some(row)),
        full_response: body,
        has_assistant_response: true,
        lifecycle_stage_paused: false,
        completion_is_stale_for_newer_turn: false,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_watcher_dispatch_fallback_preserves_work_types_pg() {
    if !api_child(concat!(
        module_path!(),
        "::native_8148_watcher_dispatch_fallback_preserves_work_types_pg"
    )) {
        return;
    }
    let work = WorkFixture::new().await;
    let fixture = &work.completion;
    let pool = &fixture.pool;
    let row = b2b_row(&fixture.input(81480611));
    let shared = fixture.shared(1);
    for (kind, id, held, blocked, completes) in [
        ("implementation", "implementation", false, false, true),
        ("rework", "rework", false, false, true),
        ("implementation", "held-without-id", true, false, true),
        ("implementation", "held-with-id", true, true, false),
    ] {
        let mut row = row.clone();
        row.dispatch_id = blocked.then(|| id.to_owned());
        let api = Recorder::start_with_status(Arc::new(move |_, uri| match uri.path() {
            "/api/internal/pending-dispatch-for-thread" => {
                Some((StatusCode::OK, json!({"dispatch_id":id})))
            }
            "/api/internal/card-thread" => Some((StatusCode::OK, json!({"dispatch_type":kind}))),
            _ => None,
        }))
        .await;
        crate::services::discord::internal_api::init(api.port, None);
        seed(pool, id, kind).await;
        assert!(crate::services::discord::adk_session::parse_dispatch_id(&row.user_text).is_none());
        let observed =
            inflight::o_seed_observation::Guard::new(&ProviderKind::Claude, row.channel_id);
        assert_eq!(
            watcher(&shared, &row, held, "watcher fallback").await,
            (Some(id.into()), true),
            "{id}"
        );
        let progress = observed.snapshot();
        assert_eq!(
            progress.event_count("watcher_dispatch_call"),
            usize::from(!blocked),
            "{id}"
        );
        assert_eq!(
            progress.event_count("watcher_dispatch_non_work"),
            usize::from(!completes && !blocked),
            "{id}"
        );
        let calls = api.take();
        assert!(
            calls
                .iter()
                .any(|call| call.starts_with("GET /api/internal/pending-dispatch-for-thread "))
        );
        assert_eq!(
            calls
                .iter()
                .any(|call| call.starts_with("GET /api/internal/card-thread ")),
            !blocked,
            "{id}"
        );
        assert_eq!(state(pool, id).await.3, i64::from(completes), "{id}");
    }
    work.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_dispatch_snapshot_failure_settles_policy_and_cleans_row_pg() {
    if !api_child(concat!(
        module_path!(),
        "::native_8148_dispatch_snapshot_failure_settles_policy_and_cleans_row_pg"
    )) {
        return;
    }
    let work = WorkFixture::new().await;
    let fixture = &work.completion;
    let pool = &fixture.pool;
    seed(pool, WORK, "implementation").await;
    let api = Recorder::start_with_status(Arc::new(|method, uri| {
        (method == axum::http::Method::GET && uri.path() == "/api/dispatches/native-work")
            .then(|| (StatusCode::SERVICE_UNAVAILABLE, json!({})))
    }))
    .await;
    crate::services::discord::internal_api::init(api.port, None);
    let f = fixture.input(81480612);
    let mut row = b2b_row(&f);
    row.dispatch_id = Some(WORK.into());
    inflight::save_inflight_state(&row).unwrap();
    let evidence = proof(&f, Some("native answer"), Disposition::Executed);
    durable(&f, &evidence);
    let shared = fixture.shared(2);
    fixture.restore(&shared).await;
    assert_eq!(state(pool, WORK).await.0, "failed");
    let failures: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dispatch_events WHERE dispatch_id=$1 AND transition_source='turn_bridge_dispatch_failure'",
    ).bind(WORK).fetch_one(pool).await.unwrap();
    assert_eq!(failures, 1);
    assert!(transcript(pool, &turn(&row)).await.is_some());
    assert!(on_disk(row.channel_id).is_none());
    assert!(cleanup_complete(&f));
    assert!(
        api.take()
            .iter()
            .any(|call| call.starts_with("GET /api/dispatches/native-work "))
    );
    work.close().await;
}

#[tokio::test]
async fn i8691_e50_t2_clear_during_peer_publish_records_the_executed_turn_once_pg() {
    use crate::db::session_transcripts::{
        RecentContextBoundary, RecentContextBoundaryKind, fetch_recent_channel_prompt_context,
        record_recent_context_boundary,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::{
        mailbox_clear_channel,
        runtime_store::durable_publish::flush_probe::{Gate, Plan, Watch},
        turn_finalizer::terminal_handler::native_supply::{
            native_completion::hook_tests::BEFORE_SETTLEMENT_READ, port,
        },
        turn_view_reconciler::{TurnViewTarget, note_intake_turn_started_current},
    };
    use crate::services::tui_o::{
        cutover::test_override::force_channels,
        shadow::SourceRange,
        writer::{input_facts::InputFacts, input_notices::NoticeOrigin},
    };
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use poise::serenity_prelude::{Http, MessageId};

    struct Release(Arc<Gate>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    let fixture = CompletionFixture::new().await;
    let f = fixture.input(1_430_000_000_000_086_915);
    let completion_pool = crate::db::postgres::connect_test_pool_with_max_connections(
        &fixture.db.database_url,
        "E50 T2 completion",
        1,
    )
    .await
    .unwrap();
    let shared = b2b_shared(Some(completion_pool.clone()));
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let _owned = force_channels(&[(row.channel_id, ClaudeTui)]);
    let target =
        TurnViewTarget::intake_user_message(key.channel_id, MessageId::new(row.user_msg_id));
    assert!(
        note_intake_turn_started_current(
            &shared,
            &Arc::new(Http::new("test-token")),
            key.channel_id,
            target.message_id,
            "queued_replay_input_started"
        )
        .await
    );
    supply_register(&f, &shared, key, Some(actor)).await;
    let mailbox = shared.mailbox(key.channel_id);
    mailbox
        .v2_adopt(fixture.root.join("e50-queue.json"), NS.into())
        .await
        .unwrap();
    let mut batch = b2b_batch(&f);
    let records = [
        json!({"type":"user","uuid":"own","sessionId":"native","message":{"content":"한국어 원본 입력"}}),
        json!({"type":"assistant","uuid":"task","sessionId":"native","apiBlockIndex":0,
            "message":{"id":"task","role":"assistant","content":[{"type":"tool_use","id":"background","name":"Task","input":{"run_in_background":true}}]}}),
        json!({"type":"user","uuid":"result","sessionId":"native",
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"background","content":"running"}]}}),
        json!({"type":"progress","isSidechain":true,"agentId":"child","sessionId":"native","data":{"type":"agent_progress"}}),
        json!({"type":"assistant","uuid":"reply","sessionId":"native","apiBlockIndex":0,
            "message":{"id":"reply","role":"assistant","content":[{"type":"text","text":"E50 T2 answer"}]}}),
        json!({"type":"system","subtype":"turn_duration","sessionId":"native"}),
    ];
    std::fs::write(
        &batch.binding.source.path,
        records.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let mut facts = InputFacts::open(batch.binding.clone()).unwrap();
    facts.observe_native().unwrap();
    facts.poll(u64::MAX).unwrap();
    batch.through = facts.observation_progress().0;
    batch.evidence = facts
        .native_evidence(&f.history.native_evidence_registrations_for_test().unwrap())
        .unwrap();
    batch.generation = key.generation;
    batch.binding_seq = 1;
    let origin = NoticeOrigin {
        record: SourceRange {
            source: batch.binding.source.clone(),
            start: 0,
            end: batch.through,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: batch.binding_seq,
        execution_nonce: "incarnation-1".into(),
    };
    let capture = SupplyCapture::new(&f, &fixture.root.join("e50-writer"), true);
    let port = port(row.channel_id, shared.clone(), capture.bindings);
    let path = fixture.root.join("injected_frames.json");
    let peer = Fixture::at(fixture.root.join("peer.json"), row.channel_id + 2, true);
    let gate = Arc::new(Gate::default());
    let release = Release(gate.clone());
    let (start, ready) = std::sync::mpsc::channel();
    let history = f.history.clone();
    let block = gate.clone();
    let publish = tokio::task::spawn_blocking(move || {
        ready.recv_timeout(WAIT_CAP).unwrap();
        let _watch = Watch::new(
            &path,
            Plan {
                block: Some(block),
                ..Plan::default()
            },
        );
        history.prepare(NS, &peer.input)
    });
    let offered = BEFORE_SETTLEMENT_READ
        .scope(
            Box::new(move || {
                start.send(()).unwrap();
                assert!(gate.wait_entered(WAIT_CAP));
            }),
            await_within(port.inner.offer(batch.clone(), batch, 0, origin), WAIT_CAP),
        )
        .await;
    assert_eq!(offered, Err("native control cache busy".into()));
    let held = completion_pool.acquire().await.unwrap();
    let mut clear = Box::pin(mailbox_clear_channel(
        &shared,
        &ProviderKind::Claude,
        key.channel_id,
    ));
    assert!(futures::poll!(clear.as_mut()).is_pending());
    assert!(
        await_within(mailbox.snapshot(), WAIT_CAP)
            .await
            .cancel_token
            .is_some()
    );
    drop(release);
    await_within(publish, WAIT_CAP).await.unwrap().unwrap();
    let saved = f.history.try_native_settlement(NS, &f.ticket).unwrap();
    assert_eq!(
        saved.outcome.as_ref().unwrap().disposition,
        Disposition::Executed
    );
    assert!(!saved.cleanup_complete);
    assert!(on_disk(row.channel_id).is_some());
    let cleared = await_within(clear, WAIT_CAP).await;
    assert!(cleared.removed_token.is_some());
    assert!(cleared.persistence.failed.is_empty());
    let channel = row.channel_id.to_string();
    record_recent_context_boundary(
        Some(&fixture.pool),
        &channel,
        &RecentContextBoundary {
            kind: RecentContextBoundaryKind::Cleared,
            previous_session: None,
        },
    )
    .await
    .unwrap();
    assert!(transcript(&fixture.pool, &turn(&row)).await.is_none());
    drop(held);
    poll_within(
        async || {
            let final_state = f.history.try_native_settlement(NS, &f.ticket)?;
            final_state
                .cleanup_complete
                .then_some(())
                .ok_or_else(|| "control cleanup pending".into())
        },
        WAIT_CAP,
        "E50 T2 cleanup",
    )
    .await
    .unwrap();
    await_within(port.inner.retry(), WAIT_CAP).await;
    let settled = f.history.try_native_settlement(NS, &f.ticket).unwrap();
    assert_eq!(settled.outcome, saved.outcome);
    assert!(settled.extra.contains_key("control_intent"));
    assert!(on_disk(row.channel_id).is_none());
    let ops: Vec<_> = shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target == target)
        .map(|op| (op.emoji, op.add))
        .collect();
    assert_eq!(ops, [('⏳', true), ('⏳', false), ('✅', true)]);
    let (body, channel_context) = transcript(&fixture.pool, &turn(&row)).await.unwrap();
    assert!(body.contains("E50 T2 answer"));
    assert!(!channel_context);
    let (pairs, boundary) = fetch_recent_channel_prompt_context(&fixture.pool, &channel, 10)
        .await
        .unwrap();
    assert!(pairs.is_empty());
    assert_eq!(boundary.unwrap().kind, RecentContextBoundaryKind::Cleared);
    completion_pool.close().await;
    fixture.close().await;
}
