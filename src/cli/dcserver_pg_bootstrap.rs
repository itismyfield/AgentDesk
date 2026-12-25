use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::db::postgres::{MigrationStatus, PgConnectFailure, PgConnectFailureKind};

pub(crate) const MAX_RETRIES: u32 = 5;
pub(crate) const BACKOFF_BASE_SECS: u64 = 1;
pub(crate) const BACKOFF_CAP_SECS: u64 = 30;
pub(crate) const SCHEMA_AHEAD_HOLD_ENV: &str = "AGENTDESK_SCHEMA_AHEAD_HOLD";
const SCHEMA_AHEAD_POLL: Duration = Duration::from_secs(30);
const SCHEMA_AHEAD_REMINDER_POLLS: u64 = 20;
fn pool_acquire_timeout_diagnostic(
    timestamp: &str,
    source: &str,
    attempt: Option<u32>,
    error: &PgConnectFailure,
) -> Option<String> {
    (error.kind() == PgConnectFailureKind::PoolTimedOut).then(|| {
        format!(
            "[{timestamp}] level=ERROR event=postgres_pool_acquire_timeout source={source} attempt={} error={error}",
            attempt
                .map(|value| value.to_string())
                .unwrap_or_else(|| "n/a".to_string())
        )
    })
}

fn log_pool_acquire_timeout(source: &str, attempt: Option<u32>, error: &PgConnectFailure) {
    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if let Some(diagnostic) = pool_acquire_timeout_diagnostic(&timestamp, source, attempt, error) {
        eprintln!("  ✖ {diagnostic}");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgBootstrapFailure {
    pub last_error: String,
    pub attempts: u32,
    pub schema_ahead: bool,
}

impl PgBootstrapFailure {
    pub(crate) fn exhaustion_line(&self) -> String {
        format!(
            "PostgreSQL connect failed after {} attempt(s): {}",
            self.attempts, self.last_error
        )
    }
}

pub(crate) fn backoff_delay(retry: u32) -> Duration {
    let shift = retry.saturating_sub(1).min(63);
    let raw = BACKOFF_BASE_SECS.saturating_mul(1u64 << shift);
    Duration::from_secs(raw.min(BACKOFF_CAP_SECS))
}

pub(crate) async fn connect_with_backoff<T, C, CFut, S, SFut, H>(
    mut connect: C,
    mut sleep: S,
    mut hold_on_schema_ahead: H,
    source: &str,
) -> Result<T, PgBootstrapFailure>
where
    C: FnMut() -> CFut,
    CFut: Future<Output = Result<Option<T>, PgConnectFailure>>,
    S: FnMut(Duration) -> SFut,
    SFut: Future<Output = ()>,
    H: FnMut() -> bool,
{
    let mut last_error = String::new();
    for attempt in 0..=MAX_RETRIES {
        match connect().await {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => {
                last_error = "PostgreSQL is required for Discord HTTP runtime".to_string();
            }
            Err(error) => {
                log_pool_acquire_timeout(source, Some(attempt + 1), &error);
                last_error = error.to_string();
                if error.kind() == PgConnectFailureKind::SchemaAhead && hold_on_schema_ahead() {
                    return Err(PgBootstrapFailure {
                        last_error,
                        attempts: attempt + 1,
                        schema_ahead: true,
                    });
                }
            }
        }
        if attempt < MAX_RETRIES {
            sleep(backoff_delay(attempt + 1)).await;
        }
    }
    Err(PgBootstrapFailure {
        last_error,
        attempts: MAX_RETRIES + 1,
        schema_ahead: false,
    })
}

pub(crate) fn schema_ahead_hold_enabled() -> bool {
    crate::utils::env_flag(SCHEMA_AHEAD_HOLD_ENV, true)
}

const LAST_SEQUENTIAL_MIGRATION: i64 = 9999;

fn schema_ahead_detail(status: &MigrationStatus) -> Option<String> {
    let latest = *status.resolved_versions.iter().max()?;
    let ahead = &status.missing_from_resolved;
    let drift_ceiling = status
        .resolved_versions
        .iter()
        .copied()
        .filter(|version| *version <= LAST_SEQUENTIAL_MIGRATION)
        .max()
        .unwrap_or(0);
    if ahead.is_empty() || ahead.iter().any(|version| *version <= drift_ceiling) {
        return None;
    }
    Some(format!(
        "database has migration(s) {ahead:?} that this binary does not embed (its latest is {latest})"
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BinaryIdentity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl BinaryIdentity {
    pub(crate) fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            dev: metadata.dev(),
            #[cfg(unix)]
            ino: metadata.ino(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BinaryWatch {
    path: PathBuf,
    identity: BinaryIdentity,
}

impl BinaryWatch {
    pub(crate) fn capture_current_exe() -> Option<Self> {
        Self::capture(std::env::current_exe().ok()?)
    }

    pub(crate) fn capture(path: PathBuf) -> Option<Self> {
        let identity = BinaryIdentity::of(&path).ok()?;
        Some(Self { path, identity })
    }
}

pub(crate) async fn hold_while_schema_ahead<P, S, SFut>(
    watch: &BinaryWatch,
    detail: &str,
    mut probe: P,
    mut sleep: S,
) where
    P: FnMut(&Path) -> std::io::Result<BinaryIdentity>,
    S: FnMut(Duration) -> SFut,
    SFut: Future<Output = ()>,
{
    eprintln!(
        "  ✖ schema ahead of binary: {detail}; holding without exit until {} is replaced ({SCHEMA_AHEAD_HOLD_ENV}=0 in the launchd environment exits instead after a restart)",
        watch.path.display()
    );
    let mut polls: u64 = 0;
    loop {
        sleep(SCHEMA_AHEAD_POLL).await;
        polls += 1;
        let remind = polls % SCHEMA_AHEAD_REMINDER_POLLS == 0;
        match probe(&watch.path) {
            Ok(identity) if identity != watch.identity => {
                eprintln!(
                    "  ▸ {} was replaced; exiting so launchd starts the new binary",
                    watch.path.display()
                );
                return;
            }
            Ok(_) if remind => eprintln!("  ✖ still holding: schema ahead of binary: {detail}"),
            Err(error) if remind => eprintln!(
                "  ⚠ cannot stat {} ({error}); still holding",
                watch.path.display()
            ),
            _ => {}
        }
    }
}

pub(crate) async fn initialize_postgres_for_bootstrap(
    pool: &sqlx::PgPool,
    mut config: crate::config::Config,
    runtime_root: Option<&Path>,
) -> Result<crate::config::Config, PgConnectFailure> {
    let initialized = crate::db::postgres::with_startup_advisory_lock(pool, || async {
        crate::db::postgres::migrate(pool).await?;
        if let Some(root) = runtime_root {
            let loaded = crate::services::discord_config_audit::load_runtime_config(root)?;
            config = crate::services::discord_config_audit::audit_and_reconcile_config_with_pool(
                root, loaded, false, pool,
            )
            .await
            .config;
        }
        crate::services::settings::startup::startup_reseed_with_warmup_pool(pool, &config).await
    })
    .await;
    if let Err(error) = initialized {
        if let Ok(status) = crate::db::postgres::migration_status(pool).await {
            if let Some(detail) = schema_ahead_detail(&status) {
                return Err(PgConnectFailure::schema_ahead(format!(
                    "postgres startup initialization: {detail} ({error})"
                )));
            }
        }
        return Err(PgConnectFailure::other(format!(
            "postgres startup initialization: {error}"
        )));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_delay_follows_exponential_schedule() {
        assert_eq!(backoff_delay(1), Duration::from_secs(1));
        assert_eq!(backoff_delay(2), Duration::from_secs(2));
        assert_eq!(backoff_delay(3), Duration::from_secs(4));
        assert_eq!(backoff_delay(4), Duration::from_secs(8));
        assert_eq!(backoff_delay(5), Duration::from_secs(16));
    }

    #[test]
    fn backoff_delay_saturates_at_cap() {
        assert_eq!(backoff_delay(6), Duration::from_secs(BACKOFF_CAP_SECS));
        assert_eq!(backoff_delay(20), Duration::from_secs(BACKOFF_CAP_SECS));
        assert_eq!(
            backoff_delay(u32::MAX),
            Duration::from_secs(BACKOFF_CAP_SECS)
        );
    }

    fn run_backoff<T: Clone + 'static>(
        results: Vec<Result<Option<T>, PgConnectFailure>>,
    ) -> (Result<T, PgBootstrapFailure>, Duration) {
        run_backoff_with_hold(results, true)
    }

    fn run_backoff_with_hold<T: Clone + 'static>(
        results: Vec<Result<Option<T>, PgConnectFailure>>,
        hold: bool,
    ) -> (Result<T, PgBootstrapFailure>, Duration) {
        let mut script = results.into_iter();
        let mut elapsed = Duration::ZERO;
        let result = futures::executor::block_on(connect_with_backoff(
            || {
                let next = script
                    .next()
                    .unwrap_or_else(|| Err(PgConnectFailure::other("script exhausted")));
                async move { next }
            },
            |delay| {
                elapsed += delay;
                async {}
            },
            || hold,
            "cli::dcserver_pg_bootstrap::tests",
        ));
        (result, elapsed)
    }

    #[test]
    fn connect_returns_immediately_on_first_success() {
        let (result, elapsed) = run_backoff(vec![Ok(Some(42u32))]);
        assert_eq!(result, Ok(42));
        assert_eq!(elapsed, Duration::ZERO);
    }

    #[test]
    fn connect_retries_then_succeeds_recording_backoff() {
        let (result, elapsed) = run_backoff(vec![
            Err(PgConnectFailure::other("pool timed out")),
            Ok(None),
            Ok(Some(7u32)),
        ]);
        assert_eq!(result, Ok(7));
        assert_eq!(elapsed, Duration::from_secs(3));
    }

    #[test]
    fn connect_exhausts_budget_and_reports_last_error() {
        let (result, elapsed) = run_backoff::<u32>(vec![
            Err(PgConnectFailure::other("e1")),
            Err(PgConnectFailure::other("e2")),
            Err(PgConnectFailure::other("e3")),
            Err(PgConnectFailure::other("e4")),
            Err(PgConnectFailure::other("e5")),
            Err(PgConnectFailure::other("final boom")),
        ]);
        assert_eq!(
            result,
            Err(PgBootstrapFailure {
                last_error: "final boom".to_string(),
                attempts: 6,
                schema_ahead: false,
            })
        );
        assert_eq!(elapsed, Duration::from_secs(31));
    }

    #[test]
    fn slow_startup_timeout_exhausts_retries_and_reports_the_exit_line() {
        let failure = futures::executor::block_on(connect_with_backoff(
            || async {
                Err::<Option<u32>, _>(PgConnectFailure::from_sqlx(
                    "connect postgres startup/migrate pool",
                    sqlx::Error::PoolTimedOut,
                ))
            },
            |_delay| async {},
            || true,
            "cli::dcserver::postgres_startup_and_runtime",
        ))
        .unwrap_err();

        let line = failure.exhaustion_line();
        assert!(
            line.starts_with("PostgreSQL connect failed after 6 attempt(s): "),
            "stable exit-line prefix, got: {line}"
        );
        assert!(
            line.contains("connect postgres startup/migrate pool"),
            "exit line carries the final error, got: {line}"
        );
    }

    #[test]
    fn pool_timeout_diagnostic_includes_timestamp_source_and_attempt() {
        let pool_timeout =
            PgConnectFailure::from_sqlx("connect postgres", sqlx::Error::PoolTimedOut);
        let diagnostic = pool_acquire_timeout_diagnostic(
            "2026-07-14T12:34:56.789Z",
            "cli::dcserver::postgres_startup_and_runtime",
            Some(3),
            &pool_timeout,
        )
        .expect("pool timeout diagnostic");

        assert!(diagnostic.contains("[2026-07-14T12:34:56.789Z]"));
        assert!(diagnostic.contains("event=postgres_pool_acquire_timeout"));
        assert!(diagnostic.contains("source=cli::dcserver::postgres_startup_and_runtime"));
        assert!(diagnostic.contains("attempt=3"));
        assert!(
            pool_acquire_timeout_diagnostic(
                "2026-07-14T12:34:56.789Z",
                "cli::dcserver::postgres_startup_and_runtime",
                Some(1),
                &PgConnectFailure::other("connect postgres: connection refused")
            )
            .is_none()
        );
    }

    #[test]
    fn exhausted_ok_none_reports_required_message() {
        let (result, _) = run_backoff::<u32>(vec![
            Ok(None),
            Ok(None),
            Ok(None),
            Ok(None),
            Ok(None),
            Ok(None),
        ]);
        let failure = result.unwrap_err();
        assert_eq!(failure.attempts, 6);
        assert!(
            failure.last_error.contains("PostgreSQL is required"),
            "Ok(None) exhaustion surfaces the required-message, got: {}",
            failure.last_error
        );
    }

    fn schema_ahead_failure() -> PgConnectFailure {
        PgConnectFailure::schema_ahead("database has migration(s) [136] newer than 135")
    }

    #[test]
    fn a_schema_ahead_failure_stops_at_once_only_while_the_hold_is_on() {
        let (result, elapsed) =
            run_backoff_with_hold::<u32>(vec![Err(schema_ahead_failure())], true);
        let failure = result.unwrap_err();
        assert!(failure.schema_ahead, "hold on: {failure:?}");
        assert_eq!(failure.attempts, 1);
        assert_eq!(elapsed, Duration::ZERO);

        let (result, elapsed) =
            run_backoff_with_hold::<u32>(vec![Err(schema_ahead_failure()); 6], false);
        let failure = result.unwrap_err();
        assert!(!failure.schema_ahead, "hold off: {failure:?}");
        assert_eq!(failure.attempts, 6);
        assert_eq!(elapsed, Duration::from_secs(31));
    }

    fn status(resolved: &[i64], missing: &[i64]) -> MigrationStatus {
        MigrationStatus {
            applied: Vec::new(),
            resolved_versions: resolved.to_vec(),
            missing_from_resolved: missing.to_vec(),
            pending_versions: Vec::new(),
        }
    }

    #[test]
    fn schema_ahead_needs_every_unknown_version_past_the_latest() {
        assert!(schema_ahead_detail(&status(&[1, 2, 3], &[4, 5])).is_some());
        assert!(schema_ahead_detail(&status(&[1, 2, 3], &[0, 4])).is_none());
        assert!(schema_ahead_detail(&status(&[1, 2, 3], &[])).is_none());
        assert!(schema_ahead_detail(&status(&[], &[4])).is_none());
    }

    #[test]
    fn a_timestamp_migration_merged_late_is_ahead_even_below_the_latest() {
        let resolved = [255, 20261222233000];
        assert!(schema_ahead_detail(&status(&resolved, &[20261222120000])).is_some());
        assert!(schema_ahead_detail(&status(&resolved, &[254])).is_none());
        assert!(schema_ahead_detail(&status(&resolved, &[254, 20261222120000])).is_none());
    }

    #[test]
    fn a_new_sequential_migration_is_ahead_of_a_binary_with_timestamps() {
        let resolved: Vec<i64> = (1..=255).chain([20261222233000]).collect();
        assert!(schema_ahead_detail(&status(&resolved, &[256])).is_some());
        assert!(schema_ahead_detail(&status(&resolved, &[256, 20261222120000])).is_some());
        assert!(schema_ahead_detail(&status(&resolved, &[100])).is_none());
        assert!(schema_ahead_detail(&status(&resolved, &[100, 256])).is_none());
    }

    fn rename_over(path: &Path, bytes: &[u8]) {
        let staged = path.with_extension("staged");
        std::fs::write(&staged, bytes).expect("write staged binary");
        filetime::set_file_mtime(
            &staged,
            filetime::FileTime::from_unix_time(1_600_000_002, 0),
        )
        .expect("set replacement timestamp");
        std::fs::rename(&staged, path).expect("rename staged binary over the install path");
    }

    fn initial_binary(path: &Path) {
        std::fs::write(path, b"old-binary").expect("write binary");
        filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(1_600_000_000, 0))
            .expect("set initial timestamp");
    }

    fn metadata_only(identity: BinaryIdentity) -> BinaryIdentity {
        #[cfg(unix)]
        {
            BinaryIdentity {
                dev: 0,
                ino: 0,
                ..identity
            }
        }
        #[cfg(not(unix))]
        {
            identity
        }
    }

    async fn hold_returns_within_an_hour(watch: &BinaryWatch) -> bool {
        tokio::time::timeout(
            Duration::from_secs(3600),
            hold_while_schema_ahead(watch, "ahead", BinaryIdentity::of, tokio::time::sleep),
        )
        .await
        .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn hold_ends_only_when_the_install_path_holds_a_new_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agentdesk");
        initial_binary(&path);
        let watch = BinaryWatch::capture(path.clone()).expect("capture");

        assert!(
            !hold_returns_within_an_hour(&watch).await,
            "unchanged file must keep holding"
        );

        std::fs::remove_file(&path).expect("remove binary");
        assert!(
            !hold_returns_within_an_hour(&watch).await,
            "a missing path is not a replacement"
        );

        rename_over(&path, b"new-binary");
        assert!(
            hold_returns_within_an_hour(&watch).await,
            "a renamed-in binary ends the hold"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn hold_ends_for_a_binary_replaced_before_it_started() {
        for metadata_fallback in [false, true] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("agentdesk");
            initial_binary(&path);
            let mut watch = BinaryWatch::capture(path.clone()).expect("capture");
            if metadata_fallback {
                watch.identity = metadata_only(watch.identity);
            }
            rename_over(&path, b"new-binary");
            let probe = |path: &Path| {
                BinaryIdentity::of(path).map(|identity| {
                    if metadata_fallback {
                        metadata_only(identity)
                    } else {
                        identity
                    }
                })
            };
            assert!(
                tokio::time::timeout(
                    Duration::from_secs(3600),
                    hold_while_schema_ahead(&watch, "ahead", probe, tokio::time::sleep),
                )
                .await
                .is_ok(),
                "replacement must end the hold, metadata fallback={metadata_fallback}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_initialization_reports_a_database_ahead_of_the_binary_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let latest = crate::db::postgres::migration_status(&pool)
            .await
            .expect("migration status")
            .resolved_versions
            .into_iter()
            .max()
            .expect("embedded migrations");

        let initialize_with_unknown = |pool: &sqlx::PgPool, version: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "DELETE FROM _sqlx_migrations WHERE description = 'unknown to this binary'",
                )
                .execute(&pool)
                .await
                .expect("clear unknown row");
                sqlx::query(
                    "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
                     VALUES ($1, 'unknown to this binary', TRUE, '\\x00'::bytea, 0)",
                )
                .bind(version)
                .execute(&pool)
                .await
                .expect("insert unknown migration row");
                initialize_postgres_for_bootstrap(&pool, crate::config::Config::default(), None)
                    .await
                    .expect_err("an unknown applied migration must fail startup")
            }
        };

        let ahead = initialize_with_unknown(&pool, latest + 1).await;
        assert_eq!(ahead.kind(), PgConnectFailureKind::SchemaAhead, "{ahead}");
        assert!(
            ahead.to_string().contains(&format!("[{}]", latest + 1)),
            "{ahead}"
        );

        let retry_pool =
            crate::db::postgres::connect_test_pool(&pg_db.database_url, "bootstrap retry")
                .await
                .expect("connect independent bootstrap pool");
        let gap = initialize_with_unknown(&retry_pool, 0).await;
        assert_eq!(gap.kind(), PgConnectFailureKind::Other, "{gap}");
        assert!(
            gap.to_string().contains(
                "migration 0 was previously applied but is missing in the resolved migrations"
            ),
            "{gap}"
        );

        retry_pool.close().await;
        pool.close().await;
        pg_db.drop().await;
    }
}
