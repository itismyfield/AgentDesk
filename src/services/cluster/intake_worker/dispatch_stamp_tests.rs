use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;

static COUNTER_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn worker_mark_done_false_on_missing_row_is_a_divergence_pg() {
    let _counter_guard = COUNTER_TEST_LOCK.lock().await;
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    let counters = mark_done_miss_counters();
    let divergence_before = counters.divergence.load(Ordering::Relaxed);

    classify_mark_done_miss(&pool, i64::MAX, "missing", "missing").await;

    assert_eq!(
        counters.divergence.load(Ordering::Relaxed),
        divergence_before + 1
    );

    pool.close().await;
    database.drop().await;
}
