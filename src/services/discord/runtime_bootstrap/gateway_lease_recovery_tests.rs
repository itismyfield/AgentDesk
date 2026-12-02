use super::gateway_lease_recovery::{
    GatewayLeaseHolder, PromotionHandoffOutcome, STANDBY_PROMOTION_IN_PROGRESS, TerminalProof,
    attempt_clean_standby_promotion, gateway_holder_is_reapable,
    gateway_lease_application_name_for,
    recover_cancelled_promotion, restart_file_nonce,
    restart_request_artifact_path, terminal_proof, try_create_restart_marker,
    wait_for_promotion_handoff,
};
use crate::services::discord::ProviderKind;

/// #5254 S1 fixture: age a restart artifact well past any plausible process
/// start so a reintroduced mtime "current lifetime" conjunction would reject it.
fn age_artifact(path: &std::path::Path) {
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(1_700_000_000, 0))
        .expect("age restart artifact");
}

/// #5185: `STANDBY_PROMOTION_IN_PROGRESS` is one process-global `AtomicBool`,
/// and the tests below both publish to it and assert on it. libtest runs them
/// on parallel threads, so a sibling's opening `store(true)` lands between this
/// test's clearing call and its closing assertion, and the assertion observes
/// `true` for a reason that has nothing to do with the code under test. That is
/// the failure the widened sweep hit as a non-reproducing flake.
///
/// Serialise only the tests that touch the flag, against each other. The rest
/// of the library suite still runs in parallel, so this costs no wall-clock
/// time and does not hide anything: a real regression in promotion recovery
/// still fails, deterministically.
///
/// A `tokio::sync::Mutex` rather than `std::sync::Mutex` because the guard is
/// held across `.await`, which the crate-wide `clippy::await_holding_lock` deny
/// forbids for std guards. It also cannot be poisoned, so a panicking holder
/// leaves no cascade behind it.
static PROMOTION_FLAG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct PromotionFixture {
    _root_env: crate::config::TestEnvVarGuard,
    _lifecycle: crate::db::postgres::PostgresTestLifecycleGuard,
    root: tempfile::TempDir,
    admin_url: String,
    database_name: String,
    pool: sqlx::PgPool,
    registry: std::sync::Arc<crate::services::discord::health::HealthRegistry>,
    runtimes: Vec<std::sync::Arc<crate::services::discord::SharedData>>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl PromotionFixture {
    async fn new(label: &str) -> Self {
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().expect("promotion runtime root");
        let root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let lifecycle = crate::db::postgres::lock_test_lifecycle();
        let base = crate::db::postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for gateway promotion PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        let admin_url = format!("{base}/{admin_db}");
        let database_name = format!(
            "agentdesk_gateway_promotion_{}",
            uuid::Uuid::new_v4().simple()
        );
        crate::db::postgres::create_test_database(&admin_url, &database_name, label)
            .await
            .unwrap_or_else(|error| panic!("{label}: create test database: {error}"));
        let database_url = format!("{base}/{database_name}");
        let pool = crate::db::postgres::connect_test_pool_and_migrate(&database_url, label)
            .await
            .expect("connect isolated promotion database");
        let registry = std::sync::Arc::new(crate::services::discord::health::HealthRegistry::new());
        let mut runtimes = Vec::new();
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            let mut runtime = crate::services::discord::make_shared_data_for_tests();
            let runtime_mut = std::sync::Arc::get_mut(&mut runtime)
                .expect("fresh runtime is uniquely owned before registry install");
            runtime_mut.provider = provider.clone();
            runtime_mut.health_registry = (&registry).into();
            registry
                .register(provider.as_str().to_string(), runtime.clone())
                .await;
            runtimes.push(runtime);
        }
        Self {
            _root_env: root_env,
            _lifecycle: lifecycle,
            root,
            admin_url,
            database_name,
            pool,
            registry,
            runtimes,
            _env_lock: env_lock,
        }
    }

    fn shared(&self) -> std::sync::Arc<crate::services::discord::SharedData> {
        self.runtimes[0].clone()
    }

    async fn lease(&self, label: &str) -> crate::db::postgres::AdvisoryLockLease {
        crate::db::postgres::AdvisoryLockLease::try_acquire(&self.pool, 91_480_260, label)
            .await
            .expect("acquire promotion test lease")
            .expect("promotion test lease available")
    }

    fn assert_fenced(&self) {
        for runtime in &self.runtimes {
            assert!(
                runtime
                    .restart
                    .intake_worker_lifecycle
                    .admission_is_fenced_for_test(),
                "committed promotion keeps every runtime admission fence closed"
            );
            assert!(
                runtime
                    .restart
                    .restart_pending
                    .load(std::sync::atomic::Ordering::Acquire),
                "committed promotion keeps every runtime restart-pending flag set"
            );
        }
    }

    fn assert_recovered(&self) {
        for runtime in &self.runtimes {
            assert!(
                !runtime
                    .restart
                    .intake_worker_lifecycle
                    .admission_is_fenced_for_test(),
                "cancelled promotion reopens every runtime admission fence"
            );
            assert!(
                !runtime
                    .restart
                    .restart_pending
                    .load(std::sync::atomic::Ordering::Acquire),
                "cancelled promotion clears every runtime restart-pending flag"
            );
        }
    }

    async fn close(self, label: &str) {
        drop(self.registry);
        crate::db::postgres::close_test_pool(self.pool, label)
            .await
            .expect("close promotion test pool");
        crate::db::postgres::drop_test_database(&self.admin_url, &self.database_name, label)
            .await
            .expect("drop promotion test database");
    }
}

