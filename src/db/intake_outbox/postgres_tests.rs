use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use serde_json::json;

fn payload(channel: &str, msg: &str) -> InsertPendingPayload {
    InsertPendingPayload {
        execution_requirements: json!({}),
        attachment_refs: serde_json::json!([]),
        target_instance_id: "worker-1".to_string(),
        forwarded_by_instance_id: "leader-1".to_string(),
        provider: "claude".to_string(),
        required_labels: json!(["unreal"]),
        channel_id: channel.to_string(),
        user_msg_id: msg.to_string(),
        replay_source_message_ids: None,
        verified_human: None,
        request_owner_id: "user-100".to_string(),
        request_owner_name: Some("Tester".to_string()),
        user_text: "hello world".to_string(),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "standard".to_string(),
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "agent-x".to_string(),
    }
}

async fn seed_default_test_agent(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('agent-x', 'Test', 'claude', 'unused-channel')
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(pool)
    .await
    .expect("seed default test agent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preserve_on_cancel_round_trips_true_false_and_legacy_null() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    let mut human = payload("ch-preserve-human", "msg-human");
    human.preserve_on_cancel = true;
    let human_id = insert_pending(&pool, &human, 1, None)
        .await
        .expect("insert human row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] postgres module
    let automation_id = insert_pending(
        &pool,
        &payload("ch-preserve-automation", "msg-automation"),
        1,
        None,
    )
    .await
    .expect("insert automation row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] postgres module
    let legacy_id: i64 = sqlx::query_scalar(
        "INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, required_labels,
            channel_id, user_msg_id, request_owner_id, user_text, turn_kind,
            agent_id, provider, status, attempt_no
         ) VALUES (
            'worker-1', 'legacy-leader', '[]'::JSONB,
            'ch-preserve-legacy', 'msg-legacy', 'user-legacy', 'legacy', 'standard',
            'agent-x', 'claude', 'pending', 1
         ) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("insert legacy row without preserve_on_cancel"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] postgres module

    for (id, expected) in [
        (human_id, Some(true)),
        (automation_id, Some(false)),
        (legacy_id, None),
    ] {
        let row: IntakeOutboxRow = sqlx::query_as("SELECT * FROM intake_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read preservation row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] postgres module
        assert_eq!(row.preserve_on_cancel, expected);
    }

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_owned_claim_returns_exact_row_to_pending_without_failure_pollution() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    insert_pending(&pool, &payload("ch-cancel-owned", "msg-owned"), 1, None)
        .await
        .expect("insert owned row"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    let owned = claim_pending_for_target(&pool, "worker-1", "claude", "owner-cancelled")
        .await
        .expect("claim owned row") // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        .expect("owned row"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    insert_pending(&pool, &payload("ch-cancel-other", "msg-other"), 1, None)
        .await
        .expect("insert other row"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    let other = claim_pending_for_target(&pool, "worker-1", "claude", "owner-other")
        .await
        .expect("claim other row") // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        .expect("other row"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    assert!(
        !return_claimed_to_pending(&pool, owned.id, "owner-wrong")
            .await
            .expect("wrong owner is a no-op"), // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        "a different worker must not release this claim"
    );
    assert!(
        return_claimed_to_pending(&pool, owned.id, "owner-cancelled")
            .await
            .expect("release owned claim"), // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        "the cancelling worker must return its exact row to pending"
    );

    let released: (String, Option<String>, bool, i32, Option<String>, bool) = sqlx::query_as(
        "SELECT status, claim_owner, claimed_at IS NULL, retry_count, last_error,
                    completed_at IS NULL
             FROM intake_outbox WHERE id = $1",
    )
    .bind(owned.id)
    .fetch_one(&pool)
    .await
    .expect("read released row"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    assert_eq!(released.0, "pending");
    assert_eq!(released.1, None);
    assert!(released.2, "claimed_at must be cleared");
    assert_eq!(released.3, 0, "restart cancellation is not a retry");
    assert_eq!(released.4, None, "restart cancellation is not an error");
    assert!(released.5, "restart cancellation is not completion");

    let other_state: (String, Option<String>) =
        sqlx::query_as("SELECT status, claim_owner FROM intake_outbox WHERE id = $1")
            .bind(other.id)
            .fetch_one(&pool)
            .await
            .expect("read other row"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    assert_eq!(other_state.0, "claimed", "another row must not be reset");
    assert_eq!(other_state.1.as_deref(), Some("owner-other"));

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_5057_pr1_capability_loss_rotates_source_then_next_tick_progresses() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id,status,labels,capabilities,last_heartbeat_at)
         VALUES ('worker-shared','online','[\"unreal\"]',$1,NOW())",
    )
    .bind(json!({
        "intake_worker": {
            "enabled": true,
            "providers": ["claude", "codex"]
        }
    }))
    .execute(&pool)
    .await
    .expect("seed initially capable worker"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    let rotated_id = insert_pending(&pool, &payload("ch-rotate", "msg-rotate"), 1, None)
        .await
        .expect("seed family whose capability disappears"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    sqlx::query(
        "UPDATE intake_outbox
            SET status='failed_pre_accept', admission_kind='local', last_error='preserve-me',
                updated_at=NOW()-INTERVAL '2 hours'
          WHERE id=$1",
    )
    .bind(rotated_id)
    .execute(&pool)
    .await
    .expect("fail family whose capability disappears"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    let mut later = payload("ch-later", "msg-later");
    later.provider = "codex".to_string();
    let later_id = insert_pending(&pool, &later, 1, None)
        .await
        .expect("seed later capable family"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    sqlx::query(
        "UPDATE intake_outbox
            SET status='failed_pre_accept', admission_kind='local', last_error='later',
                updated_at=NOW()-INTERVAL '1 hour'
          WHERE id=$1",
    )
    .bind(later_id)
    .execute(&pool)
    .await
    .expect("fail later capable family"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    let before: (String, Option<String>, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("SELECT status,last_error,updated_at FROM intake_outbox WHERE id=$1")
            .bind(rotated_id)
            .fetch_one(&pool)
            .await
            .expect("read source before capability race"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    let mut capability_update = pool.begin().await.expect("begin capability update"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    let capability_update_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *capability_update)
        .await
        .expect("read capability update backend pid"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    sqlx::query(
        "UPDATE worker_nodes
            SET capabilities=$1, last_heartbeat_at=NOW()
          WHERE instance_id='worker-shared'",
    )
    .bind(json!({"intake_worker":{"enabled":true,"providers":["codex"]}}))
    .execute(&mut *capability_update)
    .await
    .expect("remove claude capability without committing"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module

    let sweep_pool = pool.clone();
    let sweep =
        tokio::spawn(async move { sweep_failed_pre_accept_once(&sweep_pool, 5, 60, None).await });
    let wait_for_worker_lock = async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1 FROM pg_stat_activity
                     WHERE $1 = ANY(pg_blocking_pids(pid))
                 )",
            )
            .bind(capability_update_pid)
            .fetch_one(&pool)
            .await
            .expect("observe sweep waiting on capability update"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    if tokio::time::timeout(std::time::Duration::from_secs(10), wait_for_worker_lock)
        .await
        .is_err()
    {
        capability_update
            .rollback()
            .await
            .expect("release worker after missing lock wait"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        let sweep_result = sweep.await.expect("join sweep after missing lock wait"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        panic!("sweep never waited for capability update; result={sweep_result:?}"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    }
    capability_update
        .commit()
        .await
        .expect("publish capability loss"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    assert_eq!(
        sweep
            .await
            .expect("join capability-race sweep") // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
            .expect("sweep"), // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
        FailedPreAcceptSweepOutcome::NoCapableTarget {
            source_id: rotated_id
        }
    );
    let after: (String, Option<String>, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("SELECT status,last_error,updated_at FROM intake_outbox WHERE id=$1")
            .bind(rotated_id)
            .fetch_one(&pool)
            .await
            .expect("read rotated source"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    assert_eq!(after.0, before.0, "terminal status must be preserved");
    assert_eq!(after.1, before.1, "failure detail must be preserved");
    assert!(
        after.2 > before.2,
        "fairness rotation must advance updated_at"
    );

    let next = sweep_failed_pre_accept_once(&pool, 5, 60, None)
        .await
        .expect("run next sweep tick"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] postgres module
    assert!(
        matches!(next, FailedPreAcceptSweepOutcome::Retried { source_id, .. } if source_id == later_id),
        "next tick must progress the later capable family, got {next:?}"
    );

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_5057_pr1_leader_maintenance_inputs_route_to_current_owner() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id,status,labels,capabilities,last_heartbeat_at)
         VALUES ('stale-worker','online','[\"unreal\"]',$1,NOW()-INTERVAL '30 seconds'),
                ('fresh-owner','online','[\"unreal\"]',$1,NOW()-INTERVAL '2 seconds')",
    )
    .bind(json!({"intake_worker":{"enabled":true,"providers":["claude"]}}))
    .execute(&pool)
    .await
    .expect("seed maintenance workers"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    let observed = insert_pending(&pool, &payload("ch-observe", "msg-observe"), 1, None)
        .await
        .expect("production insert"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "legacy-worker")
        .await
        .expect("legacy claim") // agentdesk-audit: allow-unwrap — PG production-entry regression
        .expect("claim row"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    assert!(
        mark_failed_pre_accept(&pool, claimed.id, "legacy-worker", "retryable")
            .await
            .expect("fail pre-accept") // agentdesk-audit: allow-unwrap — PG production-entry regression
    );
    assert_eq!(
        crate::services::cluster::node_registry::run_leader_intake_retry_maintenance_once(
            &pool,
            "leader-1",
            10,
            5,
            || None
        )
        .await
        .expect("observe maintenance"), // agentdesk-audit: allow-unwrap — GC-without-retry regression
        None
    );
    let observe: (String, String, i64) = sqlx::query_as("SELECT (SELECT status FROM worker_nodes WHERE instance_id='stale-worker'),status,(SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id=$1) FROM intake_outbox WHERE id=$1")
        .bind(observed).fetch_one(&pool).await.expect("observe state"); // agentdesk-audit: allow-unwrap — enforce gate regression
    assert_eq!(observe, ("offline".into(), "failed_pre_accept".into(), 0));
    insert_pending(&pool, &payload("ch-entry", "msg-entry"), 1, None)
        .await
        .expect("production insert"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "legacy-worker")
        .await
        .expect("legacy claim") // agentdesk-audit: allow-unwrap — PG production-entry regression
        .expect("claim row"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    assert!(
        mark_failed_pre_accept(&pool, claimed.id, "legacy-worker", "retryable")
            .await
            .expect("fail pre-accept") // agentdesk-audit: allow-unwrap — PG production-entry regression
    );
    let outcome =
        crate::services::cluster::node_registry::run_leader_intake_retry_maintenance_once(
            &pool,
            "leader-1",
            10,
            5,
            || Some((5, 300)),
        )
        .await
        .expect("maintenance") // agentdesk-audit: allow-unwrap — PG production-entry regression
        .unwrap(); // agentdesk-audit: allow-unwrap — PG production-entry regression
    sqlx::query("INSERT INTO intake_session_owners (provider,raw_channel_id,owner_instance_id,generation,status) VALUES ('claude','ch-entry','fresh-owner',3,'active')")
        .execute(&pool).await.expect("seed active owner"); // agentdesk-audit: allow-unwrap — owner-transfer regression

    let FailedPreAcceptSweepOutcome::Retried { new_id, .. } = outcome else {
        panic!("retry required") // agentdesk-audit: allow-unwrap — PG production-entry regression
    };
    let child: (String, String, Option<String>, Option<i64>) = sqlx::query_as("SELECT target_instance_id,admission_kind,owner_instance_id,owner_generation FROM intake_outbox WHERE id=$1")
        .bind(new_id).fetch_one(&pool).await.expect("read child"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    assert_eq!(child.0, "fresh-owner");
    assert_eq!(
        (child.1, child.2, child.3),
        ("forwarded".into(), None, None)
    );
    assert!(
        claim_pending_for_target(&pool, "fresh-owner", "claude", "legacy-child")
            .await
            .expect("claim retry child") // agentdesk-audit: allow-unwrap — production worker compatibility
            .is_some()
    );
    let stale: String =
        sqlx::query_scalar("SELECT status FROM worker_nodes WHERE instance_id='stale-worker'")
            .fetch_one(&pool)
            .await
            .expect("read stale"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    assert_eq!(stale, "offline");
    sqlx::query("UPDATE intake_outbox SET status='done' WHERE id=$1")
        .bind(new_id)
        .execute(&pool)
        .await
        .expect("close child"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    let race_id = insert_pending(&pool, &payload("ch-entry", "msg-race"), 1, None)
        .await
        .expect("race source"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    sqlx::query("UPDATE intake_outbox SET status='failed_pre_accept',admission_kind='forwarded',owner_instance_id='fresh-owner',owner_generation=NULL,completed_at=NOW() WHERE id=$1").bind(race_id).execute(&pool).await.expect("partial stamp"); // agentdesk-audit: allow-unwrap — malformed owner regression
    assert_eq!(
        sweep_failed_pre_accept_once(&pool, 5, 5, Some(300))
            .await
            .expect("partial sweep"), // agentdesk-audit: allow-unwrap — malformed owner regression
        FailedPreAcceptSweepOutcome::NoCapableTarget { source_id: race_id }
    );
    sqlx::query("UPDATE intake_outbox SET owner_generation=3 WHERE id=$1")
        .bind(race_id)
        .execute(&pool)
        .await
        .expect("complete stamp"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    let identity = crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity::new(
        "claude", "ch-entry",
    );
    let mut transfer = pool.begin().await.expect("begin transfer"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(identity.advisory_key())
        .execute(&mut *transfer)
        .await
        .expect("lock transfer"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    crate::services::cluster::intake_router_hook::owner_record::transfer_owner_in_tx(
        &mut transfer,
        &identity,
        "fresh-owner",
        3,
        "stale-worker",
    )
    .await
    .expect("transfer"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    assert_eq!(
        owner_fence_pg_tests::sweep_during_transfer(&pool, transfer).await,
        FailedPreAcceptSweepOutcome::NoCapableTarget { source_id: race_id }
    ); // agentdesk-audit: allow-unwrap — owner-transfer regression
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id=$1"
        )
        .bind(race_id)
        .fetch_one(&pool)
        .await
        .expect("children"), // agentdesk-audit: allow-unwrap — owner-transfer regression
        0
    ); // agentdesk-audit: allow-unwrap — owner-transfer regression
    sqlx::query("UPDATE intake_outbox SET status='done' WHERE id=$1")
        .bind(race_id)
        .execute(&pool)
        .await
        .expect("close race"); // agentdesk-audit: allow-unwrap — owner-transfer regression
    let expired = insert_pending(&pool, &payload("ch-expired", "msg-expired"), 1, None)
        .await
        .expect("seed expired source"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    sqlx::query("UPDATE intake_outbox SET status='failed_pre_accept',admission_kind='local',completed_at=NOW()-INTERVAL '301 seconds' WHERE id=$1")
        .bind(expired).execute(&pool).await.expect("expire source"); // agentdesk-audit: allow-unwrap — PG production-entry regression
    assert_eq!(
        sweep_failed_pre_accept_once(&pool, 5, 5, Some(300))
            .await
            .expect("bounded sweep"), // agentdesk-audit: allow-unwrap — PG production-entry regression
        FailedPreAcceptSweepOutcome::Empty
    );
    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mark_accepted_returns_false_when_sweep_already_reset_the_claim() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    insert_pending(&pool, &payload("ch-race", "msg-race"), 1, None)
        .await
        .expect("insert");
    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "owner-fast")
        .await
        .expect("claim")
        .expect("row");

    sqlx::query(
        "UPDATE intake_outbox SET status='pending', claim_owner=NULL, claimed_at=NULL
         WHERE id = $1",
    )
    .bind(claimed.id)
    .execute(&pool)
    .await
    .expect("simulate sweep");

    let advanced = mark_accepted(&pool, claimed.id, "owner-fast")
        .await
        .expect("mark_accepted ok");
    assert!(
        !advanced,
        "lost claim must report Ok(false) so worker aborts"
    );

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn classify_insert_pending_error_distinguishes_the_two_unique_violations() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    let id = insert_pending(&pool, &payload("ch-classify", "msg-classify"), 1, None)
        .await
        .expect("first insert");
    sqlx::query("UPDATE intake_outbox SET status='done', completed_at=NOW() WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("terminate");

    let dup_err = insert_pending(&pool, &payload("ch-classify", "msg-classify"), 1, None)
        .await
        .expect_err("dup attempt_no must reject");
    assert_eq!(
        classify_insert_pending_error(&dup_err),
        Some(IntakeInsertConflict::DuplicateMessageAttempt)
    );

    let _open_id = insert_pending(&pool, &payload("ch-open", "msg-A"), 1, None)
        .await
        .expect("first open insert");
    let open_err = insert_pending(&pool, &payload("ch-open", "msg-B"), 1, None)
        .await
        .expect_err("second OPEN row must reject");
    assert_eq!(
        classify_insert_pending_error(&open_err),
        Some(IntakeInsertConflict::OpenRoutePerChannel)
    );

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_status_fails_row_decode_without_mutating_it_pg() -> Result<(), sqlx::Error> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    let pending_id = insert_pending(&pool, &payload("ch-p", "msg-p"), 1, None)
        .await
        .expect("insert pending");
    let unknown_fixture = async {
        sqlx::query("ALTER TABLE intake_outbox DROP CONSTRAINT intake_outbox_status_check")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE intake_outbox SET status = 'future_status' WHERE id = $1")
            .bind(pending_id)
            .execute(&pool)
            .await?;
        let unknown =
            sqlx::query_as::<_, IntakeOutboxRow>("SELECT * FROM intake_outbox WHERE id = $1")
                .bind(pending_id)
                .fetch_one(&pool)
                .await
                .expect_err("unknown strong-enum spelling must fail at row decode");
        let unchanged: (String, i64) = sqlx::query_as(
            "SELECT status, COUNT(*) OVER ()::BIGINT FROM intake_outbox WHERE channel_id = 'ch-p'",
        )
        .fetch_one(&pool)
        .await?;
        Ok::<_, sqlx::Error>((unknown, unchanged))
    }
    .await;
    pool.close().await;
    pg_db.drop().await;

    let (unknown, unchanged) = unknown_fixture?;
    assert!(
        matches!(
            unknown,
            sqlx::Error::ColumnDecode { ref index, .. }
                if index.trim_matches('"') == "status"
        ),
        "unknown spelling must surface as status ColumnDecode: {unknown:?}"
    );
    assert_eq!(unchanged, ("future_status".to_string(), 1));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_scopes_on_row_provider_not_agent_provider_for_paired_agent() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;

    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id, discord_channel_cc)
         VALUES ('agent-paired', 'Paired', 'codex', 'ch-cdx', 'ch-cc')",
    )
    .execute(&pool)
    .await
    .expect("seed paired agent"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module

    let mut cc_row = payload("ch-cc", "msg-cc");
    cc_row.agent_id = "agent-paired".to_string();
    cc_row.provider = "claude".to_string();
    insert_pending(&pool, &cc_row, 1, None)
        .await
        .expect("insert cc row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module

    let stolen = claim_pending_for_target(&pool, "worker-1", "codex", "owner-codex")
        .await
        .expect("codex claim ok"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    assert!(
        stolen.is_none(),
        "codex worker must not claim a row forwarded by the claude bot"
    );

    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "owner-claude")
        .await
        .expect("claude claim ok") // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        .expect("claude worker must claim its own row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    assert_eq!(claimed.channel_id, "ch-cc");
    assert_eq!(claimed.provider, "claude");
    assert_eq!(claimed.agent_id, "agent-paired");

    let mut cdx_row = payload("ch-cdx", "msg-cdx");
    cdx_row.agent_id.clone_from(&cc_row.agent_id);
    cdx_row.provider = "codex".to_string();
    let cdx = insert_pending(&pool, &cdx_row, 1, None)
        .await
        .expect("insert cdx row");
    assert!(
        claim_pending_for_target(&pool, "worker-1", "claude", "owner-claude")
            .await
            .expect("second claude claim")
            .is_none(),
        "the other provider's row is not eligible"
    );

    sqlx::query(
        "INSERT INTO worker_nodes (instance_id,status,labels,capabilities,last_heartbeat_at)
         VALUES ('worker-1','online',$1,$2,NOW())",
    )
    .bind(json!(["unreal"]))
    .bind(json!({"intake_worker":{"enabled":true,"providers":["claude"]}}))
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        mark_failed_pre_accept(&pool, claimed.id, "owner-claude", "retryable")
            .await
            .unwrap()
    );
    let FailedPreAcceptSweepOutcome::Retried { new_id: retry, .. } =
        sweep_failed_pre_accept_once(&pool, 4, 60, None)
            .await
            .unwrap()
    else {
        panic!("paired input should retry");
    };
    let codex_claimed = claim_pending_for_target(&pool, "worker-1", "codex", "owner-codex")
        .await
        .expect("codex claim")
        .expect("codex worker claims its own row");
    assert_eq!(
        (codex_claimed.id, codex_claimed.provider.as_str()),
        (cdx, "codex")
    );
    assert!(
        claim_pending_for_target(&pool, "worker-1", "codex", "owner-codex")
            .await
            .expect("second codex claim")
            .is_none(),
        "a paired agent's retry must not be reassigned to the default provider"
    );
    let retried = claim_pending_for_target(&pool, "worker-1", "claude", "owner-claude")
        .await
        .expect("retry claim")
        .expect("the forwarding provider still receives the retry");
    assert_eq!((retried.id, retried.provider.as_str()), (retry, "claude"));

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn new_input_routes_and_historical_home_stamps_stay_held_pg() -> Result<(), sqlx::Error> {
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterContext, IntakeRouterDecision, IntakeRoutingBasis, IntakeRoutingMode,
        try_route_intake,
    };

    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let root = tempfile::tempdir().expect("isolated configuration root");
    let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.path().join("missing-config"),
    );
    let mut config = crate::config::Config::default();
    config.data.dir = root.path().join("data");
    crate::config_live_reload::install(config);
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id,status,labels,capabilities,last_heartbeat_at)
        VALUES ('worker-1','online','[\"unreal\"]',$1,NOW())",
    )
    .bind(json!({"intake_worker":{"enabled":true,"providers":["claude"]}}))
    .execute(&pool)
    .await?;

    for (index, held) in [vec![], vec!["unrelated".into()]].into_iter().enumerate() {
        let channel = (4_380_701 + index).to_string();
        let p = payload(&channel, "new-message");
        sqlx::query("UPDATE agents SET discord_channel_id=$1 WHERE id='agent-x'")
            .bind(&channel)
            .execute(&pool)
            .await?;
        let ctx = IntakeRouterContext {
            mode: IntakeRoutingMode::Enforce,
            leader_instance_id: &p.forwarded_by_instance_id,
            provider: &p.provider,
            channel_id: &channel,
            policy_channel_id: &channel,
            user_msg_id: &p.user_msg_id,
            replay_source_message_ids: None,
            verified_human: false,
            request_owner_id: &p.request_owner_id,
            request_owner_name: p.request_owner_name.as_deref(),
            user_text: &p.user_text,
            reply_context: p.reply_context.as_deref(),
            has_reply_boundary: p.has_reply_boundary,
            dm_hint: p.dm_hint,
            turn_kind: &p.turn_kind,
            merge_consecutive: p.merge_consecutive,
            reply_to_user_message: p.reply_to_user_message,
            defer_watcher_resume: p.defer_watcher_resume,
            wait_for_completion: p.wait_for_completion,
            preserve_on_cancel: p.preserve_on_cancel,
            node_override_instance_id: Some("worker-1"),
            has_nonportable_uploads: false,
            attachment_refs: &[],
            attempt_no: 1,
        };
        let decision = try_route_intake(&pool, &ctx).await;
        let id = match decision {
            IntakeRouterDecision::Forwarded {
                target_instance_id,
                outbox_id,
                basis: IntakeRoutingBasis::NodeOverride,
            } if target_instance_id == "worker-1" => outbox_id,
            other => {
                panic!("expected /node routing: {other:?}")
            }
        };
        let epoch: Option<i64> =
            sqlx::query_scalar("SELECT home_epoch FROM intake_outbox WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(epoch, None, "new routing never stamps a home epoch");
        let row = claim_pending_for_target_except(&pool, "worker-1", "claude", "o", &held)
            .await?
            .expect("new input without an epoch must be claimable");
        assert_eq!(row.id, id);
        assert!(return_claimed_to_pending(&pool, id, "o").await?);
        let mut tx = pool.begin().await?;
        assert!(
            confirm_claim(&mut tx, id, "o").await?.is_some(),
            "confirm accepts input without an epoch"
        );
        tx.rollback().await?;
        sqlx::query("UPDATE intake_outbox SET home_epoch=900001 WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await?;
        assert!(
            claim_pending_for_target_except(&pool, "worker-1", "claude", "o", &held)
                .await?
                .is_none(),
            "historical stamp stays held at candidate SELECT"
        );
        let mut tx = pool.begin().await?;
        assert!(
            confirm_claim(&mut tx, id, "o").await?.is_none(),
            "historical stamp stays held at confirm UPDATE"
        );
        tx.rollback().await?;
        sqlx::query("UPDATE intake_outbox SET status='claimed',claim_owner='o',claimed_at=NOW() WHERE id=$1")
            .bind(id).execute(&pool).await?;
        assert!(
            !mark_accepted(&pool, id, "o").await?,
            "historical stamp stays held before accept"
        );
        sqlx::query(
            "UPDATE intake_outbox SET status='failed_pre_accept',completed_at=NOW() WHERE id=$1",
        )
        .bind(id)
        .execute(&pool)
        .await?;
        assert_eq!(
            sweep_failed_pre_accept_once(&pool, 5, 300, None).await?,
            FailedPreAcceptSweepOutcome::Empty,
            "historical stamp never becomes an automatic retry"
        );
        let stored: (Option<i64>, i64) = sqlx::query_as(
            "SELECT home_epoch,(SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id=$1) FROM intake_outbox WHERE id=$1")
            .bind(id).fetch_one(&pool).await?;
        assert_eq!(
            stored,
            (Some(900001), 0),
            "old stamp and lack of children remain intact"
        );
    }
    pool.close().await;
    fixture.drop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leader_maintenance_recovers_a_dead_claim_that_runs_once_pg() {
    use crate::services::cluster::node_registry::run_leader_intake_retry_maintenance_once;
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;
    let unstamped = insert_pending(&pool, &payload("7651001", "7651101"), 1, None)
        .await
        .unwrap();
    let stamped = owner_fence_pg_tests::seed(&pool, "7651002", "pending", true).await;
    for (id, node) in [(unstamped, "worker-1"), (stamped, "fence-worker")] {
        let dead = claim_pending_for_target(&pool, node, "claude", "dead-worker")
            .await
            .unwrap()
            .expect("first claim");
        assert_eq!(dead.id, id);
        let maintain = || {
            run_leader_intake_retry_maintenance_once(&pool, "leader-1", 60, 60, || Some((5, 300)))
        };
        maintain().await.unwrap();
        assert_eq!(
            owner_fence_pg_tests::snapshot(&pool, id).await["status"],
            "claimed",
            "a fresh claim keeps its worker"
        );
        sqlx::query(
            "UPDATE intake_outbox SET claimed_at = NOW() - INTERVAL '61 seconds' WHERE id = $1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        maintain().await.unwrap();
        let successor = claim_pending_for_target(&pool, node, "claude", "next-worker")
            .await
            .unwrap()
            .expect("the recovered input is claimable again");
        assert_eq!(successor.id, id);
        assert!(!mark_accepted(&pool, id, "dead-worker").await.unwrap());
        assert!(
            !return_claimed_to_pending(&pool, id, "dead-worker")
                .await
                .unwrap()
        );
        assert!(mark_accepted(&pool, id, "next-worker").await.unwrap());
        assert!(mark_spawned(&pool, id, "next-worker").await.unwrap());
        assert!(!mark_spawned(&pool, id, "dead-worker").await.unwrap());
        assert!(mark_done(&pool, id, "next-worker").await.unwrap());
    }
    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exhausted_forward_asks_for_one_resend_and_never_retries_pg() {
    use crate::services::cluster::node_registry::run_leader_intake_retry_maintenance_once;
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;
    let notices = |channel: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM message_outbox WHERE target = $1")
                .bind(format!("channel:{channel}"))
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let delivered = [crate::db::turns::discord_delivery_origin(
        7_651_016, 7_651_016,
    )];
    crate::db::turns::record_turn_receipt(
        &pool,
        &crate::db::turns::TurnReceipt {
            turn_id: "discord:7651016:7651999",
            channel_id: "7651016",
            agent_id: None,
            provider: "claude",
            session_key: None,
            started_at: None,
            consumed_origin_ids: &delivered,
            outcome: crate::db::turns::TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    let enforce = Some((5_u32, 300_u64));
    let mut sent = Vec::new();
    for (channel, attempt, age_secs, retry) in [
        ("7651014", 1, 0, None),
        ("7651011", 1, 0, enforce),
        ("7651012", 5, 0, enforce),
        ("7651013", 1, 301, enforce),
        ("7651015", 1, 90_000, enforce),
        ("7651016", 5, 0, enforce),
    ] {
        let id = insert_pending(&pool, &payload(channel, channel), attempt, None)
            .await
            .unwrap();
        claim_pending_for_target(&pool, "worker-1", "claude", "refusing-worker")
            .await
            .unwrap()
            .expect("claim");
        assert!(
            mark_failed_pre_accept(&pool, id, "refusing-worker", "runtime ownership")
                .await
                .unwrap()
        );
        sqlx::query(
            "UPDATE intake_outbox SET completed_at = NOW() - ($2::BIGINT * INTERVAL '1 second')
              WHERE id = $1",
        )
        .bind(id)
        .bind(age_secs)
        .execute(&pool)
        .await
        .unwrap();
        for _ in 0..3 {
            run_leader_intake_retry_maintenance_once(&pool, "leader-1", 60, 60, || retry)
                .await
                .unwrap();
        }
        sent.push((channel, notices(channel).await));
    }
    assert_eq!(
        sent,
        [
            ("7651014", 1),
            ("7651011", 0),
            ("7651012", 1),
            ("7651013", 1),
            ("7651015", 1),
            ("7651016", 0),
        ],
        "one notice per exhausted input, none for one a merged turn delivered"
    );
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id,status,labels,capabilities,last_heartbeat_at)
         VALUES ('late-worker','online','[\"unreal\"]',$1,NOW())",
    )
    .bind(json!({"intake_worker":{"enabled":true,"providers":["claude"]}}))
    .execute(&pool)
    .await
    .unwrap();
    for _ in 0..5 {
        run_leader_intake_retry_maintenance_once(&pool, "leader-1", 60, 60, || Some((9, 3_600)))
            .await
            .unwrap();
    }
    let retried: Vec<String> = sqlx::query_scalar(
        "SELECT channel_id FROM intake_outbox WHERE parent_outbox_id IS NOT NULL",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(retried, ["7651011"], "a resend request ends the retries");
    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_handed_over_message_gets_the_next_attempt_on_another_computer_pg()
-> Result<(), sqlx::Error> {
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, custody, snapshot,
    };
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterContext, IntakeRouterDecision, IntakeRoutingBasis, IntakeRoutingMode,
        try_route_intake,
    };

    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.path().join("missing-config"),
    );
    let mut config = crate::config::Config::default();
    config.data.dir = root.path().join("data");
    crate::config_live_reload::install(config);

    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;
    let ch1 = "1512551501";
    let msg1 = "1512551502";
    sqlx::query("UPDATE agents SET discord_channel_id = $1 WHERE id = 'agent-x'")
        .bind(ch1)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, role, effective_role, labels, capabilities, last_heartbeat_at, started_at, updated_at)
         VALUES ('node-c', 'online', 'worker', 'worker', '[]'::JSONB, $1, NOW(), NOW(), NOW())",
    )
    .bind(json!({"intake_worker":{"enabled":true,"providers":["claude","codex"]}}))
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
         VALUES ('node-c-codex', 'codex', $1, 'node-c', 'idle', NOW()),
                ('node-c-claude', 'claude', $1, 'node-c', 'idle', NOW())",
    )
    .bind(ch1)
    .execute(&pool)
    .await?;

    let mut first = payload(ch1, msg1);
    first.forwarded_by_instance_id = "node-a".into();
    first.target_instance_id = "node-b".into();
    first.provider = "claude".into();
    first.required_labels = json!([]);
    let row1 = insert_pending(&pool, &first, 1, None).await?;

    assert_eq!(
        handed_over_attempt(&pool, ch1, msg1, "codex", "node-b").await?,
        Some(HandoverAttempt {
            attempt_no: 2,
            open: true,
        })
    );
    assert_eq!(
        handed_over_attempt(&pool, ch1, msg1, "claude", "node-b").await?,
        None
    );
    assert_eq!(
        handed_over_attempt(&pool, ch1, msg1, "codex", "node-a").await?,
        None
    );

    let claimed = claim_pending_for_target(&pool, "node-b", "claude", "node-b:claude")
        .await?
        .expect("first row claimed on node-b");
    assert_eq!(claimed.id, row1);
    assert!(mark_accepted(&pool, row1, "node-b:claude").await?);
    assert!(mark_spawned(&pool, row1, "node-b:claude").await?);
    assert!(mark_done(&pool, row1, "node-b:claude").await?);

    let handover = handed_over_attempt(&pool, ch1, msg1, "codex", "node-b")
        .await?
        .expect("closed handover attempt");
    assert_eq!(
        handover,
        HandoverAttempt {
            attempt_no: 2,
            open: false,
        }
    );

    let make_ctx = |provider: &'static str, attempt_no: i32| IntakeRouterContext {
        mode: IntakeRoutingMode::Enforce,
        leader_instance_id: "node-b",
        provider,
        channel_id: ch1,
        policy_channel_id: ch1,
        user_msg_id: msg1,
        replay_source_message_ids: None,
        verified_human: true,
        request_owner_id: "100",
        request_owner_name: Some("Tester"),
        user_text: "hello world",
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "foreground",
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        node_override_instance_id: None,
        has_nonportable_uploads: false,
        attachment_refs: &[],
        attempt_no,
    };

    assert!(matches!(
        try_route_intake(&pool, &make_ctx("codex", 1)).await,
        IntakeRouterDecision::SkippedDuplicate { .. }
    ));

    let row2 = match try_route_intake(&pool, &make_ctx("codex", handover.attempt_no)).await {
        IntakeRouterDecision::Forwarded {
            target_instance_id,
            outbox_id,
            basis: IntakeRoutingBasis::LiveForeignOwner,
        } if target_instance_id == "node-c" => outbox_id,
        other => panic!("expected attempt 2 forward to node-c: {other:?}"),
    };
    let row2_meta: (String, String, i32) = sqlx::query_as(
        "SELECT provider, target_instance_id, attempt_no FROM intake_outbox WHERE id = $1",
    )
    .bind(row2)
    .fetch_one(&pool)
    .await?;
    assert_eq!(row2_meta, ("codex".into(), "node-c".into(), 2));
    assert!(
        claim_pending_for_target(&pool, "node-c", "claude", "node-c:claude")
            .await?
            .is_none()
    );
    let node_c = claim_pending_for_target(&pool, "node-c", "codex", "node-c:codex")
        .await?
        .expect("node-c codex worker claims attempt 2");
    assert_eq!(node_c.id, row2);
    assert!(mark_accepted(&pool, row2, "node-c:codex").await?);
    assert!(mark_spawned(&pool, row2, "node-c:codex").await?);
    assert!(mark_done(&pool, row2, "node-c:codex").await?);

    assert_eq!(
        handed_over_attempt(&pool, ch1, msg1, "codex", "node-b").await?,
        None
    );
    for duplicate_provider in ["claude", "codex"] {
        for attempt in [1, 2] {
            let decision = try_route_intake(&pool, &make_ctx(duplicate_provider, attempt)).await;
            assert!(
                matches!(decision, IntakeRouterDecision::SkippedDuplicate { .. }),
                "{duplicate_provider} must skip duplicate attempt {attempt}, got {decision:?}"
            );
        }
    }
    let total_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM intake_outbox
          WHERE channel_id = $1 AND user_msg_id = $2 AND NOT replay_only",
    )
    .bind(ch1)
    .bind(msg1)
    .fetch_one(&pool)
    .await?;
    assert_eq!(total_rows, 2);

    pool.close().await;
    fixture.drop().await;

    let ch2 = "1512551601";
    let msg2 = "1512551602";
    let custody_fixture = snapshot::tests::Fixture::new(ch2).await;
    let mut a_staged = payload(ch2, msg2);
    a_staged.agent_id = "custody-agent".into();
    a_staged.provider = "claude".into();
    a_staged.forwarded_by_instance_id = "mac-c".into();
    a_staged.target_instance_id = "mac-b".into();
    a_staged.required_labels = json!([]);
    let staged_row1 = custody::stage(
        &custody_fixture.pool,
        custody::StageRequest {
            payload: &a_staged,
            home_revision: 0,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await?;
    assert!(staged_row1 > 0);

    let staged_handover = handed_over_attempt(&custody_fixture.pool, ch2, msg2, "codex", "mac-b")
        .await?
        .expect("receipted handover attempt");
    assert_eq!(
        staged_handover,
        HandoverAttempt {
            attempt_no: 2,
            open: false,
        }
    );
    assert_eq!(
        handed_over_attempt(&custody_fixture.pool, ch2, msg2, "claude", "mac-b").await?,
        None
    );

    let mut b_staged = payload(ch2, msg2);
    b_staged.agent_id = "custody-agent".into();
    b_staged.provider = "codex".into();
    b_staged.forwarded_by_instance_id = "mac-b".into();
    b_staged.target_instance_id = "mac-a".into();
    b_staged.required_labels = json!([]);
    let observed_b = custody_fixture
        .observe(
            &OwnerIdentity::new("codex", ch2),
            &custody_fixture.context(),
        )
        .await;

    assert!(matches!(
        custody::stage_with_plan(&custody_fixture.pool, &b_staged, &observed_b, 1).await,
        Err(sqlx::Error::Protocol(_))
    ));
    let retained: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM intake_outbox
          WHERE channel_id = $1 AND user_msg_id = $2 AND NOT replay_only",
    )
    .bind(ch2)
    .bind(msg2)
    .fetch_all(&custody_fixture.pool)
    .await?;
    assert_eq!(retained, [staged_row1]);

    let (staged_row2, plan) = custody::stage_with_plan(
        &custody_fixture.pool,
        &b_staged,
        &observed_b,
        staged_handover.attempt_no,
    )
    .await?;
    assert!(plan.is_some());
    let staged_meta: (String, String, i32, Option<String>) = sqlx::query_as(
        "SELECT provider, target_instance_id, attempt_no, routing_state
           FROM intake_outbox WHERE id = $1",
    )
    .bind(staged_row2)
    .fetch_one(&custody_fixture.pool)
    .await?;
    assert_eq!(
        staged_meta,
        ("codex".into(), "mac-a".into(), 2, Some("held".into()))
    );
    let (duplicate, _) = custody::stage_with_plan(
        &custody_fixture.pool,
        &b_staged,
        &observed_b,
        staged_handover.attempt_no,
    )
    .await?;
    assert_eq!(duplicate, staged_row2);
    assert_eq!(
        handed_over_attempt(&custody_fixture.pool, ch2, msg2, "codex", "mac-b").await?,
        None
    );

    custody_fixture.pool.close().await;
    custody_fixture.db.drop().await;
    Ok(())
}
