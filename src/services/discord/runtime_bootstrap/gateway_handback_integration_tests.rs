use super::gateway_handback_breaker::GatewayHandbackBreaker;
use super::gateway_lease::{
    GatewayLeaseAcquisition, try_acquire_discord_gateway_lease, try_acquire_observing_handback,
};
use super::*;
use crate::db::postgres;
use crate::test_support::wait::{WAIT_CAP, await_within, join_within};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

#[path = "gateway_handback_mock.rs"]
pub(super) mod mock;

const TOKEN: &str = "discord_7465737467617465";
const LABEL: &str = "gateway handback integration";

struct Fixture {
    _root: tempfile::TempDir,
    config: crate::config::Config,
    pool: sqlx::PgPool,
    admin: String,
    database: String,
    _paths: [crate::config::TestEnvVarGuard; 2],
    _lifecycle: postgres::PostgresTestLifecycleGuard,
    _environment: crate::config_live_reload::TestLiveGuard,
}

impl Fixture {
    async fn new() -> Self {
        Self::build(tempfile::tempdir().unwrap(), None).await
    }

    /// Joins a database another process created; the root sits under `parent` so it can read it.
    async fn attach(parent: &std::path::Path, database: String) -> Self {
        Self::build(tempfile::tempdir_in(parent).unwrap(), Some(database)).await
    }

    async fn build(root: tempfile::TempDir, existing: Option<String>) -> Self {
        let environment = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let owns_database = existing.is_none();
        let config_path = root.path().join("agentdesk.yaml");
        let paths = [
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root.path(),
            ),
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_CONFIG",
                &config_path,
            ),
        ];
        let lifecycle = postgres::lock_test_lifecycle();
        let base = postgres::postgres_test_database_url_base()
            .expect("POSTGRES_TEST_DATABASE_URL_BASE required for gateway handback PG tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
        let admin = format!(
            "{base}/{}",
            std::env::var("POSTGRES_TEST_ADMIN_DB").unwrap_or_else(|_| "postgres".into())
        );
        let database = match existing {
            Some(database) => database,
            None => {
                let database = format!("agentdesk_handback_{}", uuid::Uuid::new_v4().simple());
                postgres::create_test_database(&admin, &database, LABEL)
                    .await
                    .unwrap();
                database
            }
        };
        let pool = postgres::connect_test_pool_and_migrate(&format!("{base}/{database}"), LABEL)
            .await
            .unwrap();
        let mut config = crate::config::Config::default();
        config.data.dir = root.path().join("data");
        config.cluster.enabled = true;
        config.cluster.instance_id = Some("backup".into());
        config.cluster.gateway_preferred_instance_id = Some("home".into());
        config.cluster.lease_ttl_secs = 600;
        config.cluster.gateway_yield_grace_secs = 5;
        crate::config::save_to_path(&config_path, &config).unwrap();
        crate::config_live_reload::install(config.clone());
        if owns_database {
            sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at) VALUES ('home','online',NOW())")
                .execute(&pool).await.unwrap();
        }
        Self {
            _root: root,
            config,
            pool,
            admin,
            database,
            _paths: paths,
            _lifecycle: lifecycle,
            _environment: environment,
        }
    }

    fn breaker(&self) -> GatewayHandbackBreaker {
        GatewayHandbackBreaker::for_owner("claude", TOKEN)
    }

    async fn advertise(&self, waiting: bool) {
        let providers: Vec<&str> = if waiting { vec!["claude"] } else { vec![] };
        sqlx::query("UPDATE worker_nodes SET capabilities=$1,last_heartbeat_at=NOW() WHERE instance_id='home'")
            .bind(json!({"discord_gateway":{"waiting_providers":providers}})).execute(&self.pool).await.unwrap();
    }

    async fn publish_waiter(&self) -> bool {
        self.publish_waiter_for("claude").await
    }

    async fn publish_waiter_for(&self, provider: &str) -> bool {
        crate::services::cluster::node_registry::refresh_worker_node_runtime_capabilities(
            &self.pool, "home",
        )
        .await
        .unwrap();
        let capabilities: serde_json::Value =
            sqlx::query_scalar("SELECT capabilities FROM worker_nodes WHERE instance_id='home'")
                .fetch_one(&self.pool)
                .await
                .unwrap();
        crate::services::cluster::node_registry::node_awaits_gateway(
            &json!({"capabilities": capabilities}),
            provider,
        )
    }

    async fn acquire(
        &self,
        shared: &Arc<SharedData>,
        breaker: &mut GatewayHandbackBreaker,
    ) -> GatewayLeaseOutcome {
        run_bot_acquire_gateway_lease(
            shared,
            TOKEN,
            &ProviderKind::Claude,
            &Arc::new(AtomicUsize::new(0)),
            &Arc::new(AtomicBool::new(true)),
            &Arc::new(health::HealthRegistry::new()),
            0,
            breaker,
        )
        .await
    }

    async fn backup(&self) -> Running {
        let shared = super::super::make_shared_data_for_tests_with_storage(Some(self.pool.clone()));
        let mut breaker = self.breaker();
        let GatewayLeaseOutcome::Proceed(Some(acquired)) =
            self.acquire(&shared, &mut breaker).await
        else {
            panic!("backup acquires lease")
        };
        Running::start(shared, acquired, Some(breaker)).await
    }

    async fn holder(&self) -> Option<i32> {
        sqlx::query_scalar("SELECT pid FROM pg_locks WHERE locktype='advisory' AND granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database())")
            .fetch_optional(&self.pool).await.unwrap()
    }

    async fn unlock_observation(&self) -> (Instant, Instant) {
        tokio::time::timeout(Duration::from_secs(25), async {
            let mut last = Instant::now();
            loop {
                let start = Instant::now();
                if self.holder().await.is_none() {
                    return (last, Instant::now());
                }
                last = start;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("production keepalive releases the lease")
    }

    async fn ticks(&self, count: usize) {
        let pid = self.holder().await.unwrap();
        let mut previous = String::new();
        for _ in 0..count {
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let stamp: Option<String> = sqlx::query_scalar("SELECT query_start::text FROM pg_stat_activity WHERE pid=$1 AND query='SELECT 1'")
                        .bind(pid).fetch_optional(&self.pool).await.unwrap();
                    if let Some(stamp) = stamp.filter(|stamp| *stamp != previous) { previous = stamp; break; }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }).await.expect("lease keepalive must continue while gateway serves");
        }
    }

    async fn close(self) {
        postgres::close_test_pool(self.pool, LABEL).await.unwrap();
        postgres::drop_test_database(&self.admin, &self.database, LABEL)
            .await
            .unwrap();
    }
}