#[tokio::test]
async fn committed_existing_handoff_returns_true_and_preserves_every_runtime_fence_pg() {
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION_IN_PROGRESS.store(false, std::sync::atomic::Ordering::SeqCst);
    let fixture = PromotionFixture::new("committed existing promotion handoff pg").await;
    let existing_nonce = "deploy-existing";
    std::fs::write(
        fixture.root.path().join("restart_pending"),
        format!("nonce={existing_nonce}\nsource=deploy\n"),
    )
    .expect("existing restart owner marker");
    std::fs::write(
        fixture
            .root
            .path()
            .join(format!("restart_persisted.{existing_nonce}")),
        format!("nonce={existing_nonce}\nsource=deploy\n"),
    )
    .expect("identity-bound persisted acknowledgement");

    let promoted = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        attempt_clean_standby_promotion(
            &fixture.shared(),
            &ProviderKind::Claude,
            fixture
                .lease("committed existing promotion handoff pg")
                .await,
        ),
    )
    .await
    .expect("existing promotion handoff resolves");

    assert!(promoted, "identity-bound Committed handoff returns true");
    fixture.assert_fenced();
    assert_eq!(
        restart_file_nonce(fixture.root.path(), "restart_pending").as_deref(),
        Some(existing_nonce)
    );
    assert!(
        std::fs::read_dir(fixture.root.path())
            .expect("list promotion runtime root")
            .filter_map(Result::ok)
            .all(|entry| !entry
                .file_name()
                .to_string_lossy()
                .starts_with("restart_pending.")),
        "refused promotion removes its own identity marker"
    );
    assert!(!STANDBY_PROMOTION_IN_PROGRESS.load(std::sync::atomic::Ordering::Acquire));
    fixture
        .close("committed existing promotion handoff pg")
        .await;
}

