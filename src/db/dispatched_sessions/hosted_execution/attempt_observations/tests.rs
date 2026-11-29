use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;

#[tokio::test]
async fn attempt_observations_dedupe_replay_by_row_nonce_and_fact_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let stamp = Utc::now();
    let before = Attempt::new(7, "n1");
    before
        .append(&pool, Fact::CreateUnconfirmed, stamp)
        .await
        .unwrap();

    let recovered = Attempt::new(7, "n1");
    let later = stamp + chrono::Duration::seconds(5);
    let (repeated, new) = tokio::join!(
        recovered.append(&pool, Fact::CreateUnconfirmed, later),
        recovered.append(&pool, Fact::LocationRecorded, later)
    );
    repeated.unwrap();
    new.unwrap();
    for other in [Attempt::new(7, "n2"), Attempt::new(8, "n1")] {
        other
            .append(&pool, Fact::CreateUnconfirmed, later)
            .await
            .unwrap();
    }

    let stored: Vec<(i64, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT session_row_id, execution_nonce, fact, observed_at
         FROM hosted_execution_attempt_observations ORDER BY session_row_id, execution_nonce, fact",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 4);
    assert_eq!(stored[0].0, 7);
    assert_eq!(stored[0].1, "n1");
    assert_eq!(stored[0].2, "create_unconfirmed");
    assert_eq!(stored[0].3.timestamp_micros(), stamp.timestamp_micros());
    assert_eq!(stored[1].2, "location_recorded");
    assert_eq!((stored[2].0, stored[2].1.as_str()), (7, "n2"));
    assert_eq!((stored[3].0, stored[3].1.as_str()), (8, "n1"));
    pool.close().await;
    db.drop().await;
}
