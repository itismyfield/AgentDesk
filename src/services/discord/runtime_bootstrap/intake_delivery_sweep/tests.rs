use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::intake_outbox_delivery_proof::settle_unknown_by_operator;
use crate::db::intake_outbox_status::IntakeOutboxStatus;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use tokio::time::{Duration as TokioDuration, timeout};

const D: IntakeOutboxStatus = IntakeOutboxStatus::Dispatched;
const S: IntakeOutboxStatus = IntakeOutboxStatus::Spawned;
const U: IntakeOutboxStatus = IntakeOutboxStatus::Unknown;

async fn setup() -> (TestPostgresDb, PgPool) {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate().await;
    (database, pool)
}

async fn finish(database: TestPostgresDb, pool: PgPool) {
    pool.close().await;
    database.drop().await;
}

fn cutoffs(now: DateTime<Utc>) -> SweepCutoffs {
    SweepCutoffs {
        dispatched: now - Duration::minutes(30),
        spawned: now - Duration::minutes(30),
        heartbeat_fresh: now - Duration::seconds(30),
    }
}

async fn seed(
    pool: &PgPool,
    key: &str,
    status: IntakeOutboxStatus,
    at: Option<DateTime<Utc>>,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO public.intake_outbox(
           target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,
           request_owner_id,user_text,turn_kind,agent_id,status,claim_owner,
           spawned_at,dispatched_at)
         VALUES('worker','leader',$1,$1,'user','hello','standard','agent',$2,
                'dispatch-worker',$3,CASE WHEN $2='dispatched' THEN $3 ELSE NULL END)
         RETURNING id",
    )
    .bind(key)
    .bind(status)
    .bind(at)
    .fetch_one(pool)
    .await
    .expect("seed intake row")
}

async fn status(pool: &PgPool, id: i64) -> IntakeOutboxStatus {
    sqlx::query_scalar("SELECT status FROM public.intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("read intake status")
}

async fn seed_clocked(
    pool: &PgPool,
    key: &str,
    status: IntakeOutboxStatus,
    at: DateTime<Utc>,
) -> i64 {
    seed(pool, key, status, Some(at)).await
}

async fn seed_inflight(
    pool: &PgPool,
    channel: &str,
    heartbeat: Option<DateTime<Utc>>,
    active_dispatch_id: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO public.sessions(session_key,status,active_dispatch_id,last_heartbeat,channel_id)
         VALUES($1,'turn_active',$3,$2,$1)",
    )
    .bind(channel)
    .bind(heartbeat)
    .bind(active_dispatch_id)
    .execute(pool)
    .await
    .expect("seed durable inflight signal");
}

async fn lock_intake_row(pool: &PgPool, id: i64) -> sqlx::Transaction<'_, sqlx::Postgres> {
    let mut transaction = pool.begin().await.expect("begin intake row lock");
    sqlx::query("SELECT id FROM public.intake_outbox WHERE id=$1 FOR UPDATE")
        .bind(id)
        .execute(&mut *transaction)
        .await
        .expect("lock intake row");
    transaction
}

async fn wait_for_blocked_on(pool: &PgPool, holder_pid: i32, expected: i64) {
    timeout(TokioDuration::from_secs(5), async {
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT count(*)::bigint FROM pg_stat_activity a
                  WHERE $1 = ANY(pg_blocking_pids(a.pid))",
            )
            .bind(holder_pid)
            .fetch_one(pool)
            .await
            .expect("observe blocked sweep settlement");
            if blocked >= expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("sweep reaches locked terminal CAS");
}

async fn wait_for_spawned_settlement_waiters(pool: &PgPool, expected: i64) {
    timeout(TokioDuration::from_secs(5), async {
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT count(*)::bigint FROM pg_stat_activity
                  WHERE wait_event_type = 'Lock'
                    AND query LIKE 'SELECT id FROM public.intake_outbox%'
                    AND query LIKE '%status = ''spawned'' FOR UPDATE%'",
            )
            .fetch_one(pool)
            .await
            .expect("observe concurrent sweep settlement waiters");
            if blocked >= expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both sweeps reach the locked spawned settlement");
}

#[derive(Clone)]
struct TestLogWriter {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl Write for TestLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn settlement_case(row_status: IntakeOutboxStatus, key: &str) {
    let (db, pool) = setup().await;
    let now = Utc::now();
    let id = seed_clocked(&pool, key, row_status, now - Duration::hours(1)).await;
    let stats = sweep_once(&pool, cutoffs(now), 200).await.unwrap();
    assert_eq!(stats.settled, 1);
    assert_eq!(status(&pool, id).await, U);
    finish(db, pool).await;
}

async fn operator_settle_has_no_child(status_value: IntakeOutboxStatus, key: &str) {
    let (db, pool) = setup().await;
    let id = seed_clocked(&pool, key, status_value, Utc::now()).await;
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM public.intake_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    assert!(
        settle_unknown_by_operator(&mut tx, id, status_value, "operator")
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM public.intake_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((before, after, status(&pool, id).await), (1, 1, U));
    finish(db, pool).await;
}

#[tokio::test]
async fn sweep_skips_live_interactive_turn_without_dispatch_binding_pg() {
    let (db, pool) = setup().await;
    let now = Utc::now();
    let id = seed_clocked(&pool, "live", S, now - Duration::hours(1)).await;
    seed_inflight(&pool, "live", Some(now), None).await;
    let stats = sweep_once(&pool, cutoffs(now), 200).await.unwrap();
    assert_eq!((stats.settled, stats.skipped_live), (0, 1));
    assert_eq!(status(&pool, id).await, S);
    finish(db, pool).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sweep_once_calls_have_one_terminal_winner_pg() {
    let (db, pool) = setup().await;
    let now = Utc::now();
    let id = seed_clocked(&pool, "concurrent-sweeps", S, now - Duration::hours(1)).await;
    let holder = lock_intake_row(&pool, id).await;
    let first_pool = pool.clone();
    let second_pool = pool.clone();
    let first =
        tokio::spawn(async move { sweep_once(&first_pool, cutoffs(now), 200).await.unwrap() });
    let second =
        tokio::spawn(async move { sweep_once(&second_pool, cutoffs(now), 200).await.unwrap() });
    wait_for_spawned_settlement_waiters(&pool, 2).await;
    holder.rollback().await.unwrap();
    let (first, second) = tokio::join!(first, second);
    assert_eq!(first.unwrap().settled + second.unwrap().settled, 1);
    assert_eq!(status(&pool, id).await, U);
    finish(db, pool).await;
}
