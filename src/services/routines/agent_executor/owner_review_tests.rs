use super::*;
use crate::services::discord::health::health_port::owner_input::{OwnerInput, owner_input_actor};
use crate::services::discord::health::routine_ports::build_routine_agent_executor;
#[cfg(unix)]
use crate::services::discord::queue_io::input_owner::cold::v2_cold_observed;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};

async fn accepted_fixture() -> (
    TestPostgresDb,
    sqlx::PgPool,
    RoutineStore,
    RoutineAgentExecutor,
    RunningAgentRoutineRun,
    ChannelMailboxHandle,
) {
    let (handle, _) = owner().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id,name,provider,discord_channel_cc) VALUES('primary','Primary','claude','7272')")
        .execute(&pool).await.unwrap();
    let store =
        RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 262144);
    store
        .attach_routine(NewRoutine {
            agent_id: Some("primary".into()),
            fallback_agent_id: None,
            max_retries: Some(1),
            script_ref: Some("review.js".into()),
            name: "review".into(),
            status: None,
            execution_strategy: "persistent".into(),
            schedule: None,
            next_due_at: Some(Utc::now() - Duration::minutes(1)),
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: Some(60),
        })
        .await
        .unwrap();
    let claimed = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let executor = build_routine_agent_executor(Arc::new(pool.clone()), None, 60);
    OWNER
        .scope(
            handle.clone(),
            STARTS.scope(starts([true]), async {
                let result = executor
                    .start_agent_run(
                        &store,
                        claimed,
                        "review work".into(),
                        None,
                        None,
                        None,
                        None,
                        false,
                    )
                    .await
                    .unwrap();
                assert_eq!(result.status, "running");
            }),
        )
        .await;
    let run = store
        .list_running_agent_runs(10)
        .await
        .unwrap()
        .pop()
        .unwrap();
    (db, pool, store, executor, run, handle)
}

