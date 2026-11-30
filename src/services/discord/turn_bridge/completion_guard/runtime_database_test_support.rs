/// Live config whose database section points the runtime pool at the test database.
pub(in crate::services::discord) struct RuntimeDatabase {
    _live: crate::config_live_reload::TestLiveGuard,
}

impl RuntimeDatabase {
    #[cfg(unix)]
    pub(in crate::services::discord) fn after_env_lock() -> Self {
        Self {
            _live: crate::config_live_reload::test_live_guard_after_shared_test_env_lock(),
        }
    }

    /// Takes the shared test-env lock, so it must run before the test database is created.
    pub(super) fn lock() -> Self {
        Self {
            _live: crate::config_live_reload::test_live_guard(
                crate::config::test_env_lock::acquire_shared_test_env_lock(),
            ),
        }
    }

    pub(in crate::services::discord) fn install(&self, database_url: &str) {
        let url = url::Url::parse(database_url).unwrap();
        let mut config = crate::config::Config::default();
        config.database.enabled = true;
        config.database.host = url.host_str().unwrap().to_string();
        config.database.port = url.port().unwrap_or(5432);
        config.database.user = url.username().to_string();
        config.database.password = url.password().map(str::to_string);
        config.database.dbname = url.path().trim_start_matches('/').to_string();
        config.database.pool_max = 2;
        config.database.foreground_reserve = 0;
        crate::config_live_reload::install(config);
    }
}
