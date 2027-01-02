use super::*;
use crate::db::decision_forums::{ForumState, store};
use crate::db::test_postgres_db::TestPostgresDb;

fn age(forums: &Forums) {
    let mut read = forums.0.lock().unwrap();
    read.as_mut().unwrap().0 = Instant::now();
}

#[tokio::test(flavor = "current_thread")]
async fn decision_forum_guard_knows_ready_and_configured_forums_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ready = |id: &str| ForumState::Ready(id.to_string());
    store(&pool, 1, 10, "decision", &ready("8211001"))
        .await
        .unwrap();
    store(&pool, 1, 11, "decision", &ForumState::CreateMayHaveSent)
        .await
        .unwrap();
    store(&pool, 1, 12, "decision", &ForumState::Failed("403".into()))
        .await
        .unwrap();
    let mut config = DecisionsConfig::default();
    config
        .quiet_forums_by_category
        .insert("13".into(), "8211002".into());
    store(&pool, 1, 10, "replacement", &ready("8211005"))
        .await
        .unwrap();
    assert!(
        store(&pool, 2, 16, "other guild", &ready("8211001"))
            .await
            .is_err()
    );
    let preserved: (String,String)=sqlx::query_as("SELECT guild_id,category_id FROM decision_forums WHERE forum_id='8211001' AND state='ready'").fetch_one(&pool).await.unwrap();
    assert_eq!(preserved, ("1".to_string(), "@old:8211001".to_string()));
    let forums = Forums::default();
    let guarded = [
        (8_211_001, true),
        (8_211_002, true),
        (8_211_005, true),
        (10, false),
        (11, false),
        (8_211_999, false),
    ];
    for (parent, expected) in guarded {
        let answer = forums.contains(Some(&pool), &config, parent).await;
        assert_eq!(answer, expected, "{parent}");
    }
    store(&pool, 1, 14, "decision", &ready("8211003"))
        .await
        .unwrap();
    assert!(!forums.contains(Some(&pool), &config, 8_211_003).await);
    age(&forums);
    assert!(forums.contains(Some(&pool), &config, 8_211_003).await);
    pool.close().await;
    age(&forums);
    assert!(forums.contains(Some(&pool), &config, 8_211_001).await);
    assert!(!forums.contains(Some(&pool), &config, 8_211_999).await);
    let unread = Forums::default();
    assert!(unread.contains(Some(&pool), &config, 8_211_002).await);
    assert!(!unread.contains(Some(&pool), &config, 8_211_001).await);
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn decision_forum_guard_takes_a_newly_configured_forum_at_once_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ready = ForumState::Ready("8211001".into());
    store(&pool, 1, 10, "decision", &ready).await.unwrap();
    let forums = Forums::default();
    let before = DecisionsConfig::default();
    assert!(!forums.contains(Some(&pool), &before, 8_211_004).await);
    let mut after = before.clone();
    after
        .quiet_forums_by_category
        .insert("15".into(), "8211004".into());
    assert!(forums.contains(Some(&pool), &after, 8_211_004).await);
    pool.close().await;
    age(&forums);
    assert!(forums.contains(Some(&pool), &after, 8_211_004).await);
    assert!(forums.contains(Some(&pool), &after, 8_211_001).await);
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn decision_forum_store_reclaims_archived_forum_on_rollback_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ready = |id: &str| ForumState::Ready(id.to_string());
    store(&pool, 1, 10, "decision", &ready("8211001"))
        .await
        .unwrap();
    store(&pool, 1, 10, "replacement", &ready("8211005"))
        .await
        .unwrap();
    store(&pool, 1, 10, "decision", &ready("8211001"))
        .await
        .unwrap();
    assert!(
        store(&pool, 2, 16, "other guild", &ready("8211005"))
            .await
            .is_err()
    );
    assert!(
        store(&pool, 1, 16, "other active slot", &ready("8211001"))
            .await
            .is_err()
    );
    let forums = Forums::default();
    let config = DecisionsConfig::default();
    assert!(forums.contains(Some(&pool), &config, 8_211_001).await);
    assert!(forums.contains(Some(&pool), &config, 8_211_005).await);
    db.drop().await;
}
