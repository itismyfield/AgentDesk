//! #8280: one recorded process resume per execution, however many turns deliver its proof.
use super::*;

#[tokio::test]
async fn a_process_resume_delivered_again_records_one_lifecycle_row_per_execution_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(4_794_021);
    let keys = (Some("key"), None);
    // The attempt whose row stayed Pending recorded its resume; its re-entry delivers it again.
    let first = ("provider-session-1", "nonce-a");
    assert!(record_process_resume_once(Some(&pool), channel, "turn-1", keys, first).await);
    assert!(!record_process_resume_once(Some(&pool), channel, "turn-2", keys, first).await);
    // A later real resume is another execution and is recorded.
    let later = ("provider-session-1", "nonce-b");
    assert!(record_process_resume_once(Some(&pool), channel, "turn-3", keys, later).await);
    let nonces: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT details_json->>'executionNonce' FROM turn_lifecycle_events
         WHERE channel_id = $1 AND kind = 'session_resumed' ORDER BY id",
    )
    .bind(channel.get().to_string())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(nonces, [Some("nonce-a".into()), Some("nonce-b".into())]);
    pool.close().await;
    db.drop().await;
}

// A delivery whose duplicate check cannot read the existing rows, while its insert still could,
// records nothing: it is retried by a later delivery instead of becoming a second restore.
#[tokio::test]
async fn a_process_resume_whose_check_fails_records_no_second_row_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let channel = ChannelId::new(4_794_022);
    let (keys, resume) = ((Some("key"), None), ("provider-session-1", "nonce-a"));
    assert!(record_process_resume_once(Some(&pool), channel, "turn-1", keys, resume).await);
    let role = format!("lifecycle_blind_{}", uuid::Uuid::new_v4().simple());
    for sql in [
        format!("CREATE ROLE {role}"),
        format!("GRANT INSERT, SELECT (id, kind, severity) ON turn_lifecycle_events TO {role}"),
        format!("GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {role}"),
        format!("SET ROLE {role}"),
    ] {
        let sql = sqlx::AssertSqlSafe(sql); // a generated role name, no input
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let again = record_process_resume_once(Some(&pool), channel, "turn-2", keys, resume).await;
    sqlx::query("RESET ROLE").execute(&pool).await.unwrap();
    assert!(!again, "an unreadable check records nothing");
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM turn_lifecycle_events
         WHERE channel_id = $1 AND kind = 'session_resumed'",
    )
    .bind(channel.get().to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1);
    for sql in [
        format!("REVOKE ALL ON turn_lifecycle_events FROM {role}"),
        format!("REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM {role}"),
        format!("DROP ROLE {role}"),
    ] {
        let sql = sqlx::AssertSqlSafe(sql); // a generated role name, no input
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
    db.drop().await;
}
