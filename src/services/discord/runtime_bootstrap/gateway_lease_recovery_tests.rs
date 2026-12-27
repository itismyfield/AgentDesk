use super::gateway_lease_recovery::{
    PROMOTION_HANDOFF_CAP, PromotionHandoffOutcome, STANDBY_PROMOTION, StandbyPromotionAttempt,
    StandbyPromotionState, TerminalProof, attempt_clean_standby_promotion,
    follow_promotion_handoff_chain, gateway_lease_application_name_for,
    recover_cancelled_promotion, restart_file_nonce, restart_request_artifact_path,
    standby_until_fenced, terminal_proof, try_create_restart_marker, wait_for_promotion_handoff,
};
use crate::services::discord::ProviderKind;

fn age_artifact(path: &std::path::Path) {
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(1_700_000_000, 0))
        .expect("age restart artifact");
}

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

#[tokio::test(start_paused = true)]
async fn proven_standby_promotion_survives_the_exact_follow_deadline() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    for (artifact, expected) in [
        ("restart_cancelled.a", PromotionHandoffOutcome::Cancelled),
        ("restart_persisted.a", PromotionHandoffOutcome::Committed),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("restart_pending"), "nonce=a\n").unwrap();
        let mut followed = std::pin::pin!(follow_promotion_handoff_chain(root.path(), "a".into()));
        poll_fn(|context| {
            assert!(followed.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;
        tokio::time::advance(PROMOTION_HANDOFF_CAP).await;
        std::fs::write(root.path().join(artifact), "nonce=a\n").unwrap();
        assert_eq!(followed.await, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn fenced_standby_promotion_wakes_both_provider_retries_without_acquisition() {
    use crate::services::cluster::intake_worker_capabilities::{
        GatewayCandidate, capabilities_with_runtime_state,
    };
    use crate::services::discord::shared_state::gateway_lease_diagnostics::{
        Diagnostics, LeaseResult,
    };

    let (promotion, mut claude) = tokio::sync::watch::channel(StandbyPromotionState::InProgress);
    let mut codex = promotion.subscribe();
    let token = "fixture-fenced-promotion";
    let claude_candidate = GatewayCandidate::register("claude", token);
    let codex_candidate = GatewayCandidate::register("codex", token);
    let advertised = |provider: &str| {
        capabilities_with_runtime_state(&serde_json::json!({}))["discord_gateway_candidates"]
            [provider]
            .as_array()
            .is_some_and(|tokens| tokens.iter().any(|value| value.as_str() == Some(token)))
    };
    assert!(advertised("claude") && advertised("codex"));
    let claude_diagnostics = Diagnostics::default();
    let codex_diagnostics = Diagnostics::default();
    let started = tokio::time::Instant::now();
    let blocking_retry = || tokio::time::sleep(std::time::Duration::from_secs(30));
    tokio::join!(
        standby_until_fenced(
            &mut claude,
            &claude_diagnostics,
            claude_candidate,
            blocking_retry()
        ),
        standby_until_fenced(
            &mut codex,
            &codex_diagnostics,
            codex_candidate,
            blocking_retry()
        ),
        async {
            promotion.send_replace(StandbyPromotionState::FencedUnproved);
        },
    );
    assert_eq!(started.elapsed(), std::time::Duration::ZERO);
    assert_eq!(
        claude_diagnostics.projection().last_result,
        Some(LeaseResult::Err)
    );
    assert_eq!(
        codex_diagnostics.projection().last_result,
        Some(LeaseResult::Err)
    );
    assert!(!advertised("claude") && !advertised("codex"));
}

#[tokio::test(start_paused = true)]
async fn unresolved_standby_promotion_stops_following_without_clearing_the_marker() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("restart_pending");
    std::fs::write(&path, "nonce=a\nsource=deploy\n").unwrap();
    let started = tokio::time::Instant::now();
    let followed = follow_promotion_handoff_chain(root.path(), "a".into());
    let (outcome, ()) = tokio::join!(followed, tokio::time::advance(PROMOTION_HANDOFF_CAP));
    assert_eq!(outcome, PromotionHandoffOutcome::Unproved);
    assert_eq!(started.elapsed(), PROMOTION_HANDOFF_CAP);
    assert_eq!(
        restart_file_nonce(root.path(), "restart_pending").as_deref(),
        Some("a")
    );
}

#[tokio::test]
async fn committed_owned_handoff_returns_true_and_preserves_every_runtime_fence_pg() {
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION.send_replace(StandbyPromotionState::Idle);
    let fixture = PromotionFixture::new("committed owned promotion handoff pg").await;
    let root = fixture.root.path().to_path_buf();
    let acknowledge = tokio::spawn(async move {
        let nonce = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(nonce) = restart_file_nonce(&root, "restart_pending") {
                    let request = std::fs::read_to_string(root.join("restart_pending"))
                        .expect("read owned promotion request");
                    assert!(
                        request
                            .lines()
                            .any(|line| line == "reason=gateway_standby_promotion")
                    );
                    assert!(request.lines().any(|line| line == "provider=claude"));
                    break nonce;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("promotion publishes its restart marker");
        std::fs::write(
            root.join(format!("restart_persisted.{nonce}")),
            format!("nonce={nonce}\nsource=test-deploy\n"),
        )
        .expect("identity-bound persisted acknowledgement");
        nonce
    });

    let promoted = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        attempt_clean_standby_promotion(
            &fixture.shared(),
            &ProviderKind::Claude,
            fixture.lease("committed owned promotion handoff pg").await,
        ),
    )
    .await
    .expect("owned promotion handoff resolves");
    let nonce = acknowledge.await.expect("acknowledgement task joins");

    assert_eq!(promoted, StandbyPromotionAttempt::Committed);
    assert_eq!(
        restart_file_nonce(fixture.root.path(), "restart_pending").as_deref(),
        Some(nonce.as_str())
    );
    fixture.assert_fenced();
    assert_eq!(
        *STANDBY_PROMOTION.borrow(),
        StandbyPromotionState::InProgress
    );
    STANDBY_PROMOTION.send_replace(StandbyPromotionState::Idle);
    fixture.close("committed owned promotion handoff pg").await;
}

#[tokio::test]
async fn missing_existing_persisted_artifact_returns_false_and_reopens_every_runtime_fence_pg() {
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION.send_replace(StandbyPromotionState::Idle);
    let fixture = PromotionFixture::new("missing existing persisted artifact pg").await;
    let existing_nonce = "deploy-cancelled";
    std::fs::write(
        fixture.root.path().join("restart_pending"),
        format!("nonce={existing_nonce}\nsource=deploy\n"),
    )
    .expect("existing restart owner marker");
    std::fs::write(
        fixture
            .root
            .path()
            .join(format!("restart_cancelled.{existing_nonce}")),
        format!("nonce={existing_nonce}\nsource=deploy\n"),
    )
    .expect("identity-bound cancellation acknowledgement");

    let promoted = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        attempt_clean_standby_promotion(
            &fixture.shared(),
            &ProviderKind::Claude,
            fixture
                .lease("missing existing persisted artifact pg")
                .await,
        ),
    )
    .await
    .expect("cancelled promotion handoff resolves");

    assert_eq!(promoted, StandbyPromotionAttempt::Retry);
    assert_eq!(
        terminal_proof(fixture.root.path(), existing_nonce),
        TerminalProof::Absent
    );
    fixture.assert_recovered();
    assert_eq!(*STANDBY_PROMOTION.borrow(), StandbyPromotionState::Idle);
    fixture
        .close("missing existing persisted artifact pg")
        .await;
}

#[tokio::test]
async fn promotion_owner_recovers_all_runtimes_when_cancel_precedes_first_poll_tick() {
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION.send_replace(StandbyPromotionState::InProgress);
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
    assert_eq!(*STANDBY_PROMOTION.borrow(), StandbyPromotionState::Idle);
}

#[tokio::test(start_paused = true)]
async fn supersession_chain_keeps_owner_until_final_cancel_and_recovers_all_runtimes() {
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION.send_replace(StandbyPromotionState::InProgress);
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
    std::fs::write(root.path().join("restart_pending"), "nonce=a\n").expect("A marker");
    let root_for_owner = root.path().to_path_buf();
    let owner = tokio::spawn(async move {
        follow_promotion_handoff_chain(&root_for_owner, "a".to_string()).await
    });
    tokio::task::yield_now().await;
    std::fs::write(root.path().join("restart_pending"), "nonce=b\n").expect("B supersedes A");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        !owner.is_finished(),
        "process-wide owner must follow B rather than terminate on supersession"
    );
    std::fs::write(root.path().join("restart_pending"), "nonce=c\n").expect("C supersedes B");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(!owner.is_finished(), "owner must follow the whole chain");
    std::fs::write(root.path().join("restart_cancelled"), "nonce=c\n").expect("cancel C");
    std::fs::remove_file(root.path().join("restart_pending")).expect("remove C marker");
    assert_eq!(
        owner.await.expect("owner join"),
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
    assert_eq!(*STANDBY_PROMOTION.borrow(), StandbyPromotionState::Idle);
}

#[tokio::test]
async fn identity_terminal_proof_commits_handoff_despite_clock_regression() {
    let root = tempfile::tempdir().expect("runtime root");
    let identity = root.path().join("restart_persisted.current");
    std::fs::write(&identity, "nonce=current\nprovider=claude\n").expect("identity proof");
    age_artifact(&identity);

    assert_eq!(
        terminal_proof(root.path(), "current"),
        TerminalProof::Proven
    );
    assert_eq!(
        wait_for_promotion_handoff(root.path(), "current").await,
        PromotionHandoffOutcome::Committed
    );
    assert!(
        identity.exists(),
        "respawned binary must preserve external barrier ack"
    );
}

#[test]
fn marker_creation_links_a_complete_body_under_both_names() {
    let root = tempfile::tempdir().expect("runtime root");
    let body = "nonce=promotion-a\nreason=gateway_standby_promotion\n";
    assert!(try_create_restart_marker(root.path(), "promotion-a", body).expect("acquire lease"));

    let identity = root.path().join("restart_pending.promotion-a");
    let canonical = root.path().join("restart_pending");
    for path in [&identity, &canonical] {
        assert_eq!(
            std::fs::read_to_string(path).expect("marker body"),
            body,
            "both names must resolve to the complete staged body"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(&identity).expect("identity meta").ino(),
            std::fs::metadata(&canonical).expect("canonical meta").ino(),
            "the canonical lease is a hard link of the identity name"
        );
    }
    assert!(
        !std::fs::read_dir(root.path())
            .expect("scan root")
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".restart_")),
        "no staging residue may survive a successful claim"
    );
}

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