struct Running {
    shared: Arc<SharedData>,
    manager: Arc<serenity::gateway::ShardManager>,
    backend: tokio::task::JoinHandle<()>,
    server: tokio::task::JoinHandle<()>,
    events: mock::Events,
    _held: Option<postgres::AdvisoryLockLease>,
}

impl Running {
    async fn start(
        shared: Arc<SharedData>,
        acquired: GatewayLeaseAcquisition,
        breaker: Option<GatewayHandbackBreaker>,
    ) -> Self {
        let (client, events, server) = mock::client().await;
        let manager = client.shard_manager.clone();
        let (lease_task, held) = match breaker {
            Some(breaker) => (
                Some(run_bot_spawn_gateway_lease_keepalive(
                    acquired.lease,
                    &shared,
                    &ProviderKind::Claude,
                    TOKEN.into(),
                    manager.clone(),
                    breaker,
                )),
                None,
            ),
            None => (None, Some(acquired.lease)),
        };
        let backend = tokio::spawn(async move {
            run_bot_run_gateway_backend(
                client,
                &ProviderKind::Claude,
                acquired.waiter,
                lease_task,
                Arc::new(AtomicUsize::new(0)),
                Arc::new(AtomicBool::new(true)),
                Arc::new(health::HealthRegistry::new()),
                0,
            )
            .await;
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while events.ready.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("real client.start dispatches mock READY");
        shared.bot_connected.store(true, Ordering::SeqCst);
        Self {
            shared,
            manager,
            backend,
            server,
            events,
            _held: held,
        }
    }

    async fn ended(&mut self) {
        tokio::time::timeout(Duration::from_secs(10), &mut self.backend)
            .await
            .expect("backend exits after shard shutdown")
            .unwrap();
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.backend.abort();
        self.server.abort();
    }
}

#[tokio::test]
async fn observed_acquisition_settles_each_pending_handback_pg() {
    let fixture = Fixture::new().await;
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let mut breaker = fixture.breaker();
    for _ in 0..3 {
        let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
            .await
            .unwrap()
            .unwrap();
        assert!(breaker.record_yield());
        assert!(matches!(
            fixture.acquire(&shared, &mut breaker).await,
            GatewayLeaseOutcome::Standby
        ));
        assert!(!breaker.suppressed());
        home.unlock().await.unwrap();
    }
    for _ in 0..2 {
        assert!(breaker.record_yield());
        let GatewayLeaseOutcome::Proceed(Some(acquired)) =
            fixture.acquire(&shared, &mut breaker).await
        else {
            panic!("empty handback must be reacquired")
        };
        acquired.lease.unlock().await.unwrap();
    }
    assert!(breaker.suppressed());
    fixture.close().await;
}

#[tokio::test]
async fn empty_handbacks_survive_restart_then_suppression_keeps_serving_and_self_fences_pg() {
    let (fixture, _keepalive_tick) = mock::fast_keepalive_fixture().await;
    let grace_secs = fixture.config.cluster.gateway_yield_grace_secs;
    let mut running = fixture.backup().await;
    fixture.advertise(true).await;
    for repetition in 1..=2 {
        let (before_unlock, after_unlock) = fixture.unlock_observation().await;
        running.ended().await;
        drop(running);
        // The exiting process disposes its self-fence request before launchd relaunches it.
        let root = crate::config::runtime_root().expect("fixture runtime root");
        let nonce = super::gateway_lease_recovery::restart_file_nonce(&root, "restart_pending")
            .expect("self-fence publishes a restart request");
        super::deferred_restart::identity_safe_dispose_restart_marker(&root, &nonce);
        let reacquire_started = Instant::now();
        running = fixture.backup().await;
        assert!(reacquire_started.elapsed() >= Duration::from_secs(grace_secs));
        let ready_at = running.events.ready_at.lock().unwrap().unwrap();
        println!(
            "handback={repetition} observed_unlock_to_mock_READY_ms={}..{} restart=fresh_SharedData grace_config_secs={grace_secs}",
            ready_at.duration_since(after_unlock).as_millis(),
            ready_at.duration_since(before_unlock).as_millis()
        );
    }
    assert!(fixture.breaker().suppressed());
    let standby = await_within(
        fixture.acquire(&running.shared, &mut fixture.breaker()),
        WAIT_CAP,
    )
    .await;
    assert!(matches!(standby, GatewayLeaseOutcome::Standby));
    let before = running.events.messages.load(Ordering::SeqCst);
    mock::observe_serving(&fixture, &running, before).await;
    assert!(!running.backend.is_finished());
    assert!(running.events.messages.load(Ordering::SeqCst) > before);
    let pid = fixture.holder().await.unwrap();
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let foreign = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(lease) =
                try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
                    .await
                    .unwrap()
            {
                break lease;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("terminated isolated lease becomes available");
    tokio::time::timeout(Duration::from_secs(25), async {
        while !running.backend.is_finished() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("suppression must not bypass split-brain self-fence");
    running.ended().await;
    assert!(!running.shared.bot_connected.load(Ordering::SeqCst));
    foreign.unlock().await.unwrap();
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn backend_exit_removes_home_waiter_until_live_home_takes_handback_pg() {
    let fixture = Fixture::new().await;
    let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    let mut preferred = fixture.config.clone();
    preferred.cluster.instance_id = Some("home".into());
    let config_path = fixture._root.path().join("agentdesk.yaml");
    crate::config::save_to_path(&config_path, &preferred).unwrap();
    crate::config_live_reload::install(preferred);
    let waiting_shared =
        super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let mut breaker = fixture.breaker();
    let waiting = tokio::spawn(async move {
        run_bot_acquire_gateway_lease(
            &waiting_shared,
            TOKEN,
            &ProviderKind::Claude,
            &Arc::new(AtomicUsize::new(0)),
            &Arc::new(AtomicBool::new(true)),
            &Arc::new(health::HealthRegistry::new()),
            0,
            &mut breaker,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !fixture.publish_waiter().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("preferred acquisition publishes a live waiter");
    waiting.abort();
    assert!(matches!(waiting.await, Err(error) if error.is_cancelled()));
    assert!(
        !fixture.publish_waiter().await,
        "cancelled acquisition clears the heartbeat waiter"
    );
    home.unlock().await.unwrap();
    let home_shared =
        super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let GatewayLeaseOutcome::Proceed(Some(acquired)) =
        fixture.acquire(&home_shared, &mut fixture.breaker()).await
    else {
        panic!("preferred home acquires the released lease")
    };
    crate::config::save_to_path(&config_path, &fixture.config).unwrap();
    crate::config_live_reload::install(fixture.config.clone());
    let mut running = Running::start(home_shared, acquired, None).await;
    assert!(fixture.publish_waiter().await);
    running.manager.shutdown_all().await;
    running.ended().await;
    running._held.take().unwrap().unlock().await.unwrap();
    drop(running);
    assert!(
        !fixture.publish_waiter().await,
        "backend exit clears the heartbeat waiter"
    );
    let mut backup = fixture.backup().await;
    fixture.ticks(2).await;
    assert!(!backup.backend.is_finished());
    let waiter = GatewayWaiterGuard::new("claude");
    assert!(fixture.publish_waiter().await);
    fixture.unlock_observation().await;
    let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    backup.ended().await;
    let holder = backup.shared.restart.gateway_lease_diagnostics.projection();
    assert_eq!(holder.holder, None, "a yielded lease is not shown as held");
    let outcome = try_acquire_observing_handback(
        &fixture.pool,
        TOKEN,
        &ProviderKind::Claude,
        &mut fixture.breaker(),
        &Default::default(),
    )
    .await
    .unwrap();
    assert!(
        outcome.is_none(),
        "backup is standby after the live home acquires"
    );
    assert!(
        !fixture.breaker().suppressed(),
        "consumed handback must not trip breaker"
    );
    home.unlock().await.unwrap();
    drop(waiter);
    drop(backup);
    fixture.close().await;
}

/// A cancelled drain must leave the serving gateway holding its lease.
#[tokio::test]
async fn cancelled_deferred_restart_keeps_the_serving_holders_lease_pg() {
    let fixture = Fixture::new().await;
    fixture.advertise(false).await;
    let backup = fixture.backup().await;
    fixture.ticks(1).await;
    // What the deferred-restart poller publishes when a restart request appears.
    backup.shared.restart.legacy_deferred_begin();
    // Give the keepalive one full interval to react, however it reacts.
    let observed = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if fixture.holder().await.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    // The restart request is cancelled: the runtime stays up and must keep serving.
    backup.shared.restart.legacy_deferred_rollback();
    assert!(
        !backup.backend.is_finished(),
        "backend keeps serving across a cancelled restart"
    );
    assert!(
        observed.is_err() && fixture.holder().await.is_some(),
        "a cancelled deferred restart must leave the serving gateway holding its lease"
    );
    fixture.ticks(1).await;
    assert!(
        try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
            .await
            .unwrap()
            .is_none(),
        "a peer must not take the lease from a gateway that is still serving"
    );
    drop(backup);
    fixture.close().await;
}

impl Fixture {
    async fn preferred(&self) -> (Arc<SharedData>, GatewayLeaseAcquisition) {
        self.save_config(|config| config.cluster.instance_id = Some("home".into()));
        let shared = super::super::make_shared_data_for_tests_with_storage(Some(self.pool.clone()));
        let GatewayLeaseOutcome::Proceed(Some(acquired)) =
            self.acquire(&shared, &mut self.breaker()).await
        else {
            panic!("preferred home acquires the released lease")
        };
        (shared, acquired)
    }

    fn empty_handbacks(&self) -> usize {
        let path = self
            ._root
            .path()
            .join("gateway_handback_breaker/claude-7465737467617465.json");
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["empty"]
                .as_array()
                .unwrap()
                .len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => panic!("read test breaker state: {error}"),
        }
    }

    fn save_config(&self, edit: impl FnOnce(&mut crate::config::Config)) {
        let mut config = self.config.clone();
        edit(&mut config);
        crate::config::save_to_path(&self._root.path().join("agentdesk.yaml"), &config).unwrap();
        crate::config_live_reload::install(config);
    }

    /// Persists a timed handback hold ending `secs` from now and returns the written bytes.
    fn hold_handbacks_for(&self, secs: u64) -> Vec<u8> {
        let until = chrono::Utc::now().timestamp() as u64 + secs;
        let path = self
            ._root
            .path()
            .join("gateway_handback_breaker/claude-7465737467617465.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let state = json!({"pending": null, "empty": [], "activations": [], "suppress_until": until, "manual": false});
        let bytes = serde_json::to_vec(&state).unwrap();
        std::fs::write(path, &bytes).unwrap();
        bytes
    }

    async fn peer_takes_lease_within(&self, within: Duration) -> postgres::AdvisoryLockLease {
        tokio::time::timeout(within, async {
            loop {
                if let Some(lease) =
                    try_acquire_discord_gateway_lease(&self.pool, TOKEN, &ProviderKind::Claude)
                        .await
                        .unwrap()
                {
                    break lease;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the idle holder session expires and frees the lease")
    }
}

#[tokio::test]
async fn cancelled_deferred_restart_produces_zero_empty_handbacks_pg() {
    let fixture = Fixture::new().await;
    let (shared, acquired) = fixture.preferred().await;
    assert!(fixture.publish_waiter().await);
    assert!(super::deferred_restart::begin_deferred_restart(&shared).is_some());
    super::deferred_restart::rollback_deferred_restart(&shared);
    // Keep the original backend's guard alive across a real lease transfer.
    // It no longer contends, so a backup must not yield to its old advertisement.
    acquired.lease.unlock().await.unwrap();
    fixture.publish_waiter().await;
    fixture.save_config(|_| {});
    let mut backup = fixture.backup().await;
    tokio::select! {
        () = fixture.ticks(2) => {},
        result = &mut backup.backend => { result.unwrap(); },
    }
    if backup.backend.is_finished() {
        let lease = try_acquire_observing_handback(
            &fixture.pool,
            TOKEN,
            &ProviderKind::Claude,
            &mut fixture.breaker(),
            &Default::default(),
        )
        .await
        .unwrap()
        .expect("an unconsumed handback is empty");
        lease.unlock().await.unwrap();
    }
    assert_eq!(
        fixture.empty_handbacks(),
        0,
        "cancelled intent must not cause an empty handback"
    );
    assert!(!backup.backend.is_finished(), "backup continues serving");
    backup.manager.shutdown_all().await;
    backup.ended().await;
    drop(acquired.waiter);
    drop(backup);
    fixture.close().await;
}

#[tokio::test]
async fn concurrent_deferred_rollbacks_preserve_another_live_waiter_pg() {
    let fixture = Fixture::new().await;
    let (shared, acquired) = fixture.preferred().await;
    let survivor = GatewayWaiterGuard::new("claude");
    assert!(super::deferred_restart::begin_deferred_restart(&shared).is_some());
    let barrier = std::sync::Barrier::new(3);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                super::deferred_restart::rollback_deferred_restart(&shared);
            });
        }
        barrier.wait();
    });
    drop(acquired.waiter);
    assert!(
        fixture.publish_waiter().await,
        "another guard stays advertised"
    );
    drop(survivor);
    assert!(
        !fixture.publish_waiter().await,
        "no references leak after two rollbacks"
    );
    acquired.lease.unlock().await.unwrap();
    drop(shared);
    fixture.close().await;
}

#[tokio::test]
async fn deferred_rollback_racing_backend_exit_preserves_another_waiter_pg() {
    let fixture = Fixture::new().await;
    let (shared, acquired) = fixture.preferred().await;
    let mut running = Running::start(shared.clone(), acquired, Some(fixture.breaker())).await;
    let survivor = GatewayWaiterGuard::new("claude");
    assert!(super::deferred_restart::begin_deferred_restart(&shared).is_some());
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let handle = tokio::runtime::Handle::current();
    let rollback = std::thread::spawn({
        let barrier = barrier.clone();
        move || {
            handle.block_on(barrier.wait());
            super::deferred_restart::rollback_deferred_restart(&shared);
        }
    });
    barrier.wait().await;
    running.manager.shutdown_all().await;
    running.ended().await;
    join_within(rollback, WAIT_CAP);
    assert!(
        fixture.publish_waiter().await,
        "backend exit and rollback release only their own reference"
    );
    drop(survivor);
    assert!(
        !fixture.publish_waiter().await,
        "backend exit and rollback leave no waiter"
    );
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn normal_deferred_restart_holds_lease_until_backend_exit_pg() {
    let fixture = Fixture::new().await;
    let mut running = fixture.backup().await;
    fixture.ticks(1).await;
    let messages = running.events.messages.load(Ordering::SeqCst);
    assert!(super::deferred_restart::begin_deferred_restart(&running.shared).is_some());
    fixture.ticks(2).await;
    assert!(!running.backend.is_finished());
    assert!(running.events.messages.load(Ordering::SeqCst) > messages);
    assert!(
        try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
            .await
            .unwrap()
            .is_none(),
        "serving backend retains the singleton lease while draining"
    );
    running.manager.shutdown_all().await;
    running.ended().await;
    let peer = fixture
        .peer_takes_lease_within(Duration::from_secs(5))
        .await;
    peer.unlock().await.unwrap();
    drop(running);
    fixture.close().await;
}

async fn handback_health(registry: &health::HealthRegistry) -> Vec<String> {
    let snapshot = serde_json::to_value(health::build_health_snapshot(registry).await).unwrap();
    if snapshot["degraded_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|value| value.as_str().unwrap().contains("gateway_handback_breaker"))
    {
        assert_eq!(snapshot["status"], "degraded");
    }
    snapshot["degraded_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str())
        .filter(|reason| reason.contains("gateway_handback_breaker"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn handback_health_restores_legacy_manual_state_and_clears_after_observed_deletion_pg() {
    // Process-wide writer alarms from other tests must not mask the provider's status transition.
    if std::env::var_os("AGENTDESK_HANDBACK_HEALTH_CHILD").is_none() {
        let name = concat!(
            "services::discord::runtime_bootstrap::gateway_handback_integration_tests::",
            "handback_health_restores_legacy_manual_state_and_clears_after_observed_deletion_pg"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("AGENTDESK_HANDBACK_HEALTH_CHILD", "1")
            .output()
            .expect("spawn isolated health snapshot test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.contains("test result: ok. 1 passed; 0 failed; 0 ignored;"),
            "{stdout}"
        );
        print!("{stdout}");
        return;
    }
    let fixture = Fixture::new().await;
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut running = fixture.backup().await;
    let shared = &running.shared;
    shared.restart.reconcile_done.store(true, Ordering::SeqCst);
    let registry = health::HealthRegistry::new();
    registry.register("claude".into(), shared.clone()).await;
    let baseline = serde_json::to_value(health::build_health_snapshot(&registry).await).unwrap();
    assert_eq!(baseline["status"], "healthy", "{baseline}");
    assert_eq!(baseline["degraded_reasons"], json!([]));
    let path = fixture
        ._root
        .path()
        .join("gateway_handback_breaker/claude-7465737467617465.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // This is the persisted schema before health observations were introduced.
    let legacy =
        r#"{"pending":null,"empty":[1,2,3,4],"activations":[4],"suppress_until":0,"manual":true}"#;
    std::fs::write(&path, legacy).unwrap();
    fixture.ticks(2).await;
    let expected =
        vec!["provider:claude:gateway_handback_breaker:manual:empty=4:activations=1".to_owned()];
    assert_eq!(handback_health(&registry).await, expected);
    let manual = serde_json::to_value(health::build_health_snapshot(&registry).await).unwrap();
    assert_eq!(manual["status"], "degraded");
    assert_eq!(manual["degraded_reasons"], json!(expected));
    println!(
        "health_manual={}",
        serde_json::json!({"degraded_reasons": expected})
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        legacy,
        "observing legacy state does not migrate it"
    );
    std::fs::remove_file(path).unwrap();
    assert_eq!(
        handback_health(&registry).await,
        expected,
        "health reads the cached observation without disk I/O"
    );
    fixture.ticks(2).await;
    assert!(handback_health(&registry).await.is_empty());
    let cleared = serde_json::to_value(health::build_health_snapshot(&registry).await).unwrap();
    assert_eq!(cleared["status"], "healthy", "{cleared}");
    assert_eq!(cleared["degraded_reasons"], json!([]));
    running.manager.shutdown_all().await;
    running.ended().await;
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn handback_health_omits_disabled_failed_and_stale_standby_observations_pg() {
    let fixture = Fixture::new().await;
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let registry = health::HealthRegistry::new();
    registry
        .register_standby("claude".into(), shared.clone())
        .await;
    let mut breaker = fixture.breaker();
    let path = fixture
        ._root
        .path()
        .join("gateway_handback_breaker/claude-7465737467617465.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        r#"{"pending":null,"empty":[1,2,3,4],"activations":[],"suppress_until":0,"manual":true}"#,
    )
    .unwrap();
    let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        fixture.acquire(&shared, &mut breaker).await,
        GatewayLeaseOutcome::Standby
    ));
    assert_eq!(handback_health(&registry).await.len(), 1);
    shared
        .restart
        .gateway_handback_health
        .write()
        .unwrap()
        .as_mut()
        .unwrap()
        .0 = Instant::now() - Duration::from_secs(60);
    assert_eq!(
        handback_health(&registry).await.len(),
        1,
        "a normal standby retry interval stays fresh"
    );
    fixture.save_config(|config| config.cluster.gateway_handback_breaker.enabled = false);
    assert!(
        handback_health(&registry).await.is_empty(),
        "disabled observations are hidden immediately"
    );
    fixture.save_config(|_| {});
    assert!(breaker.suppressed());
    let disconnected = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://postgres@127.0.0.1:1/unreachable")
        .unwrap();
    disconnected.close().await;
    assert!(
        try_acquire_observing_handback(
            &disconnected,
            TOKEN,
            &ProviderKind::Claude,
            &mut breaker,
            &Default::default()
        )
        .await
        .is_err()
    );
    assert!(
        handback_health(&registry).await.is_empty(),
        "a failed standby lease observation clears its reason"
    );
    assert!(breaker.suppressed());
    shared
        .restart
        .gateway_handback_health
        .write()
        .unwrap()
        .as_mut()
        .unwrap()
        .0 = Instant::now() - Duration::from_secs(120);
    assert!(
        handback_health(&registry).await.is_empty(),
        "stopped standby polling cannot expose a stale reason"
    );
    assert!(breaker.suppressed());
    assert_eq!(
        handback_health(&registry).await.len(),
        1,
        "a successful observation republishes the current manual state"
    );
    home.unlock().await.unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn preferred_node_takes_the_lease_once_a_silent_holder_session_expires_pg() {
    let fixture = Fixture::new().await;
    fixture.save_config(|config| {
        config.cluster.instance_id = Some("home".into());
        config.cluster.gateway_lease_idle_expiry_secs = 2;
    });
    // An earlier process's lease whose client went silent: held, never kept alive.
    let silent = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    let silent_pid = fixture.holder().await.unwrap();
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        fixture.acquire(&shared, &mut fixture.breaker()),
    )
    .await
    .expect("the preferred waiter acquires once the silent session expires");
    let GatewayLeaseOutcome::Proceed(Some(acquired)) = outcome else {
        panic!("preferred node must take the freed lease")
    };
    assert_ne!(fixture.holder().await, Some(silent_pid));
    acquired.lease.unlock().await.unwrap();
    drop(silent);
    fixture.close().await;
}

#[tokio::test]
async fn configured_idle_expiry_reaches_the_lease_session_and_zero_disables_it_pg() {
    let fixture = Fixture::new().await;
    for (secs, expected) in [(2, "2s"), (0, "0")] {
        fixture.save_config(|config| config.cluster.gateway_lease_idle_expiry_secs = secs);
        let mut lease =
            try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(lease.session_idle_timeout().await.unwrap(), expected);
        if secs == 0 {
            tokio::time::sleep(Duration::from_secs(4)).await;
            let peer =
                try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
                    .await
                    .unwrap();
            assert!(peer.is_none(), "a disabled expiry keeps an idle lease");
        }
        lease.unlock().await.unwrap();
    }
    fixture.close().await;
}

#[tokio::test]
async fn idle_expired_holder_loses_the_lease_to_a_peer_and_self_fences_pg() {
    let fixture = Fixture::new().await;
    let _events = crate::services::observability::async_test_runtime_lock();
    let fences = || {
        crate::services::observability::events::recent(usize::MAX)
            .into_iter()
            .filter(|e| e.event_type == "self_fence" && e.payload["component"] == "gateway_lease")
            .map(|e| e.payload)
            .collect::<Vec<_>>()
    };
    let before = fences().len();
    fixture.save_config(|config| config.cluster.gateway_lease_idle_expiry_secs = 2);
    let mut running = fixture.backup().await;
    // The production keepalive ticks every 15s, so a 2s expiry ends the session between ticks.
    let mut peer = fixture
        .peer_takes_lease_within(Duration::from_secs(10))
        .await;
    tokio::time::timeout(Duration::from_secs(25), async {
        while !running.backend.is_finished() {
            peer.keepalive().await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the holder self-fences on its next keepalive tick");
    running.ended().await;
    assert!(!running.shared.bot_connected.load(Ordering::SeqCst));
    let fences = fences();
    assert_eq!(fences.len() - before, 1, "{fences:?}");
    assert_eq!(fences[before]["reason"], "lease_held_by_peer");
    peer.unlock().await.unwrap();
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn gateway_holder_is_own_lease_session_pg() {
    let fixture = Fixture::new().await;
    let mut running = fixture.backup().await;
    let shared = running.shared.clone();
    let actual = || async {
        sqlx::query_as::<_, (i32, Option<chrono::DateTime<chrono::Utc>>)>(
            "SELECT l.pid, a.backend_start FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid
              WHERE l.locktype='advisory' AND l.granted
                AND l.database=(SELECT oid FROM pg_database WHERE datname=current_database())",
        )
        .fetch_optional(&fixture.pool)
        .await
        .unwrap()
    };
    let shown = || {
        let holder = shared.restart.gateway_lease_diagnostics.projection().holder;
        holder.map(|holder| (holder.pid.unwrap_or_default(), holder.backend_start))
    };
    let first = actual().await.expect("backup holds the lease");
    assert_eq!(
        shown(),
        Some(first),
        "boot adoption shows the lease session"
    );
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(first.0)
        .execute(&fixture.pool)
        .await
        .unwrap();
    // The 15s keepalive notices the cut and re-acquires on a new session.
    let second = tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            if let Some(now) = actual().await.filter(|now| now.0 != first.0)
                && shown() == Some(now)
            {
                break now;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("re-acquired lease session replaces the shown holder");
    assert_ne!(second.0, first.0);
    running.manager.shutdown_all().await;
    running.ended().await;
    assert_eq!(shown(), None, "a stopped backend drops the shown holder");
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn gateway_snapshot_first_lease_uses_prepared_boot_config_pg() {
    const CHILD: &str = "ADK_TEST_GATEWAY_SNAPSHOT_BOOT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        postgres::postgres_test_database_url_base().expect(
            "POSTGRES_TEST_DATABASE_URL_BASE required for the gateway snapshot boot PG test",
        ); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
        let root = tempfile::tempdir().unwrap();
        let qualified = format!(
            "{}::gateway_snapshot_first_lease_uses_prepared_boot_config_pg",
            module_path!().split_once("::").unwrap().1
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &qualified, "--nocapture"])
            .env(CHILD, "1")
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env_remove("AGENTDESK_CONFIG")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
        return;
    }
    let fixture = Fixture::new().await;
    let mut boot = fixture.config.clone();
    boot.config_hot_reload = false;
    boot.cluster.gateway_lease_idle_expiry_secs = 2;
    let mut disk = boot.clone();
    disk.cluster.instance_id = Some("disk-only-node".into());
    disk.cluster.gateway_lease_idle_expiry_secs = 9;
    crate::config::save_to_path(&fixture._root.path().join("agentdesk.yaml"), &disk).unwrap();
    let _boot = crate::bootstrap::prepare_dcserver_boot(&boot, &fixture.pool).await;
    let mut lease = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    let timeout = lease.session_idle_timeout().await.unwrap();
    let application: String =
        sqlx::query_scalar("SELECT application_name FROM pg_stat_activity WHERE pid = $1")
            .bind(fixture.holder().await.unwrap())
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let expected_application = super::gateway_lease_recovery::gateway_lease_application_name_for(
        "backup",
        std::process::id(),
        "claude",
    );
    lease.unlock().await.unwrap();
    fixture.close().await;
    assert_eq!(
        timeout, "2s",
        "the first lease must use prepared boot, not a different disk file"
    );
    assert_eq!(
        application, expected_application,
        "the lease identity must use the prepared boot instance"
    );
}

#[tokio::test]
async fn preferred_wait_stands_down_to_standby_when_a_restart_is_requested_pg() {
    // The preferred node sat in the unbounded held-lease wait holding its barrier
    // slot, so no marker poller drained it and the deploy request timed out.
    let fixture = Fixture::new().await;
    let holder = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .unwrap();
    fixture.save_config(|config| config.cluster.instance_id = Some("home".into()));
    let root = crate::config::runtime_root().expect("fixture runtime root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("restart_pending"),
        "nonce=20261107T022859-i7906-request\nsource=test\n",
    )
    .unwrap();
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        fixture.acquire(&shared, &mut fixture.breaker()),
    )
    .await
    .expect("a pending restart request must end the preferred wait within one poll");
    assert!(matches!(outcome, GatewayLeaseOutcome::Standby));
    assert!(
        !shared.restart.shutting_down.load(Ordering::SeqCst),
        "standing down is not a shutdown; the standby marker poller owns the drain"
    );
    holder.unlock().await.unwrap();
    fixture.close().await;
}

const RESTART_PROOF_DATABASE_ENV: &str = "AGENTDESK_RESTART_PROOF_CHILD_DATABASE";
const RESTART_PROOF_ROOT_ENV: &str = "AGENTDESK_RESTART_PROOF_CHILD_ROOT";
/// Set: codex is a non-preferred node in its preferred-gateway yield wait instead.
const RESTART_PROOF_YIELD_ENV: &str = "AGENTDESK_RESTART_PROOF_CHILD_YIELD";
const RESTART_PROOF_NONCE: &str = "20261107T022859-restart-proof-request";

/// Runs `restart_proof_child` in its own process (it ends with the final provider's `exit(0)`)
/// while the codex lease is held elsewhere, and returns the codex proof body it left.
async fn restart_proof_from_child(yielding: bool) -> String {
    let fixture = Fixture::new().await;
    let holder = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Codex)
        .await
        .unwrap()
        .unwrap();
    let proof_root = tempfile::tempdir().unwrap();
    let test_name = concat!(
        "services::discord::runtime_bootstrap::gateway_handback_integration_tests::",
        "restart_proof_child"
    );
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
    child
        .args(["--exact", test_name, "--nocapture"])
        .env(RESTART_PROOF_DATABASE_ENV, &fixture.database)
        .env(RESTART_PROOF_ROOT_ENV, proof_root.path());
    if yielding {
        child.env(RESTART_PROOF_YIELD_ENV, "1");
    }
    let started = Instant::now();
    let output = child.output().expect("spawn restart proof child");
    let elapsed = started.elapsed();
    let proof_name = format!("restart_persisted.{RESTART_PROOF_NONCE}");
    let proof = std::fs::read_dir(proof_root.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join(&proof_name))
        .find(|path| path.is_file());
    holder.unlock().await.unwrap();
    fixture.close().await;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!(
        "restart proof child: yielding={yielding} status={:?} elapsed_ms={}",
        output.status,
        elapsed.as_millis()
    );
    assert!(
        output.status.success(),
        "the child must end through the final provider's exit(0)\n{stdout}\n{stderr}"
    );
    let proof = proof.unwrap_or_else(|| panic!("{proof_name} must exist under the child's root"));
    let body = std::fs::read_to_string(&proof).unwrap();
    assert!(
        body.lines()
            .any(|line| line == format!("nonce={RESTART_PROOF_NONCE}")),
        "the identity artifact must carry the request nonce: {body}"
    );
    body
}

#[tokio::test]
async fn a_restart_requested_during_the_preferred_wait_is_persisted_within_30s_pg() {
    let body = restart_proof_from_child(false).await;
    assert!(
        body.lines().any(|line| line == "provider=codex"),
        "the provider that left the preferred wait must be the final one: {body}"
    );
}

/// A cluster deploy's request reaches a peer in its 90s yield wait right after the peer
/// restarted itself; the deploy clears an unacknowledged request after 20s.
#[tokio::test]
async fn a_restart_requested_during_the_non_preferred_yield_wait_is_persisted_within_20s_pg() {
    let body = restart_proof_from_child(true).await;
    assert!(
        body.lines().any(|line| line == "provider=codex"),
        "the provider that left the yield wait must be the final one: {body}"
    );
}

#[tokio::test]
async fn restart_proof_child() {
    let Ok(database) = std::env::var(RESTART_PROOF_DATABASE_ENV) else {
        return;
    };
    let yielding = std::env::var_os(RESTART_PROOF_YIELD_ENV).is_some();
    let proof_root = std::path::PathBuf::from(std::env::var(RESTART_PROOF_ROOT_ENV).unwrap());
    let fixture = Fixture::attach(&proof_root, database).await;
    if yielding {
        // The fixture is the non-preferred "backup"; production yields for 90s.
        fixture.save_config(|config| config.cluster.gateway_yield_grace_secs = 90);
        sqlx::query("UPDATE worker_nodes SET status='online',capabilities=$1,last_heartbeat_at=NOW() WHERE instance_id='home'")
            .bind(json!({"discord_gateway":{"waiting_providers":["codex"]}}))
            .execute(&fixture.pool)
            .await
            .unwrap();
    } else {
        fixture.save_config(|config| config.cluster.instance_id = Some("home".into()));
    }
    let shutdown_remaining = Arc::new(AtomicUsize::new(2));
    let claude = super::super::make_shared_data_for_tests_with_barrier(
        Some(fixture.pool.clone()),
        shutdown_remaining.clone(),
    );
    let codex = super::super::make_shared_data_for_tests_with_barrier(
        Some(fixture.pool.clone()),
        shutdown_remaining.clone(),
    );
    let registry = Arc::new(health::HealthRegistry::new());
    // The gateway provider settled long ago: its real poller is the first, non-final consumer.
    registry
        .register("claude".to_string(), claude.clone())
        .await;
    spawns::run_bot_spawn_execution_runtime_tasks(&claude, &ProviderKind::Claude);
    let (codex_for_wait, registry_for_wait) = (codex.clone(), registry.clone());
    let _waiting = tokio::spawn(async move {
        let mut breaker = GatewayHandbackBreaker::for_owner("codex", TOKEN);
        let outcome = run_bot_acquire_gateway_lease(
            &codex_for_wait,
            TOKEN,
            &ProviderKind::Codex,
            &Arc::new(AtomicUsize::new(0)),
            &Arc::new(AtomicBool::new(true)),
            &registry_for_wait,
            0,
            &mut breaker,
        )
        .await;
        assert!(
            matches!(outcome, GatewayLeaseOutcome::Standby),
            "a held lease plus a restart request must end as standby"
        );
        start_standby_runtime(
            &registry_for_wait,
            &ProviderKind::Codex,
            &codex_for_wait,
            crate::services::tui_o::shadow::tap::TuiOConfig::or_default(None),
            TOKEN,
            breaker,
        )
        .await;
    });
    if yielding {
        tokio::time::timeout(Duration::from_secs(5), async {
            let diagnostics = &codex.restart.gateway_lease_diagnostics;
            while diagnostics.projection().loop_state != "yield-wait" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("codex enters the yield wait for the waiting preferred node");
    } else {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !fixture.publish_waiter_for("codex").await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the preferred waiter is published before its first attempt");
    }
    // The wait is already running: this request arrives late.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let root = crate::config::runtime_root().expect("fixture runtime root");
    std::fs::write(
        root.join("restart_pending"),
        format!("nonce={RESTART_PROOF_NONCE}\nsource=test\n"),
    )
    .unwrap();
    let deadline = Duration::from_secs(if yielding { 20 } else { 30 });
    let issued = Instant::now();
    while issued.elapsed() < deadline {
        // The final provider's exit(0) ends this process before the deadline.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "no final provider published restart_persisted.{RESTART_PROOF_NONCE} within {}s",
        deadline.as_secs()
    );
}

#[tokio::test]
async fn held_gateway_yields_on_the_first_keepalive_after_the_timed_hold_ends_pg() {
    let fixture = Fixture::new().await;
    let mut running = fixture.backup().await;
    let hold_secs = 25;
    let hold_ends = Instant::now() + Duration::from_secs(hold_secs);
    fixture.hold_handbacks_for(hold_secs);
    fixture.advertise(true).await;
    let pid = fixture.holder().await;
    fixture.ticks(1).await;
    assert!(Instant::now() < hold_ends, "the tick ran inside the hold");
    assert_eq!(fixture.holder().await, pid, "the hold keeps the lease");
    assert!(!running.backend.is_finished());
    let (_, released) = fixture.unlock_observation().await;
    assert!(
        released >= hold_ends && released <= hold_ends + Duration::from_secs(17),
        "yield lands on the first keepalive tick after the hold"
    );
    let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .expect("the waiting preferred node takes the handed-back lease");
    running.ended().await;
    home.unlock().await.unwrap();
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn restarted_standby_gives_a_waiting_preferred_node_the_grace_during_a_hold_pg() {
    let fixture = Fixture::new().await;
    fixture.advertise(true).await;
    fixture.hold_handbacks_for(600);
    let shared = super::super::make_shared_data_for_tests_with_storage(Some(fixture.pool.clone()));
    let mut breaker = fixture.breaker();
    let started = Instant::now();
    let mut standby = Box::pin(fixture.acquire(&shared, &mut breaker));
    let diagnostics = &shared.restart.gateway_lease_diagnostics;
    await_within(
        async {
            tokio::select! {
                _ = &mut standby => panic!("standby settled before giving the preferred node its grace"),
                () = async {
                    while diagnostics.projection().loop_state != "yield-wait" {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                } => {}
            }
        },
        WAIT_CAP,
    )
    .await;
    let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .expect("the restart left the lease free for the preferred node");
    assert!(matches!(
        await_within(standby, WAIT_CAP).await,
        GatewayLeaseOutcome::Standby
    ));
    assert!(
        started.elapsed() >= Duration::from_secs(fixture.config.cluster.gateway_yield_grace_secs)
    );
    home.unlock().await.unwrap();
    fixture.close().await;
}

#[tokio::test]
async fn operator_release_hands_a_held_gateway_to_the_waiting_preferred_node_once_pg() {
    let fixture = Fixture::new().await;
    let mut running = fixture.backup().await;
    let state = fixture.hold_handbacks_for(600);
    fixture.advertise(false).await;
    let refused = await_within(request_gateway_release(&ProviderKind::Claude), WAIT_CAP).await;
    assert!(refused.is_err(), "nothing is waiting for the gateway");
    fixture.ticks(1).await;
    assert!(
        !running.backend.is_finished(),
        "a refused release keeps serving"
    );
    fixture.advertise(true).await;
    await_within(request_gateway_release(&ProviderKind::Claude), WAIT_CAP)
        .await
        .expect("a held gateway is released to the waiting preferred node");
    let home = try_acquire_discord_gateway_lease(&fixture.pool, TOKEN, &ProviderKind::Claude)
        .await
        .unwrap()
        .expect("the preferred node takes the released lease");
    running.ended().await;
    let path = fixture
        ._root
        .path()
        .join("gateway_handback_breaker/claude-7465737467617465.json");
    assert_eq!(
        std::fs::read(path).unwrap(),
        state,
        "release leaves the hold untouched"
    );
    assert!(
        await_within(request_gateway_release(&ProviderKind::Claude), WAIT_CAP)
            .await
            .is_err(),
        "the fenced holder no longer serves the gateway"
    );
    home.unlock().await.unwrap();
    drop(running);
    fixture.close().await;
}

#[tokio::test]
async fn operator_release_reports_a_failed_unlock_and_still_fences_pg() {
    let fixture = Fixture::new().await;
    let mut running = fixture.backup().await;
    fixture.hold_handbacks_for(600);
    fixture.advertise(true).await;
    // Right after a keepalive, so the next tick cannot see the dead session before the release does.
    fixture.ticks(1).await;
    let pid = fixture.holder().await.unwrap();
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(&fixture.pool)
        .await
        .unwrap();
    await_within(
        async {
            while sqlx::query_scalar::<_, i32>("SELECT pid FROM pg_stat_activity WHERE pid=$1")
                .bind(pid)
                .fetch_optional(&fixture.pool)
                .await
                .unwrap()
                .is_some()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        },
        WAIT_CAP,
    )
    .await;
    let answer = await_within(request_gateway_release(&ProviderKind::Claude), WAIT_CAP).await;
    assert!(
        matches!(answer, Err(GatewayReleaseError::UnlockFailed(_))),
        "a failed unlock is reported, not a clean release: {answer:?}"
    );
    running.ended().await;
    drop(running);
    fixture.close().await;
}
