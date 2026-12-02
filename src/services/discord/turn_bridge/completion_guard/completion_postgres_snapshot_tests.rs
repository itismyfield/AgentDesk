use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::db::auto_queue::test_support::TestPostgresDb;

fn database_yaml(database_url: &str) -> String {
    let url = url::Url::parse(database_url).unwrap();
    serde_yaml::to_string(&serde_json::json!({"database": {
        "enabled": true, "host": url.host_str().unwrap(), "port": url.port().unwrap_or(5432),
        "dbname": url.path().trim_start_matches('/'), "user": url.username(),
        "password": url.password(), "pool_max": 1, "foreground_reserve": 0
    }}))
    .unwrap()
}

#[test]
fn runtime_completion_uses_installed_database_pg() {
    isolated(|| {
        let fixture = Fixture::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let db = rt.block_on(TestPostgresDb::create());
        let expected = url::Url::parse(&db.database_url)
            .unwrap()
            .path()
            .trim_start_matches('/')
            .to_owned();
        fixture.install(
            &database_yaml(&db.database_url),
            "database: {enabled: false}",
        );
        let actual = with_runtime_postgres_result(|pool| {
            Box::pin(async move {
                let result = sqlx::query_scalar::<_, String>("SELECT current_database()")
                    .fetch_one(&pool)
                    .await
                    .map_err(|error| error.to_string());
                pool.close().await;
                result
            })
        })
        .unwrap();
        assert_eq!(actual, expected);
        fixture.reload();
        let error = with_runtime_postgres_result(|_| Box::pin(async { Ok(()) })).unwrap_err();
        assert_eq!(error, "postgres is not configured");
        rt.block_on(db.drop());
    });
}
