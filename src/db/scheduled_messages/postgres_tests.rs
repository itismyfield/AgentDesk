use super::*;
use chrono::Duration;
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

type OptionalTimestamp = Option<DateTime<Utc>>;

async fn create_test_pool(
    prefix: &str,
    label: &str,
) -> (crate::db::dispatch_test_db::DispatchPostgresTestDb, PgPool) {
    let pg_db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(prefix, label).await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    (pg_db, pool)
}

async fn insert_due_message(pool: &PgPool, delivery_kind: &str) -> ScheduledMessageRow {
    let agent_id = if delivery_kind == KIND_AGENT {
        sqlx::query(
            "INSERT INTO agents (id, name, discord_channel_id)
             VALUES ('scheduled-test-agent', 'Scheduled Test Agent', '123456789')",
        )
        .execute(pool)
        .await
        .expect("seed scheduled-message agent");
        Some("scheduled-test-agent".to_string())
    } else {
        None
    };

    insert_scheduled_message_pg(
        pool,
        &NewScheduledMessage {
            image_attachment: None,
            content: "scheduled test message".to_string(),
            discord_mention_user_ids: Vec::new(),
            title: None,
            target_channel_id: (delivery_kind == KIND_PUSH).then(|| "123456789".to_string()),
            bot: "announce".to_string(),
            delivery_kind: delivery_kind.to_string(),
            agent_id,
            agent_instruction: None,
            on_agent_failure: "fail".to_string(),
            scheduled_at: Utc::now() - Duration::seconds(1),
            schedule: None,
            timezone: "UTC".to_string(),
            expires_at: None,
            source: "postgres_test".to_string(),
            created_by: Some("postgres_test".to_string()),
            dedupe_key: None,
            provider_targets: None,
            provider_target_summary: None,
            context_strategy: "fresh".to_string(),
            context_snapshot_id: None,
            on_context_failure: "fail".to_string(),
        },
    )
    .await
    .expect("insert due scheduled message")
}