#[tokio::test]
async fn promotion_owner_recovers_all_runtimes_when_cancel_precedes_first_poll_tick() {
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION_IN_PROGRESS.store(true, std::sync::atomic::Ordering::SeqCst);
    let runtime_a = crate::services::discord::make_shared_data_for_tests();
    let runtime_b = crate::services::discord::make_shared_data_for_tests();
    let runtimes = vec![runtime_a.clone(), runtime_b.clone()];
    for runtime in &runtimes {
        runtime.restart.intake_worker_lifecycle.fence_admission();
        runtime
            .restart
            .restart_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "promotion-missed-by-pollers";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\nreason=gateway_standby_promotion\n"),
    )
    .expect("promotion marker");
    // clear_restart_drain_mode publishes cancellation then removes the marker;
    // model that entire handoff before a provider poller gets its first tick.
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("promotion cancellation");
    std::fs::remove_file(root.path().join("restart_pending")).expect("remove marker");

    assert_eq!(
        wait_for_promotion_handoff(root.path(), nonce).await,
        PromotionHandoffOutcome::Cancelled
    );
    recover_cancelled_promotion(&runtimes);

    for runtime in runtimes {
        assert!(
            !runtime
                .restart
                .intake_worker_lifecycle
                .admission_is_fenced_for_test()
        );
        assert!(
            !runtime
                .restart
                .restart_pending
                .load(std::sync::atomic::Ordering::Acquire)
        );
    }
    assert!(!STANDBY_PROMOTION_IN_PROGRESS.load(std::sync::atomic::Ordering::Acquire));
}

/// #5254 [r2]-4 / M12: a terminal artifact carrying somebody else's nonce is
/// not evidence about our request, however fresh its mtime is — and the retired
/// lifetime gate answered "current" for exactly these files.
#[tokio::test]
async fn foreign_nonce_terminal_artifact_does_not_mask_our_cancellation() {
    let root = tempfile::tempdir().expect("runtime root");
    for name in ["restart_persisted", "restart_persisted.someone-else"] {
        std::fs::write(root.path().join(name), "nonce=someone-else\n").expect("foreign commit");
    }
    assert_eq!(
        terminal_proof(root.path(), "current"),
        TerminalProof::Absent
    );

    std::fs::write(root.path().join("restart_cancelled"), "nonce=current\n")
        .expect("our cancellation");
    assert_eq!(
        wait_for_promotion_handoff(root.path(), "current").await,
        PromotionHandoffOutcome::Cancelled
    );
}

