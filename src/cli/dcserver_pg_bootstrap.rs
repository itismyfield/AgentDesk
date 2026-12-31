use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::db::postgres::{MigrationStatus, PgConnectFailure, PgConnectFailureKind};
use crate::services::cluster::node_registry;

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
    let mut attempts = 0;
    let (last_error, schema_ahead) = loop {
        attempts += 1;
        let error = match connect().await {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => {
                let config = crate::config::config_path::explicit_env()
                    .unwrap_or_else(|| "agentdesk.yaml".into());
                let path = config.display();
                break (
                    format!("Set database.enabled to true in {path} even when using DATABASE_URL."),
                    false,
                );
            }
            Err(error) => error,
        };
        log_pool_acquire_timeout(source, Some(attempts), &error);
        let schema_ahead =
            error.kind() == PgConnectFailureKind::SchemaAhead && hold_on_schema_ahead();
        if schema_ahead || attempts > MAX_RETRIES {
            break (error.to_string(), schema_ahead);
        }
        sleep(backoff_delay(attempts)).await;
    };
    Err(PgBootstrapFailure {
        last_error,
        attempts,
        schema_ahead,
    })
}

pub(crate) fn schema_ahead_hold_enabled() -> bool {
    crate::utils::env_flag(SCHEMA_AHEAD_HOLD_ENV, true)
}

pub(super) async fn check_schema() -> Result<(), String> {
    let config = crate::config::runtime_config();
    let pool = crate::services::settings::startup::connect(&config)
        .await?
        .ok_or("database disabled")?;
    let status = crate::db::postgres::migration_status(&pool).await?;
    if schema_ahead_detail(&status).is_some() {
        println!("schema_ahead");
    } else if !status.missing_from_resolved.is_empty()
        || status.applied.iter().any(|migration| !migration.success)
        || !crate::db::postgres::applied_migration_checksum_mismatch_details(&pool)
            .await?
            .is_empty()
    {
        return Err("postgres migration drift".into());
    } else {
        println!("compatible");
    }
    Ok(())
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
    super::dcserver::follow_held_binary(&watch.path);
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
    let node = config
        .cluster
        .enabled
        .then(|| node_registry::resolve_instance_id(&config.cluster));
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
        crate::services::settings::join::prepare_server(pool, &mut config).await
    })
    .await;
    if let Err(error) = initialized {
        if let Ok(status) = crate::db::postgres::migration_status(pool).await {
            if let Some(detail) = schema_ahead_detail(&status) {
                if let Some(instance_id) = node {
                    node_registry::report_schema_ahead(pool, &instance_id).await;
                }
                return Err(PgConnectFailure::schema_ahead(format!(
                    "postgres startup initialization: 옛 판이라 붙지 못함 — {detail} ({error})"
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
    fn database_url_alone_reports_the_enable_key_without_waiting() {
        let _url = crate::config::TestEnvVarGuard::set_path(
            "DATABASE_URL",
            Path::new("postgres://localhost/unused"),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            Path::new("custom setup.yaml"),
        );
        let options =
            crate::services::settings::startup::connect_options(&crate::config::Config::default())
                .unwrap();
        let (result, elapsed) = run_backoff(vec![Ok(options); MAX_RETRIES as usize + 1]);
        let failure = result.unwrap_err();
        assert_eq!(elapsed, Duration::ZERO);
        assert!(failure.exhaustion_line().contains("database.enabled"));
        assert!(failure.exhaustion_line().contains("custom setup.yaml"));
    }

    #[test]
    fn connect_retries_then_succeeds_recording_backoff() {
        let (result, elapsed) = run_backoff(vec![
            Err(PgConnectFailure::other("pool timed out")),
            Err(PgConnectFailure::other("connection refused")),
            Ok(Some(7u32)),
        ]);
        assert_eq!(result, Ok(7));
        assert_eq!(elapsed, Duration::from_secs(3));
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
        use crate::config::{ClusterRole, Config};
        use crate::services::cluster::node_registry::{list_worker_nodes, register_boot_for_tests};

        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        let mut config = Config::default();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("returning".into());
        register_boot_for_tests(&pool, &config, ClusterRole::Runner)
            .await
            .unwrap();
        let listed = || async {
            list_worker_nodes(&pool, 60)
                .await
                .unwrap()
                .into_iter()
                .find(|node| node["instance_id"] == "returning")
                .unwrap()
        };
        let before = listed().await;
        let latest = crate::db::postgres::migration_status(&pool)
            .await
            .expect("migration status")
            .resolved_versions
            .into_iter()
            .max()
            .expect("embedded migrations");

        let initialize_with_unknown = |pool: &sqlx::PgPool, version: i64| {
            let pool = pool.clone();
            let config = config.clone();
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
                initialize_postgres_for_bootstrap(&pool, config, None)
                    .await
                    .expect_err("an unknown applied migration must fail startup")
            }
        };

        let ahead = initialize_with_unknown(&pool, latest + 1).await;
        assert_eq!(ahead.kind(), PgConnectFailureKind::SchemaAhead, "{ahead}");
        let failed = listed().await;
        assert_eq!(failed["capabilities"]["startup_failure"], "schema_ahead");
        assert_eq!(failed["last_heartbeat_at"], before["last_heartbeat_at"]);
        assert_eq!(
            failed["capabilities"]["running_build"],
            before["capabilities"]["running_build"]
        );
        assert!(
            ahead.to_string().contains(&format!("[{}]", latest + 1)),
            "{ahead}"
        );

        register_boot_for_tests(&pool, &config, ClusterRole::Runner)
            .await
            .unwrap();
        assert!(listed().await["capabilities"]["startup_failure"].is_null());
        let retry_pool =
            crate::db::postgres::connect_test_pool(&pg_db.database_url, "bootstrap retry")
                .await
                .expect("connect independent bootstrap pool");
        let gap = initialize_with_unknown(&retry_pool, 0).await;
        assert_eq!(gap.kind(), PgConnectFailureKind::Other, "{gap}");
        assert!(listed().await["capabilities"]["startup_failure"].is_null());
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
