use super::receipt::Disposition;
use super::write::{CanonicalInput, WriteError};
use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{AssertSqlSafe, PgPool};

async fn setup() -> (TestPostgresDb, PgPool) {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(4).await;
    (fixture, pool)
}

async fn finish(fixture: TestPostgresDb, pool: PgPool) {
    pool.close().await;
    fixture.drop().await;
}

fn input(key: &str, channel: &str, sources: &[&str]) -> CanonicalInput {
    CanonicalInput {
        request_key: key.into(),
        provider: "claude".into(),
        channel: channel.into(),
        sources: sources.iter().map(|source| source.to_string()).collect(),
        original_text: format!("original request {key}"),
        owner_id: "user".into(),
        agent_id: "agent".into(),
        attachments: serde_json::json!([{ "id": "attachment-1" }]),
        reply_context: Some("reply context".into()),
        provenance: "new_input",
    }
}

async fn register(pool: &PgPool, request: &CanonicalInput) -> i64 {
    let receipt = super::register_tests::register(pool, request, "node-a")
        .await
        .expect("register receipt");
    assert_eq!(receipt.disposition, Disposition::RegisteredNotStarted);
    receipt.id
}

async fn start(pool: &PgPool, request: &CanonicalInput) -> i64 {
    let id = register(pool, request).await;
    sqlx::query(
        "UPDATE intake_outbox
            SET replay_disposition = 'started_unclassified',
                replay_owner_incarnation = 'incarnation-a',
                replay_preserved = replay_preserved || jsonb_build_object(
                    'projection', jsonb_build_object('nonce', replay_episode_nonce))
          WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("start registered attempt");
    id
}

async fn receipt_row(
    pool: &PgPool,
    id: i64,
) -> (String, String, Option<String>, serde_json::Value) {
    sqlx::query_as(
        "SELECT replay_disposition, replay_episode_nonce, replay_retry_of_nonce, replay_preserved
           FROM intake_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("read receipt")
}

fn fenced(result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>, operation: &str) {
    let error = result.expect_err(operation);
    let constraint = error.as_database_error().and_then(|db| db.constraint());
    assert_eq!(
        constraint,
        Some("replay_disposition_fence"),
        "{operation}: {error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn exact_attempt_migration_preserves_0136_rows_and_reapplies_pg() {
    let fixture = TestPostgresDb::create_empty().await;
    let pool = crate::db::postgres::connect_test_pool_with_max_connections(
        &fixture.database_url,
        "replay exact migration",
        4,
    )
    .await
    .expect("connect without migrating");
    let all = sqlx::migrate!("../../migrations/postgres");
    let through_0136 = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            all.iter().filter(|m| m.version <= 136).cloned().collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    };
    through_0136.run(&pool).await.expect("migrate through 0136");
    let mut seeded = Vec::new();
    for (n, disposition) in [
        "registered_not_started",
        "started_unclassified",
        "startup_failed_no_effect",
        "withheld",
    ]
    .into_iter()
    .enumerate()
    {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id, channel_id,
                user_msg_id, request_owner_id, user_text, turn_kind, agent_id, provider, status,
                replay_only, replay_disposition, replay_source_message_ids, replay_episode_nonce,
                replay_request_key, replay_hold_reason, replay_preserved)
             VALUES ('n', 'n', 'legacy', $1, 'u', 'text', 'foreground', 'a', 'claude', 'unknown',
                     TRUE, $2, ARRAY[$1], 'episode-0136', $1, 'reason', '{\"body\":\"kept\"}')
             RETURNING id",
        )
        .bind(format!("legacy-{n}"))
        .bind(disposition)
        .fetch_one(&pool)
        .await
        .expect("seed 0136 receipt");
        seeded.push((id, disposition));
    }
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, status, current_replay_receipt_id,
                               replay_episode_nonce, claude_session_id)
         VALUES ('legacy-session', 'legacy', 'claude', 'turn_active', $1, 'episode-0136', 'resume')",
    )
    .bind(seeded[1].0)
    .execute(&pool)
    .await
    .expect("seed held session");

    crate::db::postgres::migrate(&pool)
        .await
        .expect("apply 0137");
    crate::db::postgres::migrate(&pool)
        .await
        .expect("re-run migrator");
    sqlx::raw_sql(include_str!(
        "../../../migrations/postgres/0137_request_replay_exact_attempt.sql"
    ))
    .execute(&pool)
    .await
    .expect("0137 re-executes in place");
    let triggers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_trigger WHERE tgname = 'trg_intake_outbox_replay_exact_fence'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(triggers, 1);
    for (id, disposition) in &seeded {
        let (stored, nonce, retry_of, preserved) = receipt_row(&pool, *id).await;
        assert_eq!(
            (stored.as_str(), nonce.as_str(), retry_of),
            (*disposition, "episode-0136", None)
        );
        assert_eq!(preserved, serde_json::json!({ "body": "kept" }));
    }
    fenced(
        sqlx::query(
            "UPDATE sessions SET claude_session_id = NULL WHERE session_key = 'legacy-session'",
        )
        .execute(&pool)
        .await,
        "0136 held session clear stays refused",
    );
    finish(fixture, pool).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_source_of_a_started_request_is_not_registered_again_pg() {
    let (fixture, pool) = setup().await;
    start(&pool, &input("started-elsewhere", "chan", &["m9"])).await;
    let overlapping = input("overlapping", "chan", &["m3", "m9"]);
    assert!(matches!(
        super::register_tests::register(&pool, &overlapping, "node-a").await,
        Err(WriteError::Fenced(message)) if message.contains("already started")
    ));
    finish(fixture, pool).await;
}

