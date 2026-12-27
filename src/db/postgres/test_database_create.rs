use super::*;
use sqlx::AssertSqlSafe as SafeSql;
use test_db_reclaim::{mark_test_database, pause_at, pending_database_name, server_now_unix};

pub async fn create_test_database(
    admin_url: &str,
    database_name: &str,
    label: &str,
) -> Result<(), String> {
    create(admin_url, database_name, None, label).await
}

pub(in crate::db) async fn clone_test_database(
    admin_url: &str,
    database_name: &str,
    template: &str,
    label: &str,
) -> Result<(), String> {
    create(admin_url, database_name, Some(template), label).await
}

#[allow(clippy::await_holding_lock)]
async fn create(
    admin_url: &str,
    database_name: &str,
    template: Option<&str>,
    label: &str,
) -> Result<(), String> {
    let _guard = lock_test_setup();
    let result = async {
        let admin_options = parse_test_postgres_options(admin_url, &format!("{label} admin"))?;
        if let Some(template) = template {
            let key = test_database_registry_key(&admin_options, template);
            let owned = test_database_owners()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&key);
            if !owned || !is_safe_test_database_name(template) {
                return Err(format!(
                    "{label} cannot clone an unowned test database: {template}"
                ));
            }
        }
        let admin_pool = connect_test_pool_with_options(
            admin_options.clone(),
            &format!("{label} admin"),
            TEST_POSTGRES_ADMIN_POOL_MAX_CONNECTIONS,
        )
        .await?;
        test_db_reclaim::reclaim_once_per_process(&admin_pool, label).await;
        let create_result = create_marked(&admin_pool, database_name, template, label).await;

        if let Err(error) = create_result {
            if let Err(close_error) = close_test_pool(admin_pool, &format!("{label} admin")).await {
                tracing::warn!(
                    label,
                    close_error,
                    "failed to close postgres admin pool after test database create error"
                );
            }
            return Err(error);
        }

        register_test_database_ownership(&admin_options, admin_url, database_name);

        if let Err(error) = close_test_pool(admin_pool, &format!("{label} admin")).await {
            best_effort_drop_owned_test_database(&admin_options, database_name, label).await;
            return Err(error);
        }
        Ok(())
    }
    .await;
    require_pg_guard(result)
}

async fn create_marked(
    admin_pool: &PgPool,
    database_name: &str,
    template: Option<&str>,
    label: &str,
) -> Result<(), String> {
    let created_at = server_now_unix(admin_pool).await?;
    let pending = pending_database_name(created_at);
    let mut sql = format!("CREATE DATABASE \"{pending}\"");
    if let Some(template) = template {
        sql.push_str(&format!(" TEMPLATE \"{template}\""));
    }
    run_test_postgres_sqlx_op(
        &format!("{label} create postgres test db {database_name}"),
        sqlx::query(SafeSql(sql)).execute(admin_pool),
    )
    .await?;
    pause_at("after_create", &pending);
    let finished = async {
        mark_test_database(admin_pool, &pending, created_at, label).await?;
        pause_at("after_comment", &pending);
        let quoted_name = database_name.replace('"', "\"\"");
        let sql = format!("ALTER DATABASE \"{pending}\" RENAME TO \"{quoted_name}\"");
        run_test_postgres_sqlx_op(
            &format!("{label} rename postgres test db {database_name}"),
            sqlx::query(SafeSql(sql)).execute(admin_pool),
        )
        .await
        .map(|_| ())
    }
    .await;
    if finished.is_err() {
        let sql = format!("DROP DATABASE IF EXISTS \"{pending}\"");
        let dropped = run_test_postgres_sqlx_op(
            &format!("{label} drop pending postgres test db {pending}"),
            sqlx::query(SafeSql(sql)).execute(admin_pool),
        )
        .await;
        if let Err(error) = dropped {
            tracing::warn!(label, error, "left pending postgres test db for the sweep");
        }
    } else {
        pause_at("after_rename", database_name);
    }
    finished
}
