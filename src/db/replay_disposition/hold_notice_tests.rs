use super::{NoticeRead, NoticeRouting, read};

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::replay_disposition::write::{
    self, BeginFrom, CanonicalInput, EffectProjection, ExactAttempt,
};
use sqlx::{AssertSqlSafe, PgPool};

const ROUTING: NoticeRouting<'static> = NoticeRouting {
    bot: "notify",
    session_key: Some("claude/token/node:AgentDesk-claude-shared"),
};

async fn fixture() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    (db, pool)
}

async fn start(pool: &PgPool, source: &str) -> ExactAttempt {
    let input = CanonicalInput {
        request_key: format!("notice:{source}"),
        provider: "claude".into(),
        channel: "123456789".into(),
        sources: vec![source.into()],
        original_text: format!("original {source}"),
        owner_id: "owner".into(),
        agent_id: "agent".into(),
        attachments: serde_json::json!([]),
        reply_context: Some("original reply".into()),
        provenance: "new_input",
    };
    let receipt = write::register_or_reuse(pool, &input, "node-a")
        .await
        .unwrap();
    let binding = serde_json::json!({"original": "binding"});
    write::begin(
        pool,
        receipt.id,
        BeginFrom::Registered {
            nonce: receipt.episode_nonce.as_deref().unwrap(),
        },
        &EffectProjection {
            effect_target: "provider_start",
            input_hash: "prepared",
            binding: &binding,
        },
        "incarnation-a",
    )
    .await
    .unwrap()
    .into_parts()
    .0
}

async fn snapshot(pool: &PgPool, id: i64) -> (String, serde_json::Value, i64) {
    sqlx::query_as("SELECT replay_disposition, replay_preserved, (SELECT COUNT(*) FROM message_outbox) FROM intake_outbox WHERE id = $1")
        .bind(id).fetch_one(pool).await.unwrap()
}

