use super::{POSTGRES_MIGRATOR, run_test_postgres_sqlx_op};
use sqlx::PgPool;
use std::sync::OnceLock;

const TEMPLATE_PREFIX: &str = "agentdesk_tpl_";
const OTHER_TEMPLATE_KEEP_SECS: i64 = 24 * 60 * 60;

fn current_prefix() -> &'static str {
    static PREFIX: OnceLock<String> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let mut checksums = blake3::Hasher::new();
        for migration in POSTGRES_MIGRATOR.iter() {
            checksums.update(&migration.version.to_be_bytes());
            checksums.update(&migration.checksum);
        }
        format!("{TEMPLATE_PREFIX}{}_", &checksums.finalize().to_hex()[..16])
    })
}

pub(super) fn new_name() -> String {
    format!("{}{}", current_prefix(), uuid::Uuid::new_v4().simple())
}

pub(super) fn is_kept(database_name: &str, created_at_unix: Option<i64>, now_unix: i64) -> bool {
    database_name.starts_with(current_prefix())
        || (database_name.starts_with(TEMPLATE_PREFIX)
            && created_at_unix.is_some_and(|at| now_unix - at < OTHER_TEMPLATE_KEEP_SECS))
}

pub(super) async fn find(admin_pool: &PgPool, label: &str) -> Result<Option<String>, String> {
    run_test_postgres_sqlx_op(
        &format!("{label} find migrated postgres template"),
        sqlx::query_scalar(
            "SELECT datname::text FROM pg_database
             WHERE starts_with(datname, $1) AND NOT datallowconn AND datconnlimit = -1
               AND pg_get_userbyid(datdba) = current_user
             ORDER BY datname LIMIT 1",
        )
        .bind(current_prefix())
        .fetch_optional(admin_pool),
    )
    .await
}
