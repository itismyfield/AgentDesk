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
