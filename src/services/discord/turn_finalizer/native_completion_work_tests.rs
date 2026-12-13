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
    let shared = fixture.shared(1);
    let (f, attempt, owner, mut row) = fixture.primary(&shared, 81480612).await;
    row.dispatch_id = Some(WORK.into());
    inflight::save_inflight_state(&row).unwrap();
    fixture
        .commit(&owner, &attempt, &f, &row, Some("native answer"))
        .await;
    drop(owner);
    drop(shared);
    let shared = fixture.shared(2);
    let owner = super::super::native_redesign_red::r3_channel(&shared, row.channel_id).await;
    assert!(
        NativeEffectPorts::new(&shared)
            .drive(&owner, &attempt)
            .await
            .unwrap()
    );
    assert_eq!(state(pool, WORK).await.0, "failed");
    let failures: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dispatch_events WHERE dispatch_id=$1 AND transition_source='turn_bridge_dispatch_failure'",
    ).bind(WORK).fetch_one(pool).await.unwrap();
    assert_eq!(failures, 1);
    assert!(transcript(pool, &turn(&row)).await.is_some());
    assert!(on_disk(row.channel_id).is_none());
    assert!(
        api.take()
            .iter()
            .any(|call| call.starts_with("GET /api/dispatches/native-work "))
    );
    work.close().await;
}

use crate::services::discord::turn_view_reconciler::TurnViewTarget;
use poise::serenity_prelude::MessageId;

pub(super) fn queued_view(
    fixture: &CompletionFixture,
    shared: &SharedData,
    row: &inflight::InflightTurnState,
) -> TurnViewTarget {
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(row.channel_id),
        MessageId::new(row.user_msg_id),
    );
    let view = fixture.root.join(format!(
        "discord_turn_view_reconciler/intake_user_message/{}-{}.json",
        row.channel_id, row.user_msg_id
    ));
    crate::services::discord::runtime_store::atomic_write(
        &view,
        &json!({
            "version": 2, "provider": "claude", "kind": "intake_user_message",
            "channel_id": row.channel_id, "message_id": row.user_msg_id,
            "owner_generation": row.born_generation, "owner_turn_id": turn(&row),
            "applied": "queued", "identity_label": "intake", "token_hash": shared.token_hash,
        })
        .to_string(),
    )
    .unwrap();
    target
}

pub(super) async fn classifier_refusal(fixture: &CompletionFixture) -> (usize, usize) {
    for case in ["replaced", "observe"] {
        assert_eq!(refusal_case(fixture, case).await, (1, 0), "{case}");
    }
    refusal_case(fixture, "original").await
}