#[tokio::test]
async fn owner_review_p2_bad_owner_does_not_block_a_legacy_completion_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    sqlx::query("UPDATE routine_runs SET result_json=jsonb_set(result_json,'{owner_input,context,run_id}','\"foreign-run\"'),started_at=NOW()-INTERVAL '2 hours' WHERE id=$1")
        .bind(&run.run_id).execute(&pool).await.unwrap();
    store
        .attach_routine(NewRoutine {
            agent_id: Some("primary".into()),
            fallback_agent_id: None,
            max_retries: Some(0),
            script_ref: Some("legacy.js".into()),
            name: "legacy review".into(),
            status: None,
            execution_strategy: "persistent".into(),
            schedule: None,
            next_due_at: Some(Utc::now() - Duration::minutes(1)),
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: Some(60),
        })
        .await
        .unwrap();
    let legacy = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let turn = "review-legacy-turn";
    assert!(
        store
            .mark_agent_turn_started(
                &legacy.run_id,
                turn,
                Some(json!({"status":"started","execution_mode":"process","turn_id":turn})),
                "primary",
                "primary"
            )
            .await
            .unwrap()
    );
    sqlx::query(
        "INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'legacy answer')",
    )
    .bind(turn)
    .execute(&pool)
    .await
    .unwrap();
    let outcomes = OWNER
        .scope(handle, executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert_eq!(
        outcomes.len(),
        1,
        "one malformed owner must not abort the batch"
    );
    assert_eq!(outcomes[0].run_id, legacy.run_id);
    assert_eq!(outcomes[0].status, "succeeded");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn owner_review_p2_completion_before_bind_is_preserved_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    let turn = run.turn_id.as_deref().unwrap();
    sqlx::query("INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'fast answer before bind')").bind(turn).execute(&pool).await.unwrap();
    handle.v2_arm_head_for_tests("fast-attempt").await.unwrap();
    assert!(
        OWNER
            .scope(handle.clone(), executor.poll_agent_runs(&store, 10, false))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        test_access::bind_observer(&store, &run, &handle, "fast-attempt", None)
            .await
            .unwrap()
    );
    let outcomes = OWNER
        .scope(handle, executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert_eq!(
        outcomes.len(),
        1,
        "intent < completion < bind must remain observable"
    );
    assert_eq!(outcomes[0].status, "succeeded");
    let attempts: Value = sqlx::query_scalar("SELECT attempts FROM routine_runs WHERE id=$1")
        .bind(&run.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    for event in attempts
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| matches!(e["event"].as_str(), Some("input_pending" | "started")))
    {
        assert_eq!(event["kind"], "primary");
        assert_eq!(event["agent_id"], "primary");
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn owner_review_p2_armed_timeout_waits_for_settlement_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    handle.v2_arm_head_for_tests("slow-attempt").await.unwrap();
    assert!(
        test_access::bind_observer(&store, &run, &handle, "slow-attempt", None)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE routine_runs SET started_at=NOW()-INTERVAL '2 hours',attempts=jsonb_set(attempts,ARRAY[(jsonb_array_length(attempts)-1)::text,'at'],$2::jsonb) WHERE id=$1")
        .bind(&run.run_id).bind(json!((Utc::now()-Duration::hours(2)).to_rfc3339())).execute(&pool).await.unwrap();
    let outcomes = OWNER
        .scope(handle.clone(), executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert!(
        outcomes.is_empty(),
        "an armed attempt cannot authorize a retry while it still owns the input"
    );
    let count: i32 = sqlx::query_scalar("SELECT retry_count FROM routine_runs WHERE id=$1")
        .bind(&run.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner missing")?;
            let key = owner.active_attempt()?;
            owner.settle(&key, true, 1000)
        })
        .await
        .unwrap();
    let outcomes = OWNER
        .scope(handle, executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    let count: i32 = sqlx::query_scalar("SELECT retry_count FROM routine_runs WHERE id=$1")
        .bind(&run.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (outcomes[0].status.as_str(), count),
        ("failed", 0),
        "a settled attempt was submitted: its timeout closes the run without a second turn"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn owner_review_p2_accepted_missing_owner_never_readmits_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, _old_handle) = accepted_fixture().await;
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(poise::serenity_prelude::ChannelId::new(7272));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("empty-owner.json");
    handle
        .v2_adopt(path.clone(), "routine-tests".into())
        .await
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(
        OWNER
            .scope(handle, executor.poll_agent_runs(&store, 10, false))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        before,
        std::fs::read(&path).unwrap(),
        "a known accepted receipt cannot be recreated from an absent owner"
    );
    let state: (String, i32) =
        sqlx::query_as("SELECT status,retry_count FROM routine_runs WHERE id=$1")
            .bind(&run.run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state, ("running".into(), 0));
    pool.close().await;
    db.drop().await;
}

/// The poll's observer binds the owner's armed attempt itself before it reads completion, so no
/// caller supplies the bind: the first poll only binds, the next one completes.
#[tokio::test]
async fn owner_observer_binds_the_armed_attempt_on_its_own_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    let turn = run.turn_id.as_deref().unwrap();
    handle.v2_arm_head_for_tests("own-attempt").await.unwrap();
    sqlx::query(
        "INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'owned answer')",
    )
    .bind(turn)
    .execute(&pool)
    .await
    .unwrap();
    let first = OWNER
        .scope(handle.clone(), executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert!(first.is_empty(), "the first poll only binds");
    let result: Value = sqlx::query_scalar("SELECT result_json FROM routine_runs WHERE id=$1")
        .bind(&run.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        result["owner_input"]["bind"]["attempt"], "own-attempt",
        "{result}"
    );
    let outcomes = OWNER
        .scope(handle, executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "succeeded");
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn retry_leaf(
    mailbox: &ChannelMailboxHandle,
    nonce: &str,
) -> (serde_json::Value, Vec<String>) {
    use crate::services::claude_tui::input::submission::tests::{frame_renderer, screen, wait};
    use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    let fixture = Fixture::after_shared_test_env_lock();
    let session = format!("retry-{}", uuid::Uuid::new_v4().simple());
    let execution = uuid::Uuid::new_v4().simple().to_string();
    let frame = format!("frame-{nonce}");
    frame_renderer(
        &fixture,
        &session,
        &frame,
        &screen(""),
        &screen(&frame),
        &screen(""),
    );
    let root = crate::services::session_host::current_tmux_owner_marker();
    let context = json!({"schema":1,"provider":"claude","created_at":chrono::Utc::now(),
        "execution_nonce":execution,"tmux_session":session,"channel_id":7272791,
        "owner_runtime_root":root,"host":"owner-retry-test","expected_native_session_id":null,
        "launch_mode":"fresh","provider_root":null});
    let _prepared =
        crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::create(
            serde_json::from_value(context).unwrap(),
        )
        .unwrap();
    let marker = crate::services::session_host::session_temp_path(&session, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &execution).unwrap();
    let attempt = json!({"nonce":nonce,"provider":"claude","target":{"host":"tmux","owner":session,"root":root,"execution_nonce":execution},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    let reserved_frame = frame.clone();
    mailbox
        .v2_request(move |slot| {
            let digest = format!(
                "{:x}",
                <sha2::Sha256 as sha2::Digest>::digest(reserved_frame.as_bytes())
            );
            let payload = json!({"frame":reserved_frame,"digest":digest,"attribution":{}});
            slot.as_mut()
                .ok_or("no owner")?
                .reserve(
                    serde_json::from_value(attempt).map_err(|e| e.to_string())?,
                    serde_json::from_value(payload).map_err(|e| e.to_string())?,
                )
                .map(drop)
        })
        .await
        .unwrap();
    let ticket = Arc::new(Mutex::new(None));
    let transcript = fixture.root.path().join("not-created.jsonl");
    crate::services::claude_tui::readiness::test_support::pre_source(&session, &transcript);
    let pane_name = session.clone();
    let submitted_ticket = ticket.clone();
    let leaf = move |frame: String| {
        let submitted = crate::services::claude::first_input::submit_created(
            &transcript.display().to_string(),
            0,
            &session,
            &frame,
        )
        .map_err(|error| format!("{error:?}"))?;
        *submitted_ticket.lock().unwrap() = Some(submitted);
        Ok::<(), String>(())
    };
    let (identity, outcome) = v2_cold_observed(mailbox, 1, Arc::new(|| 1), leaf)
        .await
        .unwrap();
    assert_eq!(outcome.result, Ok(()));
    assert!(outcome.not_sent.is_none());
    let pane = fixture.root.path().join(&pane_name);
    if ticket.lock().unwrap().is_some() {
        wait("retry payload and Enter receipts", || {
            pane.join("enters").exists()
        });
    }
    let received = std::fs::read_to_string(pane.join("frame")).unwrap_or_default();
    assert_eq!(received, frame, "B's actual payload");
    assert_eq!(
        std::fs::read(pane.join("payloads")).unwrap().len(),
        1,
        "B content once"
    );
    assert_eq!(
        std::fs::read(pane.join("enters")).unwrap().len(),
        1,
        "B Enter once"
    );
    assert!(ticket.lock().unwrap().is_some(), "B's real submit ticket");
    (identity, vec![received])
}

/// Reserves the head as `nonce` and arms it in its bootstrap window, runs `poll` there, then a
/// modal veto ends it unsent and holds the original for its retry.
#[cfg(unix)]
async fn bootstrap_held_by_modal<T>(
    handle: &ChannelMailboxHandle,
    nonce: &str,
    poll: impl std::future::Future<Output = T>,
) -> T {
    let attempt = serde_json::json!({"nonce":nonce,"provider":"claude","target":{"host":"tmux","owner":"bootstrap-pane","root":"/test","execution_nonce":"execution"},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    let reserved = handle.v2_request(move |slot| {
        let payload = serde_json::json!({"frame":"frame","digest":"digest","attribution":{}});
        let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
        let payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.reserve(attempt, payload).map(drop)
    });
    reserved.await.unwrap();
    let (armed, in_window) = tokio::sync::oneshot::channel();
    let (polled, release) = std::sync::mpsc::channel::<()>();
    let owner = handle.clone();
    let cold = tokio::spawn(async move {
        let effect = move |_| {
            let _ = armed.send(());
            let _ = release.recv();
            crate::services::claude_tui::owner_input::vetoed("Modal");
            Ok::<(), String>(())
        };
        v2_cold_observed(&owner, 0, std::sync::Arc::new(|| 0), effect).await
    });
    if in_window.await.is_err() {
        panic!("cold: {:?}", cold.await.unwrap().map(|r| r.0));
    }
    let during = poll.await;
    polled.send(()).unwrap();
    let (identity, outcome) = cold.await.unwrap().unwrap();
    let proof = outcome
        .not_sent
        .expect("a modal veto proves nothing was sent");
    let held = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let key = serde_json::from_value(identity).map_err(|e| e.to_string())?;
        owner.hold_not_sent(&key, proof)
    });
    held.await.unwrap();
    during
}

/// The observer bind a routine run records, Null while none is bound.
#[cfg(unix)]
async fn bound(pool: &sqlx::PgPool, run_id: &str) -> Value {
    let result: Value = sqlx::query_scalar("SELECT result_json FROM routine_runs WHERE id=$1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .unwrap();
    result["owner_input"]["bind"].clone()
}

/// An attempt still in its bootstrap window is no observer's: the poll there binds nothing.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_observer_binds_nothing_in_a_bootstrap_window_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    let poll = OWNER.scope(handle.clone(), executor.poll_agent_runs(&store, 10, false));
    let during = bootstrap_held_by_modal(&handle, "bootstrap-a", poll).await;
    assert!(during.unwrap().is_empty());
    let bind = bound(&pool, &run.run_id).await;
    assert_eq!(bind, Value::Null, "nothing bound in the bootstrap window");
    pool.close().await;
    db.drop().await;
}

/// A modal ends attempt A unsent: a completion recorded under its turn completes nothing, and the
/// retry of the same admission is the attempt bound and completed.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owner_observer_ignores_a_held_attempts_completion_and_completes_its_retry_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    let turn = run.turn_id.as_deref().unwrap();
    let poll = || OWNER.scope(handle.clone(), executor.poll_agent_runs(&store, 10, false));
    bootstrap_held_by_modal(&handle, "bootstrap-a", async {}).await;
    let bind = || bound(&pool, &run.run_id);
    // A completion recorded while only the unsent A was attempted completes nothing.
    sqlx::query("INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'retried')")
        .bind(turn)
        .execute(&pool)
        .await
        .unwrap();
    assert!(poll().await.unwrap().is_empty(), "A's completion is stale");
    assert_eq!(bind().await, Value::Null, "still unbound before B");
    let (identity, frames) = retry_leaf(&handle, "retry-b").await;
    assert_eq!(frames, ["frame-retry-b"], "B's own payload, once");
    let settled = handle.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let key = serde_json::from_value(identity).map_err(|e| e.to_string())?;
        owner.settle(&key, true, 1)?;
        Ok((
            owner.snapshot.admission_receipts.len(),
            owner.snapshot.terminal_identities.len(),
        ))
    });
    assert_eq!(
        settled.await.unwrap(),
        (1, 1),
        "one admission, delivered once"
    );
    assert!(
        poll().await.unwrap().is_empty(),
        "the first poll only binds"
    );
    assert_eq!(bind().await["attempt"], "retry-b");
    let outcomes = poll().await.unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "succeeded");
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn start_failure_retained_routine_closes_without_retry_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool, store, executor, run, handle) = accepted_fixture().await;
    let retained = handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner")?;
            let front = owner.front().ok_or("front")?;
            owner.grant_front(&front)?;
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("claim")?;
            let kind =
                serde_json::from_value(json!("endpoint_not_local")).map_err(|e| e.to_string())?;
            owner.start_failed(
                &front,
                owner.claim_number(),
                std::slice::from_ref(&front.1),
                None,
                kind,
                "typed refusal",
            )
        })
        .await
        .unwrap();
    assert_eq!(retained, Some(true));
    let poll = || {
        OWNER.scope(
            handle.clone(),
            STARTS.scope(
                RefCell::new(VecDeque::new()),
                executor.poll_agent_runs(&store, 10, false),
            ),
        )
    };
    assert!(poll().await.unwrap().is_empty());
    assert!(poll().await.unwrap().is_empty());
    let state: (String, i32, Option<DateTime<Utc>>, String) = sqlx::query_as(
        "SELECT status,retry_count,next_retry_at,error FROM routine_runs WHERE id=$1",
    )
    .bind(&run.run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((&*state.0, state.1, state.2), ("failed", 0, None));
    assert!(state.3.starts_with("start_rejected: "));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    pool.close().await;
    db.drop().await;
}

#[derive(Clone, Copy)]
enum SettlementBoundary {
    Untried,
    Claimed,
    Approved,
    HerdrIdle,
}

async fn settlement_boundary(
    boundary: SettlementBoundary,
    recover: bool,
) -> (String, bool, bool, i32) {
    settlement_case(boundary, recover, None).await
}

async fn settlement_case(
    boundary: SettlementBoundary,
    recover: bool,
    once_status: Option<&str>,
) -> (String, bool, bool, i32) {
    let (db, pool, store, executor, run, old_handle) = accepted_fixture().await;
    if once_status.is_some() {
        sqlx::query("UPDATE routine_runs SET run_spec=run_spec || $2::jsonb WHERE id=$1")
            .bind(&run.run_id)
            .bind(json!({"conditional_once":true,"conditional_hash":"A","retry_after_start":false}))
            .execute(&pool)
            .await
            .unwrap();
    }
    let mut input = OwnerInput::restore(run.result_json.unwrap()["owner_input"].clone()).unwrap();
    let deadline = u64::try_from(Utc::now().timestamp_millis()).unwrap();
    input.context[ChannelMailboxHandle::ROUTINE_DELIVERY_DEADLINE] = json!(deadline);
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(poise::serenity_prelude::ChannelId::new(7272));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("settlement-owner.json");
    handle
        .v2_adopt(path.clone(), input.namespace.clone())
        .await
        .unwrap();
    assert!(
        owner_input_actor()
            .confirm_admission(&input, &handle)
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE routine_runs SET result_json=jsonb_set(result_json,'{owner_input}',$2)
        WHERE id=$1",
    )
    .bind(&run.run_id)
    .bind(json!(input))
    .execute(&pool)
    .await
    .unwrap();
    drop(old_handle);
    match boundary {
        SettlementBoundary::Untried => {}
        SettlementBoundary::Claimed | SettlementBoundary::Approved => {
            handle
                .v2_reserve_head_for_tests("settlement", false)
                .await
                .unwrap();
            handle
                .v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("owner missing")?;
                    let key = owner.active_attempt()?;
                    drop(owner.arm_bootstrap(&key, 0)?);
                    if matches!(boundary, SettlementBoundary::Approved) {
                        owner.approve_first_key(&key, &|| 0)?;
                    } else if !recover {
                        assert_eq!(
                            owner.approve_first_key(&key, &|| deadline),
                            Err("routine_delivery_deadline".into())
                        );
                    }
                    Ok(())
                })
                .await
                .unwrap();
        }
        SettlementBoundary::HerdrIdle => {
            handle
                .v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("owner missing")?;
                    let front = owner.front().ok_or("owner front missing")?;
                    owner.hold_front(&front)
                })
                .await
                .unwrap();
        }
    }

    let handle = if recover && matches!(boundary, SettlementBoundary::Claimed) {
        let restarted =
            ChannelMailboxRegistry::default().handle(poise::serenity_prelude::ChannelId::new(7272));
        restarted
            .v2_adopt(path, input.namespace.clone())
            .await
            .unwrap();
        restarted
    } else {
        handle
    };
    let expired = (Utc::now() - Duration::hours(2)).to_rfc3339();
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at=NOW()-INTERVAL '1 second',
        attempts=jsonb_set(attempts, ARRAY[(jsonb_array_length(attempts)-1)::text,'at'], $2::jsonb)
        WHERE id=$1",
    )
    .bind(&run.run_id)
    .bind(json!(expired))
    .execute(&pool)
    .await
    .unwrap();
    if recover {
        OWNER
            .scope(handle.clone(), executor.recover_stale_running_runs(&store))
            .await
            .unwrap();
    } else {
        OWNER
            .scope(handle.clone(), executor.poll_agent_runs(&store, 10, false))
            .await
            .unwrap();
    }

    let (status, retries, projection): (String, i32, String) = sqlx::query_as(
        "SELECT status,retry_count,result_json->>'status' FROM routine_runs WHERE id=$1",
    )
    .bind(&run.run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (empty, payload_started) = handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("owner missing")?;
            let after_deadline = deadline.saturating_add(1);
            let payload_started = owner.active_attempt().ok().is_some_and(|key| {
                owner.approve_first_key(&key, &|| after_deadline).is_ok()
                    && owner.payload_started(&key, after_deadline).is_ok()
            });
            let snapshot = owner.json()?;
            let empty = snapshot["items"] == json!([])
                && snapshot["head_injection"].is_null()
                && snapshot["retained_inputs"] == json!([]);
            Ok((empty, payload_started))
        })
        .await
        .unwrap();
    if matches!(boundary, SettlementBoundary::Approved) {
        if let Some(expected) = once_status {
            sqlx::query("INSERT INTO session_transcripts(turn_id,assistant_message) VALUES('wrong-turn','not this run')")
                .execute(&pool).await.unwrap();
            executor.recover_stale_running_runs(&store).await.unwrap();
            let pending = store.get_routine(&run.routine_id).await.unwrap().unwrap();
            assert_eq!(pending.status, "enabled");
            assert!(pending.checkpoint.is_none());
            if expected == "detached" {
                assert!(store.detach_routine(&run.routine_id).await.unwrap());
            }
        }
        sqlx::query(
            "INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'late receipt')",
        )
        .bind(run.turn_id.as_deref().unwrap())
        .execute(&pool)
        .await
        .unwrap();
        store
            .record_late_owner_completions_for_test()
            .await
            .unwrap();
        let (closed, evidence): (String, Option<String>) = sqlx::query_as(
            "SELECT status,result_json#>>'{late_completion,kind}' FROM routine_runs WHERE id=$1",
        )
        .bind(&run.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (closed.as_str(), evidence.as_deref()),
            (status.as_str(), Some("transcript"))
        );
        if let Some(expected) = once_status {
            executor.recover_stale_running_runs(&store).await.unwrap();
            let settled = store.get_routine(&run.routine_id).await.unwrap().unwrap();
            let checkpoint = settled.checkpoint.unwrap();
            assert_eq!(checkpoint["$adk"]["detection_hashes"], json!(["A"]));
            assert_eq!(checkpoint["$adk"]["once_completed"], true);
            assert_eq!(settled.status, expected);
            assert_eq!(
                settled.pause_reason.as_deref(),
                (expected == "paused").then_some("once_completed")
            );
            let dir = tempfile::tempdir().unwrap();
            let loader =
                crate::ke_routines_tests::agent_executor_execution_pg::once_script(dir.path());
            if expected == "paused" {
                sqlx::query(
                    "UPDATE routines SET next_due_at=NOW()-INTERVAL '1 second' WHERE id=$1",
                )
                .bind(&run.routine_id)
                .execute(&pool)
                .await
                .unwrap();
            }
            let next = crate::services::routines::run_due_tick(
                &store,
                &loader,
                &[dir.path().to_path_buf()],
                Some(&executor),
                None,
                1,
                false,
            )
            .await
            .unwrap();
            assert!(next.is_empty());
            assert!(!dir.path().join("checks").exists());
            if expected == "detached" {
                assert!(matches!(
                    store
                        .delete_detached_routine(&run.routine_id, Some("primary"), None)
                        .await
                        .unwrap(),
                    crate::services::routines::DeleteRoutineResult::Deleted {
                        run_history_deleted: 1,
                        ..
                    }
                ));
            }
        }
    } else {
        assert!(
            !owner_input_actor()
                .confirm_admission(&input, &handle)
                .await
                .unwrap_or(false)
        );
    }
    pool.close().await;
    db.drop().await;
    let expected_projection = match (boundary, recover) {
        (SettlementBoundary::Approved, _) => "completion_unconfirmed",
        (_, true) => "interrupted",
        (_, false) => "channel_input_unavailable",
    };
    assert_eq!(projection, expected_projection);
    (status, empty, payload_started, retries)
}