/// #5254 §2-3 / [r3]-4 / M-N3: the charset gate is not line-anchored. Both
/// `x\n../escape` and the charset-clean-per-line `x\nescape` must be refused; a
/// `grep -Eqx`-shaped gate passes both of them, because it succeeds on any one
/// matching line and the leading `x` line matches on its own.
#[test]
fn nonce_charset_gate_refuses_smuggled_newlines_and_builds_no_path() {
    let root = tempfile::tempdir().expect("runtime root");
    for unsafe_nonce in [
        "",
        ".",
        "..",
        "../escape",
        "x\n../escape",
        "x\nescape",
        "x\0y",
        "a b",
        "n".repeat(129).as_str(),
    ] {
        assert!(
            restart_request_artifact_path(root.path(), "restart_pending", unsafe_nonce).is_none(),
            "gate must refuse {unsafe_nonce:?}"
        );
        let error = try_create_restart_marker(root.path(), unsafe_nonce, "nonce=x\n")
            .expect_err("unsafe nonce is refused");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
    assert_eq!(
        std::fs::read_dir(root.path())
            .expect("scan root")
            .flatten()
            .count(),
        0,
        "a refused nonce must not create anything at all"
    );
    for safe_nonce in [
        uuid::Uuid::new_v4().to_string().as_str(),
        "a.b_c-d",
        "n".repeat(128).as_str(),
    ] {
        assert_eq!(
            restart_request_artifact_path(root.path(), "restart_pending", safe_nonce),
            Some(root.path().join(format!("restart_pending.{safe_nonce}"))),
        );
    }
}

/// ERRATUM §E5.2: the terminal read is three-valued and only the identity name
/// is a durability authority. R2's disposition for a demoted index observation
/// is unchanged from main — it commits the handoff, which keeps the shared fence
/// closed and stops the standby lease retry loop — and R2 asserts no durability
/// of its own. The shell deploy gate does still promote a fixed-name index
/// observation to a green verdict in this tree; S4/S5 close that, not this arm.
#[tokio::test]
async fn terminal_proof_is_three_valued_and_only_identity_is_green() {
    let root = tempfile::tempdir().expect("runtime root");
    assert_eq!(terminal_proof(root.path(), "n1"), TerminalProof::Absent);

    let index = root.path().join("restart_persisted");
    std::fs::write(&index, "nonce=n1\n").expect("legacy fixed-name publish");
    assert_eq!(
        terminal_proof(root.path(), "n1"),
        TerminalProof::LegacyIndexOnly,
        "a fixed-name-only publisher is identified, never proven"
    );
    assert_eq!(
        wait_for_promotion_handoff(root.path(), "n1").await,
        PromotionHandoffOutcome::Committed
    );

    let identity = root.path().join("restart_persisted.n2");
    std::fs::write(&identity, "nonce=n2\n").expect("identity publish");
    assert_eq!(terminal_proof(root.path(), "n2"), TerminalProof::Proven);

    // Name/body disagreement is ignored rather than trusted (D11-1).
    std::fs::write(root.path().join("restart_persisted.n3"), "nonce=n2\n")
        .expect("hand-made identity file");
    assert_eq!(terminal_proof(root.path(), "n3"), TerminalProof::Absent);
}

#[test]
fn orphan_reap_requires_named_stale_matching_worker() {
    let safe = GatewayLeaseHolder {
        pid: 42,
        application_name: gateway_lease_application_name_for("node:a", 42, "claude"),
        instance_id: Some("node:a".to_string()),
        node_status: Some("offline".to_string()),
        heartbeat_recent: Some(false),
        process_matches: Some(true),
        dcserver_pid: Some(42),
    };
    assert!(gateway_holder_is_reapable(&safe));

    for unsafe_holder in [
        GatewayLeaseHolder {
            application_name: "other-service".to_string(),
            ..safe.clone()
        },
        GatewayLeaseHolder {
            node_status: Some("online".to_string()),
            ..safe.clone()
        },
        GatewayLeaseHolder {
            heartbeat_recent: Some(true),
            ..safe.clone()
        },
        GatewayLeaseHolder {
            process_matches: Some(false),
            ..safe.clone()
        },
        GatewayLeaseHolder {
            instance_id: None,
            ..safe.clone()
        },
    ] {
        assert!(!gateway_holder_is_reapable(&unsafe_holder));
    }
}

const O_WRITER_CHILD: &str = "ADK_TEST_O_WRITER_SELF_ID";

/// The published self id is set once per process, so the case runs in a child where nothing has
/// published it yet and no instance id comes from the environment.
fn in_unpublished_child(name: &str) -> bool {
    if std::env::var_os(O_WRITER_CHILD).is_some() {
        return true;
    }
    // Without PostgreSQL the child cannot run; fail here with the reason every PG test gives.
    crate::db::postgres::postgres_test_database_url_base()
        .expect("POSTGRES_TEST_DATABASE_URL_BASE required for db::auto_queue tests");
    let root = tempfile::tempdir().unwrap();
    let qualified = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .env(O_WRITER_CHILD, "1")
        .env("AGENTDESK_ROOT_DIR", root.path())
        .env_remove("AGENTDESK_INSTANCE_ID")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
    false
}

async fn o_writer_session(pool: &sqlx::PgPool, key: &str, channel: &str, instance: &str) {
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, channel_id, instance_id)
         VALUES ($1, 'claude', 'idle', $2, $3)",
    )
    .bind(key)
    .bind(channel)
    .bind(instance)
    .execute(pool)
    .await
    .unwrap();
}

#[path = "o_writer_host_custody_tests.rs"]
mod codex_custody;