async fn refusal_case(fixture: &CompletionFixture, case: &str) -> (usize, usize) {
    use super::super::{
        native_redesign_red::r3_boot,
        terminal::{effect_fixture, exact_member},
    };
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::turn_finalizer::native_effects::{
        NativeEffectPorts, capture_evidence,
    };
    use crate::services::tui_o::cutover::test_override::force_channels;
    use crate::services::turn_orchestrator::native_settlement::{self as owner, EffectReason};

    let observe = case == "observe";
    let generation = if case == "original" { 1 } else { 2 };
    let channel = 1_430_000_000_000_008_748 + 10 * (generation - 1 + u64::from(observe));
    let _owned = force_channels(&[(channel, ClaudeTui)]);
    let runtime = fixture._runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&runtime).unwrap();
    let shared = r3_boot(&runtime, &authority, &fixture.pool, generation);
    let (mut f, id, owner) = effect_fixture(
        &shared,
        &fixture.root.join(format!("refusal-{case}.json")),
        channel,
        !observe,
        json!({"host":"herdr","owner":"fixture-pane","root":runtime,"execution_nonce":"incarnation-1"}),
    ).await;
    if observe {
        f.ticket.owning_episode = Some(crate::domain::human_input::native_source::Episode {
            user_message_id: channel + 2,
            generation,
            turn_nonce: "unrelated-live-primary".into(),
            extra: Default::default(),
        });
    }
    let (key, actor) = b2b_active(&f, &shared).await;
    let mut row = b2b_row(&f);
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let row = on_disk(channel).unwrap();
    if observe {
        f.ticket.owning_episode = None;
    }
    let mut marker = row.clone();
    marker.user_msg_id = f.ticket.key["identity"]["primary"].as_u64().unwrap();
    marker.born_generation = f.ticket.key["identity"]["queued_generation"]
        .as_u64()
        .unwrap();
    let target = queued_view(fixture, &shared, &marker);
    let member = format!(
        "{}\n",
        json!({
            "type":"user","uuid":"own","sessionId":"native","message":{"role":"user","content":"한국어 원본 입력"}
        })
    );
    let refusal = format!(
        "{}\n",
        json!({
            "type":"system","subtype":"model_refusal_no_fallback","uuid":"blocked","sessionId":"native",
            "isSidechain":false,"content":"","refusedUserMessageUuid":"own"
        })
    );
    let opening = member.len() as u64;
    let end = opening + refusal.len() as u64;
    std::fs::write(
        &f.ticket.source.as_ref().unwrap().transcript,
        member + &refusal,
    )
    .unwrap();
    let evidence = Evidence::completed_for_test(
        id.namespace.clone(),
        f.ticket.clone(),
        opening,
        (opening, opening, end),
        "own".into(),
        Disposition::Cancelled,
    );
    exact_member(&owner, &id, &f, opening, end).await;
    let mut store = owner.lock().await;
    let waiting = owner::AttemptId {
        namespace: id.namespace.clone(),
        key: "waiting-after-refusal".into(),
    };
    store
        .apply(
            store.settlement().epoch(),
            owner::SettlementEvent::Plan {
                attempt: waiting.clone(),
                ticket: owner::Ticket {
                    input: marker.user_msg_id + 1,
                    generation: 1,
                },
                frame: owner::Frame {
                    hash: owner::FrameHash::Sha256([3; 32]),
                    offset: 0,
                },
                attribution: None,
            },
        )
        .unwrap();
    store.wait_commit().unwrap();
    let capture = |range| {
        capture_evidence(
            store.settlement().attempt(&id).unwrap(),
            &id,
            &evidence,
            (!observe).then_some(&row),
            range,
            None,
            true,
        )
    };
    assert!(capture(Some([opening + 1, end])).is_err());
    let (command, capture) = capture(Some([opening, end])).unwrap();
    assert_eq!(
        capture.reason,
        EffectReason::ClassifierRefused {
            notice_key: "own#safety_classifier".into()
        }
    );
    let port = NativeEffectPorts::new(&shared);
    for index in 0..2 {
        store
            .publish_effect(id.clone(), command.clone(), capture.clone())
            .await
            .unwrap();
        if index == 0 {
            if case == "replaced" {
                let mut next = row.clone();
                next.turn_nonce = Some("after-refusal".into());
                next.hosted_execution_nonce = Some("next-execution".into());
                inflight::save_inflight_state(&next).unwrap();
                assert!(on_disk(channel).unwrap().save_generation > row.save_generation);
            }
            assert_eq!(
                port.dispatch(&mut store, &id).await.unwrap(),
                Some(owner::EffectStep::CloseRefusal)
            );
        }
        while port.dispatch(&mut store, &id).await.unwrap().is_some() {}
    }
    if observe {
        let state = shared.mailbox(key.channel_id).snapshot().await;
        assert!(Arc::ptr_eq(&actor, state.cancel_token.as_ref().unwrap()));
        assert_eq!(
            on_disk(channel).unwrap().save_generation,
            row.save_generation
        );
        assert!(!store.settlement().queue_eligible(&id));
    }
    if case == "replaced" {
        assert_eq!(
            on_disk(channel).unwrap().turn_nonce.as_deref(),
            Some("after-refusal")
        );
    }
    let original = shared.turn_view_reconciler.ops();
    let ops = original.iter().filter(|op| op.target == target);
    assert!(matches!(
        store.settlement().attempt(&waiting).unwrap().phase,
        owner::AttemptPhase::Planned { .. }
    ));
    let posted: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(posted, 0);
    (
        ops.clone().filter(|op| op.emoji == '⏳' && !op.add).count(),
        ops.filter(|op| op.emoji == '✅' && op.add).count(),
    )
}

const T2_CHANNEL: u64 = 1_430_000_000_008_691_000;

