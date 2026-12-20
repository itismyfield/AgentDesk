use super::{ActivationRows, activation_rows, fenced_activation_rows};
use crate::db::intake_outbox::{
    FailedPreAcceptSweepOutcome, claim_pending_for_target_except, sweep_failed_pre_accept_once,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_returning_id_with_ttl};
use sqlx::{AssertSqlSafe, PgPool};
use std::time::Duration;

async fn intake(pool: &PgPool, channel: &str, status: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, channel_id, user_msg_id,
            request_owner_id, user_text, turn_kind, agent_id, provider, status,
            admission_kind, dispatched_at, completed_at
         ) VALUES ('worker', 'leader', $1, $2, 'user', 'hi', 'standard', 'agent',
            'claude', $3, 'local', CASE WHEN $3 = 'dispatched' THEN NOW() END,
            CASE WHEN $3 = 'failed_pre_accept' THEN NOW() END) RETURNING id",
    )
    .bind(channel)
    .bind(format!("message-{channel}-{status}"))
    .bind(status)
    .fetch_one(pool)
    .await
}

async fn session(
    pool: &PgPool,
    key: &str,
    channel: &str,
    instance: Option<&str>,
    status: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, channel_id, instance_id)
         VALUES ($1, 'claude', $2, $3, $4)",
    )
    .bind(key)
    .bind(status)
    .bind(channel)
    .bind(instance)
    .execute(pool)
    .await?;
    Ok(())
}

async fn message(
    pool: &PgPool,
    target: &str,
    source: &str,
    status: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let id = enqueue_outbox_pg_returning_id_with_ttl(
        pool,
        OutboxMessage {
            target,
            content: "body",
            bot: "captain",
            source,
            reason_code: None,
            session_key: None,
        },
        0,
    )
    .await?
    .ok_or_else(|| sqlx::Error::Protocol("fixture enqueue returned no row".into()))?;
    sqlx::query(
        "UPDATE message_outbox SET status = $1,
            cancelled_at = CASE WHEN $1 = 'cancelled' THEN NOW() END
         WHERE id = $2",
    )
    .bind(status)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn retryable_parent(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, labels, capabilities, last_heartbeat_at)
         VALUES ('worker', 'online', '[]',
            '{\"intake_worker\":{\"enabled\":true,\"providers\":[\"claude\"]}}', NOW())",
    )
    .execute(pool)
    .await?;
    intake(pool, "7", "failed_pre_accept").await
}

async fn independent_pool(pg_db: &TestPostgresDb) -> PgPool {
    crate::db::postgres::connect_test_pool_with_max_connections(
        &pg_db.database_url,
        "o activation fence tests",
        1,
    )
    .await
    .expect("independent fence test connection") // agentdesk-audit: allow-unwrap — isolated PostgreSQL fixture
}

async fn child_count(pool: &PgPool, parent: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id = $1")
        .bind(parent)
        .fetch_one(pool)
        .await
}

async fn wait_for_sweep_lock(pool: &PgPool, backend: i32) -> Result<bool, sqlx::Error> {
    for _ in 0..200 {
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM pg_locks
                 WHERE pid = $1 AND relation = 'intake_outbox'::regclass
                   AND mode = 'RowExclusiveLock' AND NOT granted)",
        )
        .bind(backend)
        .fetch_one(pool)
        .await?;
        if blocked {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(false)
}