#[tokio::test]
async fn late_owner_transcript_consumes_once_and_stops_checks_pg() {
    for expected in ["paused", "detached"] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        assert_eq!(
            settlement_case(SettlementBoundary::Approved, false, Some(expected)).await,
            ("failed".into(), false, true, 0)
        );
    }
}

#[tokio::test]
async fn e0_deadline_withdraws_untried_original_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    assert_eq!(
        settlement_boundary(SettlementBoundary::Untried, false).await,
        ("failed".into(), true, false, 0)
    );
}

#[tokio::test]
async fn e0_deadline_beats_claimed_first_key_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    assert_eq!(
        settlement_boundary(SettlementBoundary::Claimed, false).await,
        ("failed".into(), true, false, 0)
    );
}

#[tokio::test]
async fn e0_deadline_preserves_approved_payload_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    assert_eq!(
        settlement_boundary(SettlementBoundary::Approved, false).await,
        ("failed".into(), false, true, 0)
    );
}

#[tokio::test]
async fn e0_deadline_withdraws_herdr_idle_wait_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    assert_eq!(
        settlement_boundary(SettlementBoundary::HerdrIdle, false).await,
        ("failed".into(), true, false, 0)
    );
}

#[tokio::test]
async fn e0_recovery_settles_all_owner_boundaries_pg() {
    let mut outcomes = Vec::new();
    for boundary in [
        SettlementBoundary::Untried,
        SettlementBoundary::Claimed,
        SettlementBoundary::Approved,
        SettlementBoundary::HerdrIdle,
    ] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        outcomes.push(settlement_boundary(boundary, true).await);
    }
    assert_eq!(
        outcomes,
        [
            ("interrupted".into(), true, false, 0),
            ("interrupted".into(), true, false, 0),
            ("interrupted".into(), false, true, 0),
            ("interrupted".into(), true, false, 0),
        ]
    );
}