#[tokio::test]
async fn gateway_lease_keeps_live_session_despite_stale_worker_record_pg() {
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &root.path().join("config.yaml"),
    );
    let _lifecycle = crate::db::postgres::lock_test_lifecycle();
    let base = crate::db::postgres::postgres_test_database_url_base()
        .expect("POSTGRES_TEST_DATABASE_URL_BASE required for the gateway orphan holder PG test"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
    let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "postgres".to_string());
    let admin_url = format!("{base}/{admin_db}");
    let database_name = format!("agentdesk_gateway_reap_{}", uuid::Uuid::new_v4().simple());
    crate::db::postgres::create_test_database(
        &admin_url,
        &database_name,
        "gateway orphan holder pg",
    )
    .await
    .unwrap_or_else(|error| panic!("gateway orphan holder pg: create test database: {error}"));
    let database_url = format!("{base}/{database_name}");
    let pool = crate::db::postgres::connect_test_pool_and_migrate(
        &database_url,
        "gateway orphan holder pg",
    )
    .await
    .expect("connect isolated gateway reap database");

    let instance_id = &format!("node:east:{}", "x".repeat(120));
    let mut disk = crate::config::Config::default();
    disk.data.dir = root.path().join("data");
    disk.cluster.instance_id = Some("unpublished-disk-node".into());
    crate::config::save_to_path(&root.path().join("config.yaml"), &disk).unwrap();
    let mut live = disk;
    live.cluster.instance_id = Some(instance_id.clone());
    live.cluster.gateway_lease_idle_expiry_secs = 2;
    crate::config_live_reload::install(live);
    let dcserver_pid = std::process::id() as i32;
    sqlx::query(
        "INSERT INTO worker_nodes (
             instance_id, process_id, role, effective_role, status, last_heartbeat_at
         ) VALUES ($1, $2, 'auto', 'worker', 'offline', NOW() - INTERVAL '1 minute')",
    )
    .bind(instance_id)
    .bind(dcserver_pid)
    .execute(&pool)
    .await
    .expect("seed stale worker node");

    let holder_name =
        gateway_lease_application_name_for(instance_id, dcserver_pid as u32, "claude");
    assert!(holder_name.len() <= 63);
    let provider = ProviderKind::Claude;
    let token = "discord_07b0678c094a5d91";
    let mut holder =
        super::gateway_lease::try_acquire_discord_gateway_lease(&pool, token, &provider)
            .await
            .unwrap()
            .expect("initial gateway");
    let (expired, ..) = holder.fence();
    let backend_pid = holder.session().pid;
    let stored_name: String =
        sqlx::query_scalar("SELECT application_name FROM pg_stat_activity WHERE pid = $1")
            .bind(backend_pid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_name, holder_name);
    holder.ping().await.unwrap();
    assert!(
        super::gateway_lease::try_acquire_discord_gateway_lease(&pool, token, &provider)
            .await
            .unwrap()
            .is_none(),
        "an offline worker row cannot displace a live gateway session",
    );

    let timeout = std::time::Duration::from_secs(8);
    let mut successor = tokio::time::timeout(timeout, async {
        loop {
            if let Some(lease) =
                super::gateway_lease::try_acquire_discord_gateway_lease(&pool, token, &provider)
                    .await
                    .unwrap()
            {
                break lease;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("expired heartbeat frees the original PostgreSQL lock");
    assert!(successor.fence().0 > expired);
    assert!(holder.ping().await.is_err());
    assert!(holder.unlock().await.is_err());
    successor.ping().await.unwrap();
    assert!(
        super::gateway_lease::try_acquire_discord_gateway_lease(&pool, token, &provider)
            .await
            .unwrap()
            .is_none()
    );
    successor.unlock().await.unwrap();
    crate::db::postgres::close_test_pool(pool, "gateway orphan holder pg")
        .await
        .unwrap();
    crate::db::postgres::drop_test_database(&admin_url, &database_name, "gateway orphan holder pg")
        .await
        .unwrap();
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

#[tokio::test]
async fn promotion_cancel_keeps_the_writer_incarnation_pg() {
    use super::shutdown::home_lifecycle_tests::{eventually, hosted};
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    const CH: u64 = 9_300_000_000_000_111;
    let _flag = PROMOTION_FLAG_LOCK.lock().await;
    STANDBY_PROMOTION.send_replace(StandbyPromotionState::Idle);
    let label = "promotion cancel keeps the writer pg";
    let fixture = PromotionFixture::new(label).await;
    let _candidates =
        crate::services::tui_o::cutover::test_override::force_candidates(&[(CH, ClaudeTui)]);
    let hosted = hosted(&[CH], &[]);
    let generation = hosted.handles[0].generation();
    let mut writers: Vec<_> = hosted
        .handles
        .into_iter()
        .map(|writer| (writer.generation(), writer.into_detached()))
        .collect();
    assert!(
        eventually(20, || hosted.ready.accepts(CH)).await,
        "the writer takes work"
    );
    let incarnation = || (hosted.ready.hosted_by(CH), hosted.ready.accepts(CH));
    let before = incarnation();
    assert_eq!(before.0, Some(generation));
    let existing_nonce = "deploy-cancelled-writer";
    let marker = format!("nonce={existing_nonce}\nsource=deploy\n");
    std::fs::write(fixture.root.path().join("restart_pending"), &marker).unwrap();
    let cancelled = format!("restart_cancelled.{existing_nonce}");
    std::fs::write(fixture.root.path().join(cancelled), &marker).unwrap();

    let promoted = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        attempt_clean_standby_promotion(
            &fixture.shared(),
            &ProviderKind::Claude,
            fixture.lease(label).await,
        ),
    )
    .await
    .expect("cancelled promotion handoff resolves");
    assert_eq!(promoted, StandbyPromotionAttempt::Retry);
    fixture.assert_recovered();
    assert_eq!(
        incarnation(),
        before,
        "a cancelled promotion keeps the writer"
    );
    super::deferred_restart::rollback_deferred_restart(&fixture.shared());
    assert_eq!(incarnation(), before, "a deferred rollback keeps it too");
    for (_, writer) in writers.drain(..) {
        writer.abort();
        let _ = writer.await;
    }
    fixture.close(label).await;
}

#[path = "o_writer_host_custody_tests.rs"]
mod codex_custody;