#[tokio::test]
async fn fenced_rows_preserve_all_open_status_and_legacy_session_predicates_pg()
-> Result<(), sqlx::Error> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    for status in ["pending", "claimed", "accepted", "spawned", "dispatched"] {
        intake(&pool, status, status).await?;
        let expected = activation_rows(&pool, status, "gateway").await?;
        let (hold, actual, queued) = fenced_activation_rows(&pool, status, "gateway", None).await?;
        assert_eq!(actual, expected);
        assert_eq!(actual.open_intake, 1, "{status} is open intake");
        assert_eq!(queued, 0);
        hold.release().await?;
    }
    for status in ["done", "unknown", "failed_pre_accept", "failed_post_accept"] {
        intake(&pool, status, status).await?;
        let (hold, actual, _) = fenced_activation_rows(&pool, status, "gateway", None).await?;
        assert_eq!(actual.open_intake, 0, "{status} is terminal");
        hold.release().await?;
    }
    session(&pool, "local", "7", Some(" gateway "), "idle").await?;
    session(&pool, "gone", "7", Some("runner"), "disconnected").await?;
    session(&pool, "aborted", "7", Some("runner"), "aborted").await?;
    session(&pool, "blank", "7", Some(" "), "idle").await?;
    session(&pool, "old", "7", None, "idle").await?;
    session(&pool, "other", "8", Some("runner"), "turn_active").await?;
    session(&pool, "foreign", "7", Some(" runner "), "idle").await?;
    let expected = activation_rows(&pool, "7", "gateway").await?;
    let (hold, actual, _) = fenced_activation_rows(&pool, "7", "gateway", None).await?;
    assert_eq!(actual, expected);
    assert_eq!(actual.foreign_sessions, 1);
    hold.release().await?;
    pool.close().await;
    pg_db.drop().await;
    Ok(())
}

/// The prelaunch fence passes over only an unclaimed Claude row for this instance that waits for the
/// writer; another node's, another owner's, another provider's or a claimed row still blocks it.
#[tokio::test]
async fn prelaunch_fence_skips_only_an_unclaimed_pending_input_row_pg() -> Result<(), sqlx::Error> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let row = intake(&pool, "7", "pending").await?;
    let set = |assignments: &str| {
        let sql = format!("UPDATE intake_outbox SET {assignments} WHERE id = $1");
        let pool = pool.clone();
        async move {
            let update = sqlx::query(AssertSqlSafe(sql)).bind(row);
            update.execute(&pool).await.map(drop)
        }
    };
    let prelaunch_open = || async {
        let (hold, rows, _) = fenced_activation_rows(&pool, "7", "gateway", Some("claude")).await?;
        hold.release().await?;
        Ok::<_, sqlx::Error>(rows.open_intake)
    };
    assert_eq!(prelaunch_open().await?, 1, "another node's row blocks");
    set("target_instance_id = 'gateway'").await?;
    assert_eq!(prelaunch_open().await?, 0);
    let (hold, rows, _) = fenced_activation_rows(&pool, "7", "gateway", None).await?;
    hold.release().await?;
    assert_eq!(rows.open_intake, 1);
    set("owner_instance_id = 'gateway', owner_generation = 1").await?;
    assert_eq!(
        prelaunch_open().await?,
        0,
        "a locally owned Claude row is held"
    );
    set("owner_instance_id = 'other'").await?;
    assert_eq!(prelaunch_open().await?, 1, "another owner's row blocks");
    // A Codex row blocks the launch while its own worker, which no reservation holds, settles it.
    set("provider = 'codex', owner_instance_id = NULL, owner_generation = NULL").await?;
    assert_eq!(prelaunch_open().await?, 1, "another provider's row blocks");
    let claim = claim_pending_for_target_except(&pool, "gateway", "codex", "w", &[]);
    assert_eq!(
        claim.await?.map(|row| row.id),
        Some(row),
        "its worker claims it"
    );
    assert_eq!(prelaunch_open().await?, 1, "a claimed row blocks");
    pool.close().await;
    pg_db.drop().await;
    Ok(())
}

#[tokio::test]
async fn fenced_rows_count_pending_and_processing_headless_bodies_only_pg()
-> Result<(), Box<dyn std::error::Error>> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    for status in ["pending", "processing", "sent", "failed"] {
        message(&pool, "channel:7", "headless_turn", status).await?;
    }
    message(&pool, "channel:8", "headless_turn", "pending").await?;
    message(&pool, "channel:7", "system", "pending").await?;
    message(&pool, "7", "headless_turn", "processing").await?;
    let (hold, rows, queued) = fenced_activation_rows(&pool, "7", "gateway", None).await?;
    assert_eq!(rows, ActivationRows::default());
    assert_eq!(queued, 2);
    hold.release().await?;
    sqlx::query(
        "UPDATE message_outbox SET status = 'sent'
         WHERE target = 'channel:7' AND source = 'headless_turn'
           AND status IN ('pending', 'processing')",
    )
    .execute(&pool)
    .await?;
    let (hold, _, queued) = fenced_activation_rows(&pool, "7", "gateway", None).await?;
    assert_eq!(queued, 0);
    hold.release().await?;
    pool.close().await;
    pg_db.drop().await;
    Ok(())
}