async fn claim_one(pool: &PgPool, owner: &str, lease_secs: i64) -> ClaimedFire {
    let mut claims = claim_due_fires_pg(pool, owner, true, 10, lease_secs, Utc::now())
        .await
        .expect("claim due scheduled message");
    assert_eq!(claims.len(), 1, "exactly one definition should be due");
    claims.pop().expect("claimed fire")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_external_handoff_scrubs_targets_and_terminal_payload() {
    let (pg_db, pool) = create_test_pool(
        "agentdesk_smsg_external_handoff",
        "scheduled external handoff payload scrubbing",
    )
    .await;
    let message = insert_scheduled_message_pg(
        &pool,
        &NewScheduledMessage {
            image_attachment: None,
            content: "scheduled Kakao message".to_string(),
            discord_mention_user_ids: Vec::new(),
            title: None,
            target_channel_id: None,
            bot: "notify".to_string(),
            delivery_kind: KIND_PUSH.to_string(),
            agent_id: None,
            agent_instruction: None,
            on_agent_failure: "fail".to_string(),
            scheduled_at: Utc::now() - Duration::seconds(1),
            schedule: None,
            timezone: "UTC".to_string(),
            expires_at: None,
            source: "postgres_test".to_string(),
            created_by: Some("postgres_test".to_string()),
            dedupe_key: None,
            provider_targets: Some(json!({
                "kakao": {
                    "accountId": "default",
                    "friendUuids": ["private-friend-uuid"],
                    "sendToSelf": false
                }
            })),
            provider_target_summary: Some(json!({
                "kakao": {"enabled": true, "friendCount": 1}
            })),
            context_strategy: "fresh".to_string(),
            context_snapshot_id: None,
            on_context_failure: "fail".to_string(),
        },
    )
    .await
    .expect("insert provider-targeted scheduled message");
    let fire = claim_one(&pool, "external-handoff-worker", 60).await;
    let outbox_id = Uuid::new_v4();
    let mut tx = pool.begin().await.expect("begin external handoff");
    assert!(
        lock_active_delivery_tx(&mut tx, &message.id, &fire.delivery_id, &fire.claim_token,)
            .await
            .expect("lock active external delivery")
    );
    assert!(
        enqueue_external_delivery_tx(
            &mut tx,
            &NewExternalDelivery {
                id: outbox_id,
                scheduled_delivery_id: fire.delivery_id.clone(),
                provider: "kakao".to_string(),
                audience: "friends".to_string(),
                account_id: "default".to_string(),
                payload: json!({"private": "private-friend-uuid"}),
                requested_count: 1,
                deliver_before: Utc::now() + Duration::hours(1),
                created_at: Utc::now(),
            },
        )
        .await
        .expect("enqueue external delivery")
    );
    assert!(
        finish_locked_delivery_and_finalize_parent_tx(
            &mut tx,
            &fire.delivery_id,
            &fire.claim_token,
            DELIVERY_SENT,
            None,
            None,
            None,
            &message.id,
            true,
            STATUS_SENT,
            None,
        )
        .await
        .expect("finish external handoff")
    );
    tx.commit().await.expect("commit external handoff");

    let terminal = get_scheduled_message_pg(&pool, &message.id)
        .await
        .expect("load terminal definition")
        .expect("terminal definition exists");
    assert!(terminal.provider_targets.is_none());
    assert!(terminal.provider_target_summary.is_some());

    let claim = claim_external_deliveries_pg(&pool, "external-provider-worker", 10, 60, Utc::now())
        .await
        .expect("claim external delivery")
        .pop()
        .expect("external delivery is claimable");
    assert_eq!(claim.id, outbox_id);
    sqlx::query("UPDATE scheduled_external_delivery_outbox SET lease_expires_at=NOW()-INTERVAL '1 second' WHERE id=$1")
        .bind(claim.id).execute(&pool).await.unwrap();
    assert!(
        !mark_external_dispatch_started_pg(&pool, claim.id, claim.claim_token, 60)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE scheduled_external_delivery_outbox SET lease_expires_at=NOW()+INTERVAL '1 minute',created_at=NOW()-INTERVAL '1 minute',deliver_before=NOW()-INTERVAL '1 second' WHERE id=$1")
        .bind(claim.id).execute(&pool).await.unwrap();
    assert!(
        !mark_external_dispatch_started_pg(&pool, claim.id, claim.claim_token, 60)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE scheduled_external_delivery_outbox SET deliver_before=NOW()+INTERVAL '1 hour' WHERE id=$1")
        .bind(claim.id).execute(&pool).await.unwrap();
    assert!(
        mark_external_dispatch_started_pg(&pool, claim.id, claim.claim_token, 60)
            .await
            .expect("mark provider dispatch")
    );
    assert!(
        finish_external_delivery_pg(
            &pool,
            ExternalDeliveryFinish {
                id: claim.id,
                claim_token: claim.claim_token,
                status: "unknown",
                successful_count: None,
                failed_count: None,
                error_code: Some("delivery_result_unknown"),
            },
        )
        .await
        .expect("finish ambiguous external delivery")
    );
    let stored_payload: Option<JsonValue> =
        sqlx::query_scalar("SELECT payload FROM scheduled_external_delivery_outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(&pool)
            .await
            .expect("load scrubbed external payload");
    assert!(stored_payload.is_none());

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_reclaimed_snapshot_rejects_nonterminal_status() {
    let (pg_db, pool) = create_test_pool(
        "agentdesk_smsg_reclaimed_nonterminal",
        "reclaimed snapshot nonterminal status constraint",
    )
    .await;
    let message = insert_due_message(&pool, KIND_PUSH).await;

    let error = sqlx::query(
        "UPDATE scheduled_messages
         SET context_strategy = 'snapshot', context_snapshot_id = NULL,
             context_snapshot_reclaimed_at = NOW()
         WHERE id = $1",
    )
    .bind(&message.id)
    .execute(&pool)
    .await
    .expect_err("scheduled definitions must not enter the reclaimed snapshot state");
    assert_eq!(
        error
            .as_database_error()
            .and_then(|database_error| database_error.constraint()),
        Some("chk_smsg_snapshot_required")
    );

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_scheduled_message_stale_claim_is_fenced_and_current_claim_renews_lease() {
    let (pg_db, pool) = create_test_pool(
        "agentdesk_smsg_claim_fence",
        "scheduled message stale claim and lease renewal regression",
    )
    .await;
    let message = insert_due_message(&pool, KIND_AGENT).await;
    let first = claim_one(&pool, "worker-a", 20).await;
    assert!(
        interrupt_delivery_and_rewind_pg(
            &pool,
            &first.delivery_id,
            &first.claim_token,
            &message.id,
            first.fire_scheduled_at,
            None,
            "replace worker-a",
        )
        .await
        .expect("interrupt first agent attempt")
    );
    let second = claim_one(&pool, "worker-b", 20).await;

    assert!(
        !record_delivery_agent_turn_intent_pg(
            &pool,
            &message.id,
            &second.delivery_id,
            &first.claim_token,
            "stale-turn",
        )
        .await
        .expect("stale turn intent must be a guarded no-op")
    );
    assert!(
        !finish_delivery_and_finalize_parent_pg(
            &pool,
            &second.delivery_id,
            &first.claim_token,
            DELIVERY_SENT,
            None,
            None,
            None,
            &message.id,
            true,
            STATUS_SENT,
            None,
        )
        .await
        .expect("stale finish must be a guarded no-op")
    );
    assert!(
        !interrupt_delivery_and_rewind_pg(
            &pool,
            &second.delivery_id,
            &first.claim_token,
            &message.id,
            second.fire_scheduled_at,
            None,
            "stale rewind",
        )
        .await
        .expect("stale rewind must be a guarded no-op")
    );

    let parent_status: String =
        sqlx::query_scalar("SELECT status FROM scheduled_messages WHERE id = $1")
            .bind(&message.id)
            .fetch_one(&pool)
            .await
            .expect("read parent after stale writes");
    assert_eq!(parent_status, STATUS_FIRING);
    let (delivery_status, turn_id, claim_token, lease_before): (
        String,
        Option<String>,
        String,
        Option<DateTime<Utc>>,
    ) = sqlx::query_as(
        "SELECT status, turn_id, claim_token, lease_expires_at
         FROM scheduled_message_deliveries
         WHERE id = $1",
    )
    .bind(&second.delivery_id)
    .fetch_one(&pool)
    .await
    .expect("read delivery after stale writes");
    assert_eq!(delivery_status, "running");
    assert_eq!(turn_id, None);
    assert_eq!(claim_token, second.claim_token);
    let lease_before = lease_before.expect("claimed attempt has a lease");

    assert!(
        record_delivery_agent_turn_intent_pg(
            &pool,
            &message.id,
            &second.delivery_id,
            &second.claim_token,
            "current-turn",
        )
        .await
        .expect("current turn intent should update delivery")
    );
    let (turn_id, turn_intent_at, launch_committed_at, turn_started_at, lease_after_intent): (
        Option<String>,
        OptionalTimestamp,
        OptionalTimestamp,
        OptionalTimestamp,
        OptionalTimestamp,
    ) = sqlx::query_as(
        "SELECT turn_id, turn_intent_at, launch_committed_at,
                turn_started_at, lease_expires_at
         FROM scheduled_message_deliveries
         WHERE id = $1",
    )
    .bind(&second.delivery_id)
    .fetch_one(&pool)
    .await
    .expect("read agent launch intent");
    assert_eq!(turn_id.as_deref(), Some("current-turn"));
    assert!(turn_intent_at.is_some());
    assert_eq!(launch_committed_at, None);
    assert_eq!(turn_started_at, None);
    assert_eq!(lease_after_intent, Some(lease_before));
    assert!(
        list_running_agent_deliveries_pg(&pool, "worker-b", 600, 10)
            .await
            .expect("poll before launch confirmation")
            .is_empty(),
        "an intent-only row must not be polled or have its lease renewed"
    );

    assert!(
        commit_delivery_agent_launch_pg(
            &pool,
            &message.id,
            &second.delivery_id,
            &second.claim_token,
            "current-turn",
            600,
        )
        .await
        .expect("current turn launch should commit")
    );
    let (launch_committed_at, lease_after_commit): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
        sqlx::query_as(
            "SELECT launch_committed_at, lease_expires_at
         FROM scheduled_message_deliveries
         WHERE id = $1",
        )
        .bind(&second.delivery_id)
        .fetch_one(&pool)
        .await
        .expect("read committed agent launch");
    assert!(launch_committed_at.is_some());
    assert!(
        lease_after_commit.expect("launch-commit lease") > lease_before,
        "committing the launch must extend the claim lease"
    );

    assert!(
        mark_delivery_agent_turn_started_pg(
            &pool,
            &message.id,
            &second.delivery_id,
            &second.claim_token,
            "current-turn",
            600,
        )
        .await
        .expect("current turn start should confirm delivery")
    );
    let (turn_started_at, lease_after): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
        sqlx::query_as(
            "SELECT turn_started_at, lease_expires_at
             FROM scheduled_message_deliveries
             WHERE id = $1",
        )
        .bind(&second.delivery_id)
        .fetch_one(&pool)
        .await
        .expect("read confirmed agent lease");
    assert!(turn_started_at.is_some());
    assert!(
        lease_after.expect("renewed lease") > lease_before,
        "confirming the current turn must keep the claim lease renewed"
    );

    assert!(
        finish_delivery_and_finalize_parent_pg(
            &pool,
            &second.delivery_id,
            &second.claim_token,
            DELIVERY_SENT,
            None,
            None,
            None,
            &message.id,
            true,
            STATUS_SENT,
            None,
        )
        .await
        .expect("current claim should finish delivery")
    );
    let final_parent_status: String =
        sqlx::query_scalar("SELECT status FROM scheduled_messages WHERE id = $1")
            .bind(&message.id)
            .fetch_one(&pool)
            .await
            .expect("read finalized parent");
    let final_delivery_status: String =
        sqlx::query_scalar("SELECT status FROM scheduled_message_deliveries WHERE id = $1")
            .bind(&second.delivery_id)
            .fetch_one(&pool)
            .await
            .expect("read finalized delivery");
    assert_eq!(final_parent_status, STATUS_SENT);
    assert_eq!(final_delivery_status, DELIVERY_SENT);

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_expired_started_turn_is_adopted_instead_of_rearmed() {
    let (pg_db, pool) = create_test_pool(
        "agentdesk_smsg_turn_adoption",
        "scheduled message started turn lease adoption regression",
    )
    .await;
    let message = insert_due_message(&pool, KIND_AGENT).await;
    let fire = claim_one(&pool, "turn-owner", 30).await;
    assert!(
        record_delivery_agent_turn_intent_pg(
            &pool,
            &message.id,
            &fire.delivery_id,
            &fire.claim_token,
            "durable-turn",
        )
        .await
        .expect("record durable turn intent")
    );
    assert!(
        commit_delivery_agent_launch_pg(
            &pool,
            &message.id,
            &fire.delivery_id,
            &fire.claim_token,
            "durable-turn",
            -1,
        )
        .await
        .expect("commit durable turn launch")
    );
    assert!(
        mark_delivery_agent_turn_started_pg(
            &pool,
            &message.id,
            &fire.delivery_id,
            &fire.claim_token,
            "durable-turn",
            -1,
        )
        .await
        .expect("record expired durable turn")
    );
    assert!(
        release_agent_delivery_to_poller_pg(&pool, &fire.delivery_id, &fire.claim_token)
            .await
            .expect("release durable turn to completion poller"),
        "a successfully started turn must become immediately adoptable"
    );

    assert_eq!(
        recover_expired_leases_pg(&pool)
            .await
            .expect("recover expired pre-turn leases"),
        0,
        "a recorded turn must be adopted rather than restarted"
    );
    let parent = get_scheduled_message_pg(&pool, &message.id)
        .await
        .expect("read adopted parent")
        .expect("adopted parent exists");
    assert_eq!(parent.status, STATUS_FIRING);
    assert_eq!(
        parent.in_flight_delivery_id.as_deref(),
        Some(fire.delivery_id.as_str())
    );

    let adopted = list_running_agent_deliveries_pg(&pool, "adopting-worker", 600, 10)
        .await
        .expect("adopt expired durable turn");
    assert_eq!(adopted.len(), 1);
    assert_eq!(adopted[0].delivery_id, fire.delivery_id);
    assert_ne!(
        adopted[0].claim_token, fire.claim_token,
        "lease adoption must fence the stale owner with a new token"
    );
    assert_eq!(adopted[0].turn_id.as_deref(), Some("durable-turn"));
    let renewed_lease: DateTime<Utc> = sqlx::query_scalar(
        "SELECT lease_expires_at
         FROM scheduled_message_deliveries
         WHERE id = $1",
    )
    .bind(&fire.delivery_id)
    .fetch_one(&pool)
    .await
    .expect("read adopted turn lease");
    assert!(renewed_lease > Utc::now());

    assert!(
        !finish_delivery_and_finalize_parent_pg(
            &pool,
            &fire.delivery_id,
            &fire.claim_token,
            DELIVERY_SENT,
            None,
            None,
            None,
            &message.id,
            true,
            STATUS_SENT,
            None,
        )
        .await
        .expect("reject stale adopted-turn owner")
    );
    assert!(
        finish_delivery_and_finalize_parent_pg(
            &pool,
            &fire.delivery_id,
            &adopted[0].claim_token,
            DELIVERY_SENT,
            None,
            None,
            None,
            &message.id,
            true,
            STATUS_SENT,
            None,
        )
        .await
        .expect("finish adopted durable turn")
    );

    pool.close().await;
    pg_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_agent_launch_intent_crash_rearms_without_phantom_lease_renewal() {
    let (pg_db, pool) = create_test_pool(
        "agentdesk_smsg_agent_intent_recovery",
        "scheduled agent pre-launch crash recovery",
    )
    .await;
    let message = insert_due_message(&pool, KIND_AGENT).await;
    let first = claim_one(&pool, "pre-launch-worker", 30).await;
    assert!(
        record_delivery_agent_turn_intent_pg(
            &pool,
            &message.id,
            &first.delivery_id,
            &first.claim_token,
            "never-launched-turn",
        )
        .await
        .expect("record launch intent")
    );
    sqlx::query(
        "UPDATE scheduled_message_deliveries
         SET lease_expires_at = NOW() - INTERVAL '1 second'
         WHERE id = $1",
    )
    .bind(&first.delivery_id)
    .execute(&pool)
    .await
    .expect("expire launch-intent lease");

    assert!(
        list_running_agent_deliveries_pg(&pool, "poller", 600, 10)
            .await
            .expect("poll confirmed agent deliveries")
            .is_empty(),
        "intent-only rows must not be selected for lease renewal"
    );
    assert_eq!(
        recover_expired_leases_pg(&pool)
            .await
            .expect("recover expired launch intent"),
        1
    );

    let retry = claim_one(&pool, "replacement-worker", 30).await;
    assert_eq!(retry.delivery_id, first.delivery_id);
    assert_eq!(retry.retry_count, 1);
    let (turn_id, turn_intent_at, launch_committed_at, turn_started_at): (
        Option<String>,
        OptionalTimestamp,
        OptionalTimestamp,
        OptionalTimestamp,
    ) = sqlx::query_as(
        "SELECT turn_id, turn_intent_at, launch_committed_at, turn_started_at
         FROM scheduled_message_deliveries
         WHERE id = $1",
    )
    .bind(&retry.delivery_id)
    .fetch_one(&pool)
    .await
    .expect("read replacement launch state");
    assert_eq!(turn_id, None);
    assert_eq!(turn_intent_at, None);
    assert_eq!(launch_committed_at, None);
    assert_eq!(turn_started_at, None);

    pool.close().await;
    pg_db.drop().await;
}