#[tokio::test(flavor = "current_thread")]
async fn database_refuses_inexact_attempt_transitions_pg() {
    let (fixture, pool) = setup().await;
    let registered = register(&pool, &input("registered", "chan", &["r1"])).await;
    let id = start(&pool, &input("started", "chan", &["s1"])).await;
    let no_effect_id = start(&pool, &input("no-effect", "chan", &["n1"])).await;
    sqlx::query(
        "UPDATE intake_outbox SET replay_disposition = 'startup_failed_no_effect' WHERE id = $1",
    )
    .bind(no_effect_id)
    .execute(&pool)
    .await
    .unwrap();
    let refusals: [(&str, i64); 7] = [
        (
            "SET replay_disposition = 'started_unclassified', replay_owner_incarnation = 'i',
                 replay_episode_nonce = 'moved',
                 replay_preserved = '{\"projection\":{\"nonce\":\"moved\"}}'",
            registered,
        ),
        (
            "SET replay_disposition = 'classified_normal', replay_episode_nonce = 'moved'",
            id,
        ),
        (
            "SET replay_disposition = 'withheld', replay_preserved = NULL",
            id,
        ),
        (
            "SET replay_preserved = replay_preserved || '{\"projection\":{\"nonce\":\"x\"}}'",
            id,
        ),
        ("SET replay_retry_of_nonce = 'invented'", id),
        (
            "SET replay_disposition = 'started_unclassified', replay_episode_nonce = 'next',
                 replay_retry_of_nonce = 'not-the-previous',
                 replay_preserved = '{\"projection\":{\"nonce\":\"next\"}}'",
            no_effect_id,
        ),
        (
            "SET replay_disposition = 'started_unclassified', replay_episode_nonce = 'next',
                 replay_retry_of_nonce = replay_episode_nonce,
                 replay_preserved = '{\"projection\":{\"nonce\":\"other\"}}'",
            no_effect_id,
        ),
    ];
    for (set, row) in refusals {
        let sql = format!("UPDATE intake_outbox {set} WHERE id = $1");
        fenced(
            sqlx::query(AssertSqlSafe(sql.as_str()))
                .bind(row)
                .execute(&pool)
                .await,
            &sql,
        );
    }
    sqlx::query("UPDATE intake_outbox SET replay_disposition = 'classified_normal' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("an exact classification keeps passing");
    sqlx::query(
        "UPDATE intake_outbox SET replay_disposition = 'started_unclassified',
                replay_episode_nonce = 'next', replay_retry_of_nonce = replay_episode_nonce,
                replay_preserved = '{\"projection\":{\"nonce\":\"next\"}}' WHERE id = $1",
    )
    .bind(no_effect_id)
    .execute(&pool)
    .await
    .expect("an exact retry keeps passing");
    finish(fixture, pool).await;
}