#[tokio::test]
async fn sweep_committed_before_fence_is_visible_in_fresh_facts_pg() -> Result<(), sqlx::Error> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let parent = retryable_parent(&pool).await?;
    assert_eq!(activation_rows(&pool, "7", "gateway").await?.open_intake, 0);
    let sweep_pool = independent_pool(&pg_db).await;
    let outcome = sweep_failed_pre_accept_once(&sweep_pool, "leader", 5, 60, None).await?;
    assert!(
        matches!(outcome, FailedPreAcceptSweepOutcome::Retried { source_id, .. } if source_id == parent)
    );
    let (hold, rows, _) = fenced_activation_rows(&pool, "7", "gateway", None).await?;
    assert_eq!(
        rows.open_intake, 1,
        "the committed retry must block activation"
    );
    assert_eq!(child_count(&pool, parent).await?, 1);
    hold.release().await?;
    sweep_pool.close().await;
    pool.close().await;
    pg_db.drop().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fence_blocks_actual_sweep_backend_until_release_or_drop_pg() -> Result<(), sqlx::Error> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let parent = retryable_parent(&pool).await?;
    for explicit_release in [true, false] {
        let sweep_pool = independent_pool(&pg_db).await;
        let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&sweep_pool)
            .await?;
        let (hold, rows, _) = fenced_activation_rows(&pool, "7", "gateway", None).await?;
        assert_eq!(rows.open_intake, 0);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task_pool = sweep_pool.clone();
        let sweep = tokio::spawn(async move {
            let current_backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&task_pool)
                .await?;
            assert_eq!(
                current_backend, backend,
                "the sweep uses its independent backend"
            );
            let _ = started_tx.send(());
            sweep_failed_pre_accept_once(&task_pool, "leader", 5, 60, None).await
        });
        started_rx.await.expect("sweep start barrier"); // agentdesk-audit: allow-unwrap — PostgreSQL test barrier
        let blocked = wait_for_sweep_lock(&pool, backend).await?;
        let no_child = child_count(&pool, parent).await? == 0;
        let unfinished = !sweep.is_finished();
        if explicit_release {
            hold.release().await?;
        } else {
            drop(hold);
        }
        let outcome = tokio::time::timeout(Duration::from_secs(5), sweep)
            .await
            .expect("sweep finishes after fence release") // agentdesk-audit: allow-unwrap — PostgreSQL lock deadline
            .expect("join actual sweep")?; // agentdesk-audit: allow-unwrap — PostgreSQL test task
        assert!(
            blocked,
            "sweep backend must wait for RowExclusiveLock, not pool capacity"
        );
        assert!(
            unfinished && no_child,
            "no retry child may commit before fence release"
        );
        assert!(
            matches!(outcome, FailedPreAcceptSweepOutcome::Retried { source_id, .. } if source_id == parent)
        );
        assert_eq!(child_count(&pool, parent).await?, 1);
        sqlx::query("DELETE FROM intake_outbox WHERE parent_outbox_id = $1")
            .bind(parent)
            .execute(&pool)
            .await?;
        sweep_pool.close().await;
    }
    pool.close().await;
    pg_db.drop().await;
    Ok(())
}