async fn reject(pool: &PgPool, table: &str) {
    let sql = match table {
        "message_outbox" => "CREATE FUNCTION reject_notice() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected enqueue failure'; END $$;
            CREATE TRIGGER reject_notice BEFORE INSERT ON message_outbox FOR EACH ROW EXECUTE FUNCTION reject_notice()",
        "intake_outbox" => "CREATE FUNCTION reject_notice() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF NEW.replay_preserved ? 'stale_replay_notice' THEN RAISE EXCEPTION 'injected reference failure'; END IF;
            RETURN NEW; END $$;
            CREATE TRIGGER reject_notice BEFORE UPDATE ON intake_outbox FOR EACH ROW EXECUTE FUNCTION reject_notice()",
        _ => panic!("unsupported fault table"),
    };
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn same_receipt_repeat_and_reopen_keep_one_permanent_notice_pg() {
    const RESTART: &str = "AGENTDESK_TEST_REPLAY_NOTICE_RESTART";
    if let Ok(raw) = std::env::var(RESTART) {
        let (url, id, expected): (String, i64, super::HoldNotice) =
            serde_json::from_str(&raw).unwrap();
        let pool = PgPool::connect(&url).await.unwrap();
        assert_eq!(
            read(&pool, id).await.unwrap(),
            NoticeRead::Notified(expected)
        );
        assert_eq!(snapshot(&pool, id).await.2, 1);
        pool.close().await;
        println!("REPLAY_NOTICE_RESTART_READ_OK");
        return;
    }
    let (db, pool) = fixture().await;
    let attempt = start(&pool, "101").await;
    let preserved = serde_json::json!({"partial_body":"captured", "cursor":8});
    let first = write::withhold_and_notify(&pool, &attempt, "activity", &preserved, ROUTING)
        .await
        .unwrap();
    let again = write::withhold_and_notify(&pool, &attempt, "activity", &preserved, ROUTING)
        .await
        .unwrap();
    assert_eq!(first, again);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            concat!(
                module_path!(),
                "::same_receipt_repeat_and_reopen_keep_one_permanent_notice_pg"
            )
            .split_once("::")
            .unwrap()
            .1,
            "--nocapture",
        ])
        .env(
            RESTART,
            serde_json::to_string(&(&db.database_url, attempt.receipt_id(), &first)).unwrap(),
        )
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "restart reader: {}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(String::from_utf8_lossy(&child.stdout).contains("REPLAY_NOTICE_RESTART_READ_OK"));
    println!(
        "REPLAY_NOTICE_RESTART_READ_OK receipt={}",
        attempt.receipt_id()
    );
    let reopened = sqlx::PgPool::connect(&db.database_url).await.unwrap();
    assert_eq!(
        read(&reopened, attempt.receipt_id()).await.unwrap(),
        NoticeRead::Notified(first.clone())
    );
    let after = write::withhold_and_notify(&reopened, &attempt, "activity", &preserved, ROUTING)
        .await
        .unwrap();
    assert_eq!(first, after);
    let (state, stored, count) = snapshot(&pool, attempt.receipt_id()).await;
    assert_eq!((state.as_str(), count), ("withheld", 1));
    assert_eq!(stored["partial_body"], "captured");
    assert_eq!(stored["projection"]["binding"]["original"], "binding");
    let row: (
        String,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
    ) = sqlx::query_as(
        "SELECT dedupe_key, session_key, dedupe_expires_at FROM message_outbox WHERE id = $1",
    )
    .bind(first.outbox_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            format!("stale_replay_withheld:{}", attempt.receipt_id()),
            ROUTING.session_key.map(str::to_string),
            None
        )
    );
    reopened.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn enqueue_or_reference_failure_rolls_back_hold_and_notice_pg() {
    for table in ["message_outbox", "intake_outbox"] {
        let (db, pool) = fixture().await;
        let attempt = start(&pool, "301").await;
        let before = snapshot(&pool, attempt.receipt_id()).await;
        reject(&pool, table).await;
        let result = write::withhold_and_notify(
            &pool,
            &attempt,
            "activity",
            &serde_json::json!({"partial_body":"captured"}),
            ROUTING,
        )
        .await;
        assert!(result.is_err(), "{table}: fault must be reached");
        assert_eq!(
            snapshot(&pool, attempt.receipt_id()).await,
            before,
            "{table}: both writes must roll back"
        );
        sqlx::raw_sql(AssertSqlSafe(match table {
            "message_outbox" => "DROP TRIGGER reject_notice ON message_outbox",
            _ => "DROP TRIGGER reject_notice ON intake_outbox",
        }))
        .execute(&pool)
        .await
        .unwrap();
        let result = write::withhold_and_notify(
            &pool,
            &attempt,
            "activity",
            &serde_json::json!({"partial_body":"captured"}),
            ROUTING,
        )
        .await
        .unwrap();
        assert!(
            result.outbox_id > 0,
            "retry after rollback must publish one event"
        );
        assert_eq!(snapshot(&pool, attempt.receipt_id()).await.2, 1);
        pool.close().await;
        db.drop().await;
    }
}

#[tokio::test]
async fn recovery_enqueue_failure_keeps_original_tuple_and_delivery_custody_pg() {
    for table in ["message_outbox", "intake_outbox"] {
        let (db, pool) = fixture().await;
        let attempt = start(&pool, "recovery-rollback").await;
        write::withhold(
            &pool,
            &attempt,
            "activity",
            &serde_json::json!({"captured":"kept"}),
        )
        .await
        .unwrap();
        let before = snapshot(&pool, attempt.receipt_id()).await;
        reject(&pool, table).await;
        assert!(
            write::recover_hold_notice(
                &pool,
                attempt.receipt_id(),
                "claude",
                "123456789",
                None,
                None,
                ROUTING
            )
            .await
            .is_err()
        );
        assert_eq!(snapshot(&pool, attempt.receipt_id()).await, before);
        sqlx::raw_sql(AssertSqlSafe(match table {
            "message_outbox" => "DROP TRIGGER reject_notice ON message_outbox",
            _ => "DROP TRIGGER reject_notice ON intake_outbox",
        }))
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            write::recover_hold_notice(
                &pool,
                attempt.receipt_id(),
                "claude",
                "123456789",
                None,
                None,
                ROUTING
            )
            .await
            .is_ok()
        );
        assert_eq!(snapshot(&pool, attempt.receipt_id()).await.2, 1);
        pool.close().await;
        db.drop().await;
    }
}