pub(super) fn queued_t2_clear_children(path: &str) {
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
    for executed in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let output = herdr::child_command(path, T2_CHANNEL + u64::from(executed), home.path())
            .env_remove(crate::services::tui_o::cutover::test_override::AS_CHILD_ENV)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success()
                && stdout.lines().any(|line| line
                    .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
            "T2 executed={executed}: {}\n{stdout}\n{stderr}",
            output.status
        );
    }
}

pub(super) fn queued_t2_clear_child() -> bool {
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
    use crate::services::tui_o::cutover::test_override::CHANNELS_ENV;

    if !herdr::is_child() {
        return false;
    }
    let channels: serde_json::Value =
        serde_json::from_str(&std::env::var(CHANNELS_ENV).unwrap()).unwrap();
    let channel = channels[0][0].as_u64().unwrap();
    assert!([T2_CHANNEL, T2_CHANNEL + 1].contains(&channel));
    let rig = herdr::P11TerminationRig::boot(channel);
    let install = rig.thread_installer();
    install();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap()
        .block_on(queued_t2_clear(&rig, channel, channel == T2_CHANNEL + 1));
    true
}

async fn queued_t2_clear(
    rig: &crate::services::discord::krx_session_host_test_host::herdr_termination_rig::P11TerminationRig,
    channel: u64,
    executed: bool,
) {
    use super::super::native_redesign_red::{r3_boot, r3_keyed, r3_reserve};
    use crate::db::session_transcripts::capture_native_transcript_revision;
    use crate::domain::human_input::native_source::Source;
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::{
        commands::clear_channel_session_state,
        host_teardown_gate::test_support::channel_key,
        krx_session_host_test_host::herdr_termination_rig as herdr,
        queue_dispatch::persistence_context,
        turn_finalizer::native_effects::{NativeEffectPorts, capture_evidence},
    };
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::turn_orchestrator::{PendingQueueItem, native_settlement as owner};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::in_runtime(TestRuntimeRootGuard::with_isolated_config()).await;
    std::fs::create_dir_all(&fixture.root).unwrap();
    let runtime = fixture._runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&runtime).unwrap();
    let shared = r3_boot(&runtime, &authority, &fixture.pool, 1);
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let _hosted = readiness.claim_for_test(channel);
    let channel_id = ChannelId::new(channel);
    let logical = "AgentDesk-claude-t2-clear";
    let locator = channel_key(&shared, logical);
    let _switches = rig
        .bind(
            &fixture.pool,
            &shared.token_hash,
            &locator,
            herdr::HostedState::Bound,
        )
        .await;
    let pane = rig
        .record(&shared.token_hash, &locator)
        .location
        .unwrap()
        .pane_id;
    let exact_close = [(herdr::SINGLE_PANE_TERMINATION.to_owned(), pane)];
    let selected = "native";
    sqlx::query(
        "UPDATE sessions SET claude_session_id = $2, raw_provider_session_id = $2,
             claude_session_id_recorded_at = NOW() WHERE session_key = $1",
    )
    .bind(&locator)
    .bind(selected)
    .execute(&fixture.pool)
    .await
    .unwrap();

    let transcript_path = fixture.root.join("t2-source.jsonl");
    std::fs::write(&transcript_path, "").unwrap();
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
        &transcript_path.metadata().unwrap(),
    );
    let source = Source {
        target: json!({
            "host": "herdr", "root": runtime, "owner": logical, "execution_nonce": herdr::EXECUTION,
        }),
        provider: "claude".into(),
        session_id: selected.into(),
        transcript: transcript_path,
        file: [dev, ino],
        offset: 0,
        binding_watermark: None,
    };
    let (attempt, reservation) =
        r3_reserve(&shared, channel, "t2-clear", &source, true, true).await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source_for_tests(channel, &attempt, source.clone(), 1)
        .await
        .unwrap();
    r3_keyed(&shared, channel, &attempt, &reservation).await;
    let owner = owners.channel(channel).await.unwrap();
    let input = Fixture {
        ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
        history: Registry::at(fixture.root.join("injected_frames.json")),
        input: serde_json::Value::Null,
    };
    let (key, actor) = b2b_active(&input, &shared).await;
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        key.user_msg_id,
        key.user_msg_id,
        "한국어 원본 입력".into(),
        Some(selected.into()),
        Some(logical.into()),
        Some(source.transcript.display().to_string()),
        None,
        0,
    );
    row.session_key = Some(locator.clone());
    row.turn_nonce = actor.turn_nonce().map(str::to_owned);
    row.born_generation = key.generation;
    row.hosted_execution_nonce = Some(herdr::EXECUTION.into());
    row.runtime_kind = Some(ClaudeTui);
    inflight::save_inflight_state(&row).unwrap();
    let row = on_disk(channel).unwrap();
    let turn_id = turn(&row);

    let waiting = key.user_msg_id + 1;
    let mailbox = shared.mailbox(channel_id);
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id": 7, "message_id": waiting, "channel_id": channel,
        "text": "waiting original", "queued_generation": 1,
    }))
    .unwrap();
    assert!(
        mailbox
            .v2_request(move |slot| slot.as_mut().unwrap().enqueue(&item).map_err(String::from))
            .await
            .unwrap()
    );
    let queued = |shared: Arc<SharedData>| async move {
        let persistence = persistence_context(&shared, &ProviderKind::Claude, channel_id);
        let mailbox = shared.mailbox(channel_id);
        mailbox
            .v2_ensure_channel(&persistence, channel_id)
            .await
            .unwrap();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .capture_native_clear(&persistence, channel_id)
                    .map(|queue| queue.originals())
            })
            .await
            .unwrap()
    };
    let originals = std::collections::BTreeSet::from([waiting]);
    assert_eq!(queued(shared.clone()).await, originals);

    let evidence = proof_in(
        &input,
        &attempt.namespace,
        Some("queued T2"),
        Disposition::Executed,
    );
    let (start, end) = evidence.membership_range.unwrap();
    let receipt = owner::Receipt {
        source: owner::SourceId {
            path: source.transcript.display().to_string(),
            ino,
        },
        generation: key.generation,
        kind: owner::ReceiptKind::User,
        row: start,
        end,
    };
    let frame = hex::encode(Sha256::digest(row.user_text.as_bytes()));
    if executed {
        let version =
            capture_native_transcript_revision(&fixture.pool, &turn_id, &channel.to_string())
                .await
                .unwrap();
        let mut store = owner.lock().await;
        assert!(
            store
                .record_exact_receipt(
                    &attempt,
                    &input.ticket,
                    receipt.clone(),
                    "own",
                    &frame,
                    evidence.range.1
                )
                .await
                .unwrap()
        );
        let (command, capture) = capture_evidence(
            store.settlement().attempt(&attempt).unwrap(),
            &attempt,
            &evidence,
            Some(&row),
            None,
            Some(version),
            true,
        )
        .unwrap();
        store
            .publish_effect(attempt.clone(), command, capture)
            .await
            .unwrap();
    }
    let mut latch = if executed {
        let mut tx = fixture.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO turns (turn_id, channel_id, started_at, finished_at) VALUES ($1, $2, NOW(), NOW())",
        )
        .bind(&turn_id)
        .bind(channel.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        Some(tx)
    } else {
        None
    };
    let end_check = (!executed).then(|| rig.pause_end_check());
    let clear = tokio::spawn({
        let shared = shared.clone();
        async move {
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            clear_channel_session_state(&http, &shared, &ProviderKind::Claude, channel_id, "/clear")
                .await
                .unwrap()
        }
    });
    if let Some(latch) = latch.take() {
        poll_within(
            async || {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                       SELECT 1 FROM pg_stat_activity WHERE datname = current_database()
                       AND wait_event_type = 'Lock' AND query LIKE 'INSERT INTO turns%')",
                )
                .fetch_one(&fixture.pool)
                .await
                .map_err(|e| e.to_string())?;
                waiting
                    .then_some(())
                    .ok_or_else(|| "clear not waiting on prior receipt".into())
            },
            WAIT_CAP,
            "T2 execution receipt",
        )
        .await
        .unwrap();
        let store = owner.lock().await;
        assert!(
            store
                .settlement()
                .clear_fence()
                .unwrap()
                .discarded()
                .is_none()
        );
        assert!(!store.settlement().clear_removal_ready());
        drop(store);
        assert!(rig.writes().is_empty());
        assert_eq!(queued(shared.clone()).await, originals);
        let ids = crate::db::dispatched_sessions::load_provider_session_ids_pg(
            &fixture.pool,
            &locator,
            Some("claude"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(ids.claude_session_id.as_deref(), Some(selected));
        assert!(transcript(&fixture.pool, &turn_id).await.is_none());
        latch.rollback().await.unwrap();
    }
    if let Some(herdr::EndCheckPause { arrived, release }) = end_check {
        await_within(arrived, WAIT_CAP).await.unwrap();
        let mut state = owner.lock().await;
        let progress = state.settlement().clear_fence().unwrap();
        assert!(progress.cancelled());
        assert!(!progress.confirmed());
        assert!(
            state
                .record_exact_receipt(
                    &attempt,
                    &input.ticket,
                    receipt,
                    "own",
                    &frame,
                    evidence.range.1
                )
                .await
                .is_err()
        );
        drop(state);
        release.send(()).unwrap();
    }
    let report = await_within(clear, WAIT_CAP).await.unwrap();
    assert!(report.confirmed(), "{report:?}");
    assert!(report.stopped_turn(), "{report:?}");
    assert_eq!(report.discarded_count(), Some(1));
    assert_eq!(rig.writes(), exact_close);
    assert_eq!(
        herdr::row(&fixture.pool, &locator).await,
        Some((herdr::HostedState::Retired, herdr::EXECUTION.into())),
    );
    assert!(!herdr::held());
    assert!(mailbox.snapshot().await.cancel_token.is_none());
    assert!(on_disk(channel).is_none());
    assert!(queued(shared.clone()).await.is_empty());

    let (permit, exact, request) = {
        let mut store = owner.lock().await;
        let state = store.settlement();
        let progress = state.clear_fence().unwrap();
        assert_eq!(progress.discarded(), Some(&originals));
        assert_eq!(
            progress.selector_result(),
            Some(owner::SelectorResult::Reset)
        );
        assert_eq!(progress.cancelled(), !executed);
        assert!(!state.queue_eligible(&attempt));
        assert_eq!(state.pending_effects().count(), 0);
        let permit = state.clear_permit().unwrap();
        let exact = progress.host_result().unwrap().clone();
        assert!(matches!(&exact, owner::ClearHostResult::ExactEnd(end)
            if end.locator == locator && end.execution.execution_nonce == herdr::EXECUTION));
        let request = progress.fence().request;
        let owner::ClearHostResult::ExactEnd(mut other) = exact.clone() else {
            unreachable!();
        };
        other.execution.execution_nonce = "successor".into();
        assert!(
            store
                .commit_clear(owner::ClearEvent::Ack(
                    permit,
                    owner::ClearAck::Host(owner::ClearHostResult::ExactEnd(other)),
                ))
                .await
                .is_err()
        );
        (permit, exact, request)
    };
    let selector: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT claude_session_id, raw_provider_session_id, provider_resume_fence->>'token'
         FROM sessions WHERE session_key = $1",
    )
    .bind(&locator)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(selector, (None, None, Some(request.to_string())));

    let result = || async {
        let receipt: (String, String) =
            sqlx::query_as("SELECT terminal_outcome, xmin::text FROM turns WHERE turn_id = $1")
                .bind(&turn_id)
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        let transcript: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT id, xmin::text, assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(&turn_id)
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
        (receipt, transcript)
    };
    let before = result().await;
    assert_eq!(before.0.0, if executed { "completed" } else { "cancelled" });
    assert_eq!(before.1.len(), usize::from(executed));
    if executed {
        assert!(before.1[0].2.contains("queued T2"));
    }

    drop(mailbox);
    drop(owner);
    drop(shared);
    let reboot = r3_boot(&runtime, &authority, &fixture.pool, 2);
    let owner = reboot
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .existing(channel)
        .await
        .unwrap()
        .unwrap();
    {
        let mut state = owner.lock().await;
        assert!(state.settlement().clear_fence().unwrap().confirmed());
        assert_ne!(state.settlement().clear_permit(), Some(permit));
        assert!(
            state
                .commit_clear(owner::ClearEvent::Ack(permit, owner::ClearAck::Host(exact)))
                .await
                .is_err()
        );
    }
    assert!(
        NativeEffectPorts::new(&reboot)
            .drive(&owner, &attempt)
            .await
            .unwrap()
    );
    assert!(queued(reboot.clone()).await.is_empty());
    assert_eq!(result().await, before);
    assert_eq!(rig.writes(), exact_close);
    fixture.close().await;
}