#[tokio::test]
async fn intake_fence_uses_app_role_update_privilege_and_rejects_select_only_pg()
-> Result<(), sqlx::Error> {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate().await;
    let role = format!("adk_fence_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(AssertSqlSafe(format!(
        "CREATE ROLE {role} NOLOGIN NOSUPERUSER NOINHERIT"
    )))
    .execute(&pool)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "GRANT USAGE ON SCHEMA public TO {role}"
    )))
    .execute(&pool)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "GRANT SELECT, INSERT, UPDATE ON intake_outbox TO {role}"
    )))
    .execute(&pool)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "GRANT SELECT ON sessions, message_outbox TO {role}"
    )))
    .execute(&pool)
    .await?;
    let app_pool = independent_pool(&pg_db).await;
    sqlx::query(AssertSqlSafe(format!("SET ROLE {role}")))
        .execute(&app_pool)
        .await?;
    let identity: (String, bool) = sqlx::query_as(
        "SELECT current_user::text, rolsuper FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&app_pool)
    .await?;
    assert_eq!(identity, (role.clone(), false));
    let (hold, rows, queued) = fenced_activation_rows(&app_pool, "7", "gateway", None).await?;
    assert_eq!(rows, ActivationRows::default());
    assert_eq!(queued, 0);
    hold.release().await?;
    sqlx::query(AssertSqlSafe(format!(
        "REVOKE INSERT, UPDATE ON intake_outbox FROM {role}"
    )))
    .execute(&pool)
    .await?;
    let result = fenced_activation_rows(&app_pool, "7", "gateway", None).await;
    match result {
        Err(sqlx::Error::Database(error)) => assert_eq!(error.code().as_deref(), Some("42501")),
        Err(error) => panic!("expected LOCK permission denial, got {error}"),
        Ok((hold, _, _)) => {
            hold.release().await?;
            panic!("SELECT-only role must not acquire SHARE fence");
        }
    }
    app_pool.close().await;
    sqlx::query(AssertSqlSafe(format!("DROP OWNED BY {role}")))
        .execute(&pool)
        .await?;
    sqlx::query(AssertSqlSafe(format!("DROP ROLE {role}")))
        .execute(&pool)
        .await?;
    pool.close().await;
    pg_db.drop().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn state_copy_preserves_activation_and_owner_facts_pg()
-> Result<(), Box<dyn std::error::Error>> {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    struct Destination(PathBuf, PathBuf);
    impl Drop for Destination {
        fn drop(&mut self) {
            let _ = Command::new(self.0.join("pg_ctl"))
                .arg("-D")
                .arg(&self.1)
                .args(["-m", "fast", "-w", "stop"])
                .status();
        }
    }

    async fn facts(
        pool: &PgPool,
        channel: &str,
        executor: &str,
    ) -> Result<Vec<(ActivationRows, i64)>, sqlx::Error> {
        let mut values = vec![(activation_rows(pool, channel, executor).await?, 0)];
        for prelaunch in [false, true] {
            let (hold, rows, bodies) =
                fenced_activation_rows(pool, channel, executor, prelaunch.then_some("claude"))
                    .await?;
            hold.release().await?;
            values.push((rows, bodies));
        }
        let (hold, rows, bodies) =
            super::owner::facts(pool, "claude", channel, executor, 4).await?;
        hold.release().await?;
        values.push((rows, bodies));
        Ok(values)
    }

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for channel in ["7", "8"] {
        sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation)
                     VALUES ('claude',$1,'gateway',4)").bind(channel).execute(&pool).await?;
        let id = intake(&pool, channel, "pending").await?;
        sqlx::query("UPDATE intake_outbox SET target_instance_id='gateway',owner_instance_id='gateway',
             owner_generation=4, claim_owner=CASE WHEN channel_id='8' THEN 'claimed' END WHERE id=$1")
            .bind(id).execute(&pool).await?;
    }
    for (key, node) in [
        ("local", Some(" gateway ")),
        ("remote", Some("other")),
        ("blank", Some(" ")),
        ("legacy", None),
    ] {
        session(&pool, key, "7", node, "idle").await?;
    }
    message(&pool, "channel:7", "headless_turn", "pending").await?;
    message(&pool, "channel:7", "system", "processing").await?;
    message(&pool, "channel:8", "headless_turn", "processing").await?;
    message(&pool, "channel:7", "system", "cancelled").await?;
    for batch in 0..48 {
        sqlx::query(
            "INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,
                user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status,completed_at)
             SELECT 'gateway','hub','7',($1::int * 142 + i)::text,'user','private','standard',
                    'agent','claude','done',NOW() FROM generate_series(1,142) i",
        )
        .bind(batch)
        .execute(&pool)
        .await?;
    }
    let receipt:i64 = sqlx::query_scalar("INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,
        channel_id,user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status,
        replay_only,replay_disposition,replay_source_message_ids)
        VALUES ('gateway','hub','8','receipt','user','private','standard','agent','claude','unknown',
                TRUE,'withheld',ARRAY['receipt']) RETURNING id").fetch_one(&pool).await?;
    sqlx::query(
        "UPDATE intake_outbox SET routing_receipt_id=$1,routing_state='admitted',
            routing_home_revision=3,routing_not_before=NOW() WHERE channel_id='8' AND status='pending'",
    )
    .bind(receipt)
    .execute(&pool)
    .await?;

    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("data");
    let bindir = Command::new("pg_config").arg("--bindir").output()?;
    let bin = PathBuf::from(std::str::from_utf8(&bindir.stdout)?.trim());
    assert!(
        Command::new(bin.join("initdb"))
            .arg("-D")
            .arg(&data)
            .args(["-A", "trust", "-U", "postgres", "--no-locale", "-E", "UTF8"])
            .stdout(Stdio::null())
            .status()?
            .success()
    );
    assert!(
        Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .arg("-l")
            .arg(tmp.path().join("postgres.log"))
            .args([
                "-w",
                "-o",
                "-h '' -k .. -p 25432 -N 14 -c max_wal_senders=0",
                "start"
            ])
            .status()?
            .success()
    );
    let _stop = Destination(bin, data);
    let target = PgPool::connect_with(
        sqlx::postgres::PgConnectOptions::new()
            .socket(tmp.path())
            .port(25432)
            .username("postgres")
            .database("postgres"),
    )
    .await?;
    crate::db::postgres::migrate(&target).await?;
    let importer = Command::new("python3")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["-c", "from tests.dev_instance_keeper_real import import_activation_fixture; import_activation_fixture()"])
        .arg(tmp.path()).env("FIXTURE_SOURCE", &db.database_url).output()?;
    assert!(
        importer.status.success(),
        "{}",
        String::from_utf8_lossy(&importer.stderr)
    );
    let mapping: Vec<(String, String)> = serde_json::from_slice(&importer.stdout)?;
    assert_eq!(mapping.len(), 2);
    for (channel, (alias, executor)) in ["7", "8"].into_iter().zip(mapping) {
        let expected = facts(&pool, channel, "gateway").await?;
        let rows = activation_rows(&target, &alias, &executor).await?;
        let (hold, early, queued) =
            fenced_activation_rows(&target, &alias, &executor, Some("claude")).await?;
        hold.release().await?;
        let owner = facts(&target, &alias, &executor).await;
        eprintln!(
            "activation={rows:?} prelaunch={early:?} queued={queued} owner={owner:?} expected={expected:?}"
        );
        assert_eq!(rows, expected[0].0);
        assert_eq!(owner?, expected);
        assert_ne!(alias, channel);
    }
    let intact: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intake_outbox d
        JOIN intake_outbox r ON d.routing_receipt_id=r.id WHERE r.replay_only AND r.replay_disposition='withheld'
        AND d.routing_state='admitted' AND d.routing_home_revision=3 AND d.routing_not_before IS NOT NULL)
        AND EXISTS(SELECT 1 FROM message_outbox WHERE status='cancelled' AND cancelled_at IS NOT NULL)")
        .fetch_one(&target).await?;
    assert!(intact);
    let delivered: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE status='done'")
            .fetch_one(&target)
            .await?;
    assert_eq!(delivered, 6816);
    target.close().await;
    pool.close().await;
    db.drop().await;
    Ok(())
}
