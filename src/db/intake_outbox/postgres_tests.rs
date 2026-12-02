use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::intake_outbox_force_fail::{ForceFailError, force_fail_and_retry_as_new};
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

/// Idempotently seed `agent-x` with provider='claude' so the
/// `claim_pending_for_target` provider-JOIN finds a match. Phase 5
/// codex P0 #1: all helper tests that exercise the claim path call
/// this once near the top.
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
async fn mark_accepted_rejects_wrong_claim_owner() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    insert_pending(&pool, &payload("ch-owner", "msg-owner"), 1, None)
        .await
        .expect("insert");
    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "owner-A")
        .await
        .expect("claim")
        .expect("row");

    // Wrong owner — must be a no-op AND `Ok(false)`.
    let advanced = mark_accepted(&pool, claimed.id, "owner-WRONG")
        .await
        .expect("mark_accepted ok (no-op for wrong owner)");
    assert!(!advanced, "wrong owner must NOT advance state");
    let status: String = sqlx::query_scalar("SELECT status FROM intake_outbox WHERE id = $1")
        .bind(claimed.id)
        .fetch_one(&pool)
        .await
        .expect("read status");
    assert_eq!(status, "claimed", "wrong owner must NOT advance state");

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

    // Hold an uncommitted worker snapshot update. The sweep's first statement
    // sees the prior capable version, then its FOR SHARE re-check waits here.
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
    let sweep = tokio::spawn(async move {
        sweep_failed_pre_accept_once(&sweep_pool, "leader-1", 5, 60, None).await
    });
    // The old FOR UPDATE NOWAIT probe could lock rotated_id, making the sweep's
    // FOR UPDATE ... SKIP LOCKED pick later_id. Observe the held worker row instead.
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

    let next = sweep_failed_pre_accept_once(&pool, "leader-1", 5, 60, None)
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
async fn sweep_stale_pre_accept_claims_resets_only_stale_rows() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    // Insert + claim one row, then push claimed_at backwards to simulate
    // staleness. A SECOND row is claimed fresh and must NOT be reset.
    insert_pending(&pool, &payload("ch-stale", "msg-stale"), 1, None)
        .await
        .expect("insert stale");
    let stale = claim_pending_for_target(&pool, "worker-1", "claude", "owner-died")
        .await
        .expect("claim stale")
        .expect("row stale");
    sqlx::query(
        "UPDATE intake_outbox SET claimed_at = NOW() - INTERVAL '300 seconds' WHERE id = $1",
    )
    .bind(stale.id)
    .execute(&pool)
    .await
    .expect("backdate claimed_at");

    insert_pending(&pool, &payload("ch-fresh", "msg-fresh"), 1, None)
        .await
        .expect("insert fresh");
    let fresh = claim_pending_for_target(&pool, "worker-1", "claude", "owner-alive")
        .await
        .expect("claim fresh")
        .expect("row fresh");

    let reset = sweep_stale_pre_accept_claims(&pool, 60)
        .await
        .expect("sweep");
    assert_eq!(reset, 1, "only the stale row should reset");

    let stale_status: String = sqlx::query_scalar("SELECT status FROM intake_outbox WHERE id = $1")
        .bind(stale.id)
        .fetch_one(&pool)
        .await
        .expect("read stale");
    assert_eq!(stale_status, "pending");

    let fresh_status: String = sqlx::query_scalar("SELECT status FROM intake_outbox WHERE id = $1")
        .bind(fresh.id)
        .fetch_one(&pool)
        .await
        .expect("read fresh");
    assert_eq!(fresh_status, "claimed", "fresh claim must not reset");

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn force_fail_and_retry_as_new_refuses_done_row_to_prevent_double_emit() {
    // Codex Phase 5 P0 #2: a worker `mark_done` racing with the
    // operator CLI could otherwise rewrite a completed row into
    // `failed_post_accept` and trigger a re-execution that
    // double-emits a Discord turn. The helper MUST refuse `done`.
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    seed_default_test_agent(&pool).await;

    insert_pending(&pool, &payload("ch-done", "msg-done"), 1, None)
        .await
        .expect("insert");
    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "owner-1")
        .await
        .expect("claim")
        .expect("row");
    mark_accepted(&pool, claimed.id, "owner-1")
        .await
        .expect("accept");
    mark_spawned(&pool, claimed.id, "owner-1")
        .await
        .expect("spawn");
    mark_done(&pool, claimed.id, "owner-1").await.expect("done");

    let err = force_fail_and_retry_as_new(&pool, claimed.id, "operator: bad timing")
        .await
        .expect_err("done row must be refused");
    match err {
        ForceFailError::DisallowedStatus { id, status } => {
            assert_eq!(id, claimed.id);
            assert_eq!(status, "done");
        }
        other => panic!("expected DisallowedStatus, got {other:?}"),
    }

    // Family did NOT grow — the rejection is total.
    let family_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM intake_outbox
         WHERE channel_id = 'ch-done' AND user_msg_id = 'msg-done'",
    )
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(family_count, 1, "rejection must not insert a child");

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_scopes_on_row_provider_not_agent_provider_for_paired_agent() {
    // #4349 regression. A cc/cdx paired agent has ONE `agents.provider`
    // but TWO bots. `project-agentdesk` is stored with provider='codex'
    // while its `discord_channel_cc` is served by the claude bot.
    //
    // Claiming on `agents.provider` handed the claude bot's row to the
    // codex worker, which then ran the turn with the codex token — a
    // Codex reply in a Claude channel. Claim must key on the provider
    // that actually forwarded the row.
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;

    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id, discord_channel_cc)
         VALUES ('agent-paired', 'Paired', 'codex', 'ch-cdx', 'ch-cc')",
    )
    .execute(&pool)
    .await
    .expect("seed paired agent"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module

    // The claude bot forwards a message from the agent's cc channel.
    let mut cc_row = payload("ch-cc", "msg-cc");
    cc_row.agent_id = "agent-paired".to_string();
    cc_row.provider = "claude".to_string();
    insert_pending(&pool, &cc_row, 1, None)
        .await
        .expect("insert cc row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module

    // The codex worker shares `target_instance_id`. It must NOT claim
    // this row even though `agents.provider = 'codex'` matches it.
    let stolen = claim_pending_for_target(&pool, "worker-1", "codex", "owner-codex")
        .await
        .expect("codex claim ok"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    assert!(
        stolen.is_none(),
        "codex worker must not claim a row forwarded by the claude bot"
    );

    // The claude worker claims it, despite `agents.provider = 'codex'`.
    let claimed = claim_pending_for_target(&pool, "worker-1", "claude", "owner-claude")
        .await
        .expect("claude claim ok") // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
        .expect("claude worker must claim its own row"); // agentdesk-audit: allow-unwrap — test helper/assert in #[cfg(test)] module
    assert_eq!(claimed.channel_id, "ch-cc");
    assert_eq!(claimed.provider, "claude");
    assert_eq!(claimed.agent_id, "agent-paired");

    pool.close().await;
    pg_db.drop().await;
}

/// #5320: no retention reader yet. Migration 0115 offers sweep ordering
/// bounded by failed_pre_accept rows. Pin both indexes' ordered keys and
/// predicates in the real catalog, without claiming a forced planner choice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn intake_outbox_terminal_retention_index_catalog_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;

    for (index, expected_predicate) in [
        (
            "idx_intake_outbox_terminal_retention",
            "(status = ANY (ARRAY['done'::text, 'unknown'::text, 'failed_pre_accept'::text, 'failed_post_accept'::text]))",
        ),
        (
            "idx_intake_outbox_failed_pre_accept_sweep_order",
            "(status = 'failed_pre_accept'::text)",
        ),
    ] {
        let (valid, key_atts, first_key, second_key, predicate): (
            bool,
            i16,
            String,
            String,
            String,
        ) = sqlx::query_as(
            "SELECT i.indisvalid, i.indnkeyatts,
                pg_get_indexdef(i.indexrelid, 1, true),
                pg_get_indexdef(i.indexrelid, 2, true),
                pg_get_expr(i.indpred, i.indrelid)
           FROM pg_index i
           JOIN pg_class c ON c.oid = i.indexrelid
           JOIN pg_class t ON t.oid = i.indrelid
           JOIN pg_namespace ns ON ns.oid = c.relnamespace
          WHERE ns.nspname = 'public' AND t.relname = 'intake_outbox'
            AND c.relname = $1",
        )
        .bind(index)
        .fetch_one(&pool)
        .await
        .expect("read #5320 index catalog contract"); // agentdesk-audit: allow-unwrap — test assertion in #[cfg(test)] module

        assert!(valid, "fresh migration must build a valid index");
        assert_eq!(key_atts, 2, "index must have exactly two key attributes");
        assert_eq!(first_key, "updated_at", "first key orders by update time");
        assert_eq!(second_key, "id", "second key breaks updated_at ties");
        assert_eq!(
            predicate, expected_predicate,
            "index {index} must retain its exact predicate"
        );
    }

    pool.close().await;
    pg_db.drop().await;
}