#[tokio::test]
async fn i8216_final_only_no_reply_settles_without_a_visible_result_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (handle, _) = owner().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id,name,provider,discord_channel_cc) VALUES('primary','Primary','claude','7272')")
        .execute(&pool).await.unwrap();
    let store =
        RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 262144);
    let routine = store
        .attach_routine(NewRoutine {
            agent_id: Some("primary".into()),
            fallback_agent_id: None,
            max_retries: Some(0),
            script_ref: Some("final-only.js".into()),
            name: "final only".into(),
            status: None,
            execution_strategy: "persistent".into(),
            schedule: None,
            next_due_at: Some(Utc::now() - Duration::minutes(1)),
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: Some(60),
        })
        .await
        .unwrap();
    let run = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let turn = "final-only-turn";
    let pending = json!({"pendingDelivery": {
        "kind": "family-profile-probe", "targetKey": "yohoejang", "triggerDate": "2026-05-31"}});
    let started =
        json!({"status":"started","execution_mode":"process","turn_id":turn,"checkpoint":pending});
    assert!(
        store
            .mark_agent_turn_started(&run.run_id, turn, Some(started), "primary", "primary")
            .await
            .unwrap()
    );
    let raw = "보고 메시지\n\nNO_REPLY 직전 보고";
    let events = json!([
        {"kind": "assistant", "content": "보고 메시지"},
        {"kind": "result", "content": "NO_REPLY",
         "status": crate::db::session_transcripts::NO_REPLY_RESULT_STATUS, "is_error": false},
    ]);
    sqlx::query(
        "INSERT INTO session_transcripts(turn_id,assistant_message,events_json) VALUES($1,$2,$3)",
    )
    .bind(turn)
    .bind(raw)
    .bind(&events)
    .execute(&pool)
    .await
    .unwrap();
    let executor = build_routine_agent_executor(Arc::new(pool.clone()), None, 60);
    let outcomes = OWNER
        .scope(handle, executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "succeeded");
    let result = outcomes[0].result_json.as_ref().unwrap();
    assert_eq!(
        result["completion_evidence"],
        "session_transcripts_no_reply"
    );
    let (last_result, checkpoint): (Option<String>, Option<Value>) =
        sqlx::query_as("SELECT last_result, checkpoint FROM routines WHERE id=$1")
            .bind(&routine.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(last_result.as_deref(), Some("NO_REPLY"));
    assert!(checkpoint.is_none_or(|checkpoint| checkpoint.get("lastTriggeredDate").is_none()));
    let stored: String =
        sqlx::query_scalar("SELECT assistant_message FROM session_transcripts WHERE turn_id=$1")
            .bind(turn)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, raw);
    pool.close().await;
    db.drop().await;
}
