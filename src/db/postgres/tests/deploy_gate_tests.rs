use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
use sqlx::{PgConnection, PgPool};

pub(super) async fn commit_blocking_writer(pool: &PgPool, writer: &mut PgConnection) {
    let mut migration = pool.acquire().await.expect("migration connection").detach();
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .expect("writer PID");
    let migration_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut migration)
        .await
        .expect("migration PID");
    let context = format!("auto_queue_entries lock migration={migration_pid} writer={writer_pid}");
    let waiting = poll_within(
        async || {
            let (locks, blockers): (Vec<String>, Vec<i32>) = sqlx::query_as(
                "SELECT ARRAY(SELECT mode FROM pg_locks
                WHERE pid=$1 AND locktype='relation' AND NOT granted
                  AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
                  AND relation='auto_queue_entries'::regclass),
                pg_blocking_pids($1)",
            )
            .bind(migration_pid)
            .fetch_one(pool)
            .await
            .map_err(|error| error.to_string())?;
            if !locks.is_empty() && blockers.contains(&writer_pid) {
                Ok(())
            } else {
                Err(format!("waiting locks={locks:?} blockers={blockers:?}"))
            }
        },
        WAIT_CAP,
        &context,
    );
    let migration_result = super::apply_deploy_gate_constraint(&mut migration);
    tokio::pin!(migration_result);
    tokio::select! {
        result = &mut migration_result => panic!("{context} completed before writer commit: {result:?}"),
        observed = waiting => observed.expect("migration must wait for writer"),
    }
    await_within(sqlx::query("COMMIT").execute(writer), WAIT_CAP)
        .await
        .expect("commit safe legacy writer");
    await_within(migration_result, WAIT_CAP)
        .await
        .expect("apply constraint after writer commit");
}
