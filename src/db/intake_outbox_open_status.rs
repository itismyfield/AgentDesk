pub const INTAKE_OUTBOX_OPEN_STATUSES_SQL: &str =
    "'pending', 'claimed', 'accepted', 'spawned', 'dispatched'";

#[cfg(test)]
mod tests {
    use super::INTAKE_OUTBOX_OPEN_STATUSES_SQL;
    use crate::db::intake_outbox_status::IntakeOutboxStatus;
    use crate::db::test_postgres_db::TestPostgresDb;
    use std::collections::BTreeSet;

    fn quoted_statuses(sql: &str) -> BTreeSet<String> {
        sql.split('\'')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn migrated_open_route_fence_and_status_check_match_the_shared_statuses_pg() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let (unique, valid, key, predicate): (bool, bool, String, String) = sqlx::query_as(
            "SELECT i.indisunique, i.indisvalid,
                    pg_get_indexdef(i.indexrelid, 1, true),
                    pg_get_expr(i.indpred, i.indrelid)
               FROM pg_index i
               JOIN pg_class c ON c.oid = i.indexrelid
              WHERE c.relname = 'intake_outbox_one_open_route_per_channel'
                AND i.indrelid = 'intake_outbox'::regclass",
        )
        .fetch_one(&pool)
        .await
        .expect("read the open-route index catalog");
        assert!(
            unique && valid,
            "the open-route fence must be a valid unique index"
        );
        assert_eq!(
            key, "channel_id",
            "the fence admits one open row per channel"
        );
        assert_eq!(
            quoted_statuses(&predicate),
            quoted_statuses(INTAKE_OUTBOX_OPEN_STATUSES_SQL),
            "fence predicate {predicate} must cover exactly the shared open statuses"
        );

        let check: String = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
              WHERE conrelid = 'intake_outbox'::regclass
                AND conname = 'intake_outbox_status_check'",
        )
        .fetch_one(&pool)
        .await
        .expect("read the status CHECK");
        let typed: BTreeSet<String> = IntakeOutboxStatus::ALL
            .into_iter()
            .map(|status| status.as_str().to_owned())
            .collect();
        assert_eq!(quoted_statuses(&check), typed, "status CHECK {check}");

        pool.close().await;
        pg_db.drop().await;
    }
}
