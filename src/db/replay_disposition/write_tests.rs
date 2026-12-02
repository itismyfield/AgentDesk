use super::receipt::Disposition;
use super::write::{self, BeginFrom, CanonicalInput, EffectProjection, ExactAttempt, WriteError};
use crate::db::auto_queue::test_support::TestPostgresDb;
use sqlx::PgPool;

const TARGET: &str = r#"["provider_start","claude","chan"]"#;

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

fn effect(binding: &serde_json::Value) -> EffectProjection<'_> {
    EffectProjection {
        effect_target: TARGET,
        input_hash: "prepared-input",
        binding,
    }
}

async fn register(pool: &PgPool, request: &CanonicalInput) -> (i64, String) {
    let receipt = write::register_or_reuse(pool, request, "node-a")
        .await
        .expect("register receipt");
    assert_eq!(receipt.disposition, Disposition::RegisteredNotStarted);
    (receipt.id, receipt.episode_nonce.expect("registered nonce"))
}

async fn start(pool: &PgPool, request: &CanonicalInput) -> ExactAttempt {
    let (id, nonce) = register(pool, request).await;
    let binding = serde_json::json!({ "owner": "owner-a" });
    let from = BeginFrom::Registered { nonce: &nonce };
    let ack = write::begin(pool, id, from, &effect(&binding), "incarnation-a")
        .await
        .expect("begin registered attempt");
    ack.into_parts().0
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
    let fixture = TestPostgresDb::create().await;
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
async fn begin_commits_one_start_per_registered_attempt_pg() {
    let (fixture, pool) = setup().await;
    let request = input("request-once", "chan", &["m1", "m2"]);
    let (id, nonce) = register(&pool, &request).await;
    assert_eq!(
        register(&pool, &request).await,
        (id, nonce.clone()),
        "same key reuses"
    );
    let mut changed = input("request-once", "chan", &["m1", "m2"]);
    changed.original_text = "a different request".into();
    assert!(matches!(
        write::register_or_reuse(&pool, &changed, "node-a").await,
        Err(WriteError::IdentityConflict(conflict)) if conflict == id
    ));

    let binding = serde_json::json!({ "owner": "owner-a" });
    start(&pool, &input("started-elsewhere", "chan", &["m9"])).await;
    let overlapping = input("overlapping", "chan", &["m3", "m9"]);
    assert!(
        matches!(
            write::register_or_reuse(&pool, &overlapping, "node-a").await,
            Err(WriteError::Fenced(message)) if message.contains("already started")
        ),
        "a source of a started request cannot be registered again"
    );
    let wrong = BeginFrom::Registered {
        nonce: "not-the-nonce",
    };
    assert!(matches!(
        write::begin(&pool, id, wrong, &effect(&binding), "incarnation-a").await,
        Err(WriteError::CasMiss)
    ));
    let mut outcomes = Vec::new();
    for incarnation in ["incarnation-a", "incarnation-b"] {
        let from = BeginFrom::Registered { nonce: &nonce };
        outcomes.push(write::begin(&pool, id, from, &effect(&binding), incarnation).await);
    }
    let first = outcomes.remove(0).expect("first begin commits");
    assert!(
        matches!(outcomes.remove(0), Err(WriteError::CasMiss)),
        "second begin must miss"
    );
    let (attempt, target, input_hash) = first.into_parts();
    assert_eq!(
        (attempt.receipt_id(), attempt.nonce(), attempt.retry_of()),
        (id, nonce.as_str(), None)
    );
    assert_eq!(
        (target.as_str(), input_hash.as_str()),
        (TARGET, "prepared-input")
    );
    let (disposition, _, _, preserved) = receipt_row(&pool, id).await;
    assert_eq!(disposition, "started_unclassified");
    assert_eq!(preserved["projection"]["nonce"], nonce.as_str());
    assert_eq!(preserved["projection"]["binding"], binding);
    assert_eq!(preserved["provenance"], "new_input");
    let incarnation: String =
        sqlx::query_scalar("SELECT replay_owner_incarnation FROM intake_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(incarnation, "incarnation-a");
    finish(fixture, pool).await;
}
