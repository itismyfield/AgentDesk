use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};
use uuid::Uuid;

pub(crate) struct StorePgFixture {
    pub(crate) pool: PgPool,
    admin: PgConnection,
    schema: String,
}

impl StorePgFixture {
    pub(crate) async fn connect_test_pool(migration: &'static str) -> Self {
        let base = std::env::var("POSTGRES_TEST_DATABASE_URL_BASE")
            .expect("store PG tests require an explicit fixture URL");
        let url = url::Url::parse(&base).expect("parse store test PostgreSQL URL");
        assert!(
            url.host_str().is_some() && url.port().is_some(),
            "store test PostgreSQL URL must specify a host and port"
        );
        let database =
            std::env::var("POSTGRES_TEST_ADMIN_DB").unwrap_or_else(|_| "postgres".into());
        let options = base
            .parse::<PgConnectOptions>()
            .expect("parse store test PostgreSQL options")
            .database(&database);
        let mut admin = PgConnection::connect_with(&options)
            .await
            .expect("connect to store test PostgreSQL");
        // The schema identifier contains only the fixed prefix and UUID hex.
        let schema = format!("adk_store_test_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&mut admin)
            .await
            .expect("create isolated store test schema");
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(
                options.options([("search_path", schema.as_str()), ("lock_timeout", "2s")]),
            )
            .await
            .expect("connect pool to isolated store test schema");
        sqlx::raw_sql(migration)
            .execute(&pool)
            .await
            .expect("apply store repository migration");
        Self {
            pool,
            admin,
            schema,
        }
    }

    pub(crate) async fn close(mut self) {
        self.pool.close().await;
        sqlx::query(AssertSqlSafe(format!(
            "DROP SCHEMA {} CASCADE",
            self.schema
        )))
        .execute(&mut self.admin)
        .await
        .expect("drop isolated store test schema");
    }
}
