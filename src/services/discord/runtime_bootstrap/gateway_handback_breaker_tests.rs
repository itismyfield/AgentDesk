use super::*;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU64, Ordering::SeqCst},
};

struct Fixture {
    root: tempfile::TempDir,
    now: Arc<AtomicU64>,
    fault: Arc<AtomicU8>,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            root: tempfile::tempdir().unwrap(),
            now: Arc::new(AtomicU64::new(100_000)),
            fault: Arc::new(AtomicU8::new(0)),
        };
        fixture.configure(true, 2);
        fixture
    }

    fn configure(&self, enabled: bool, max_empty: usize) {
        let mut config = crate::config::Config::default();
        config.data.dir = self.root.path().join("data");
        config.cluster.gateway_handback_breaker.enabled = enabled;
        config.cluster.gateway_handback_breaker.max_empty = max_empty;
        crate::config::save_to_path(&self.root.path().join("config.yaml"), &config).unwrap();
    }

    fn path(&self, token: &str) -> PathBuf {
        self.root
            .path()
            .join("gateway_handback_breaker")
            .join(format!("claude-{token}.json"))
    }

    fn owner(&self, token: &str) -> GatewayHandbackBreaker {
        let (now, fault) = (self.now.clone(), self.fault.clone());
        let path = self.path(token);
        let config = self.root.path().join("config.yaml");
        GatewayHandbackBreaker::with_sources(
            "claude",
            &format!("discord_{token}"),
            Some(self.root.path().into()),
            move || {
                match fault.swap(0, SeqCst) {
                    1 => std::fs::write(path.parent().unwrap(), "blocked").unwrap(),
                    2 => {
                        if path.exists() {
                            std::fs::rename(&path, path.with_extension("saved")).unwrap();
                        }
                        std::fs::create_dir_all(&path).unwrap();
                    }
                    _ => {}
                }
                now.load(SeqCst)
            },
            move || {
                serde_yaml::from_str::<crate::config::Config>(
                    &std::fs::read_to_string(&config).unwrap(),
                )
                .unwrap()
                .cluster
                .gateway_handback_breaker
            },
        )
    }

    fn advance(&self, seconds: u64) {
        self.now.fetch_add(seconds, SeqCst);
    }
}

fn empty(owner: &mut GatewayHandbackBreaker) {
    assert!(owner.record_yield());
    owner.observe(Ok(true));
}

fn capture(run: impl FnOnce()) -> String {
    let file = tempfile::tempfile().unwrap();
    let mut reader = file.try_clone().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || file.try_clone().unwrap())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    run();
    reader.seek(SeekFrom::Start(0)).unwrap();
    let mut output = String::new();
    reader.read_to_string(&mut output).unwrap();
    output
}

#[test]
fn dense_flapping_expires_and_day_old_history_does_not_retrigger_manual_hold() {
    let fixture = Fixture::new();
    let mut owner = fixture.owner("a");
    let logs = capture(|| {
        empty(&mut owner);
        assert!(!owner.suppressed());
        empty(&mut owner);
        assert!(owner.suppressed());
        assert!(!owner.record_yield());
        fixture.advance(1799);
        assert!(owner.suppressed());
        fixture.advance(1);
        assert!(!owner.suppressed());
    });
    assert_eq!(logs.matches("gateway_handback_suppressed").count(), 1);
    fixture.advance(DAY_SECS);
    empty(&mut owner);
    empty(&mut owner);
    assert!(owner.suppressed());
    fixture.advance(1800);
    assert!(!owner.suppressed());
}

#[test]
fn sparse_daily_budget_and_second_dense_activation_survive_restart_until_deleted() {
    for max_empty in [1, 2] {
        let fixture = Fixture::new();
        fixture.configure(true, max_empty);
        let mut owner = fixture.owner("a");
        let attempts = if max_empty == 1 { 2 } else { 4 };
        for _ in 0..attempts {
            empty(&mut owner);
            fixture.advance(if max_empty == 1 { 1800 } else { 660 });
        }
        assert!(owner.suppressed());
        assert!(!owner.record_yield());
        fixture.advance(DAY_SECS * 2);
        owner = fixture.owner("a");
        assert!(owner.suppressed());
        assert!(!fixture.owner("b").suppressed());
        std::fs::remove_file(fixture.path("a")).unwrap();
        assert!(!owner.suppressed());
        assert!(owner.record_yield());
    }
}

#[test]
fn hot_kill_switch_bypasses_timed_and_manual_holds_without_touching_state() {
    let _environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for manual in [false, true] {
        let fixture = Fixture::new();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            fixture.root.path(),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &fixture.root.path().join("config.yaml"),
        );
        let now = fixture.now.clone();
        let mut owner = GatewayHandbackBreaker::with_sources(
            "claude",
            "discord_a",
            Some(fixture.root.path().into()),
            move || now.load(SeqCst),
            || {
                crate::config::load_graceful()
                    .cluster
                    .gateway_handback_breaker
            },
        );
        for _ in 0..if manual { 4 } else { 2 } {
            empty(&mut owner);
            if manual {
                fixture.advance(660);
            }
        }
        let before = std::fs::read(fixture.path("a")).unwrap();
        fixture.configure(false, 2);
        for _ in 0..5 {
            assert!(!owner.suppressed());
            empty(&mut owner);
        }
        assert_eq!(std::fs::read(fixture.path("a")).unwrap(), before);
        fixture.configure(true, 2);
        assert!(owner.suppressed());
    }
}

#[test]
fn holder_resumes_handback_after_disable_skips_pending_settlement() {
    let _environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for prior_empty in [false, true] {
        let fixture = Fixture::new();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            fixture.root.path(),
        );
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &fixture.root.path().join("config.yaml"),
        );
        let new_owner = || {
            let now = fixture.now.clone();
            GatewayHandbackBreaker::with_sources(
                "claude",
                "discord_a",
                Some(fixture.root.path().into()),
                move || now.load(SeqCst),
                || {
                    crate::config::load_graceful()
                        .cluster
                        .gateway_handback_breaker
                },
            )
        };
        let mut owner = new_owner();
        if prior_empty {
            empty(&mut owner);
        }
        assert!(owner.record_yield());
        fixture.configure(false, 2);
        owner = new_owner();
        owner.observe(Ok(true));
        fixture.advance(15);
        fixture.configure(true, 2);
        let logs = capture(|| {
            assert!(!owner.suppressed());
            assert!(
                owner.record_yield(),
                "holder must recover the skipped settlement"
            );
            owner.observe(Ok(false));
            for _ in 0..3 {
                assert!(!owner.suppressed());
            }
        });
        assert_eq!(
            logs.matches("gateway_handback_breaker_state_error").count(),
            1
        );
        assert!(!logs.contains("gateway_handback_suppressed"));
        empty(&mut owner);
        assert_eq!(
            owner.suppressed(),
            prior_empty,
            "preserve earlier empty handbacks without counting the skipped settlement"
        );
        if !prior_empty {
            empty(&mut owner);
            assert!(owner.suppressed());
        }
    }
}

#[test]
fn pending_survives_disable_errors_and_restarts_and_is_settled_only_once() {
    let fixture = Fixture::new();
    let mut owner = fixture.owner("a");
    assert!(owner.record_yield());
    fixture.configure(false, 2);
    owner.observe(Ok(true));
    fixture.configure(true, 2);
    owner.observe(Err(()));
    owner = fixture.owner("a");
    owner.observe(Ok(true));
    owner = fixture.owner("a");
    owner.observe(Ok(true));
    assert!(!owner.suppressed());
    for _ in 0..3 {
        assert!(owner.record_yield());
        owner.observe(Ok(false));
        assert!(!owner.suppressed());
    }
    empty(&mut owner);
    assert!(owner.suppressed());
}

#[test]
fn malformed_and_unreadable_state_suppress_without_overwrite_and_disable_ignores_them() {
    let fixture = Fixture::new();
    let mut owner = fixture.owner("a");
    std::fs::create_dir_all(fixture.path("a").parent().unwrap()).unwrap();
    for directory in [false, true] {
        if directory {
            std::fs::create_dir(fixture.path("a")).unwrap();
        } else {
            std::fs::write(fixture.path("a"), "broken").unwrap();
        }
        let logs = capture(|| {
            assert!(owner.suppressed());
            assert!(!owner.record_yield());
            owner.observe(Ok(true));
        });
        assert_eq!(
            logs.matches("gateway_handback_breaker_state_error").count(),
            3
        );
        fixture.configure(false, 2);
        assert!(
            capture(|| {
                assert!(!owner.suppressed());
                empty(&mut owner);
            })
            .is_empty()
        );
        fixture.configure(true, 2);
        if directory {
            std::fs::remove_dir(fixture.path("a")).unwrap();
        } else {
            assert_eq!(std::fs::read(fixture.path("a")).unwrap(), b"broken");
            std::fs::remove_file(fixture.path("a")).unwrap();
        }
        assert!(!owner.suppressed());
    }
}

#[test]
fn pending_create_and_rename_failures_refuse_yield_and_settlement_retries_original_observation() {
    let fixture = Fixture::new();
    let mut owner = fixture.owner("a");
    let path = fixture.path("a");
    for fault in [1, 2] {
        fixture.fault.store(fault, SeqCst);
        let logs = capture(|| assert!(!owner.record_yield()));
        assert!(logs.contains("gateway_handback_breaker_state_error"));
        if fault == 1 {
            std::fs::remove_file(path.parent().unwrap()).unwrap();
        } else {
            std::fs::remove_dir(&path).unwrap();
        }
    }
    for retry in 0..3 {
        let fixture = Fixture::new();
        let mut owner = fixture.owner("a");
        let path = fixture.path("a");
        empty(&mut owner);
        assert!(owner.record_yield());
        fixture.fault.store(2, SeqCst);
        let logs = capture(|| owner.observe(Ok(true)));
        assert!(logs.contains("gateway_handback_breaker_state_error"));
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(path.with_extension("saved"), &path).unwrap();
        assert!(!owner.record_yield());
        if retry == 2 {
            std::fs::remove_file(&path).unwrap();
            assert!(!owner.suppressed());
            assert!(owner.record_yield());
            continue;
        }
        if retry == 0 {
            owner.observe(Ok(false));
        } else {
            assert!(owner.suppressed());
        }
        assert!(owner.suppressed());
        owner = fixture.owner("a");
        assert!(owner.suppressed());
        owner.observe(Ok(true));
        fixture.advance(1800);
        assert!(!owner.suppressed());
    }
}

#[test]
fn gateway_snapshot_for_owner_observes_live_breaker_without_touching_state() {
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let fixture = Fixture::new();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        fixture.root.path(),
    );
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &fixture.root.path().join("config.yaml"),
    );
    let path = fixture.path("snapshot");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let state = serde_json::to_vec(&State {
        manual: true,
        ..State::default()
    })
    .unwrap();
    std::fs::write(&path, &state).unwrap();
    let mut live = crate::config::Config::default();
    live.data.dir = fixture.root.path().join("data");
    live.cluster.gateway_handback_breaker.enabled = false;
    let mut disk = live.clone();
    disk.cluster.gateway_handback_breaker.enabled = true;
    crate::config::save_to_path(&fixture.root.path().join("config.yaml"), &disk).unwrap();
    crate::config_live_reload::install(live.clone());
    let mut owner = GatewayHandbackBreaker::for_owner("claude", "discord_snapshot");
    assert!(
        !owner.suppressed(),
        "unpublished disk enabled must not override disabled snapshot"
    );
    assert!(owner.record_yield());
    owner.observe(Ok(true));
    assert_eq!(std::fs::read(&path).unwrap(), state);
    live.cluster.gateway_handback_breaker.enabled = true;
    crate::config_live_reload::install(live);
    assert!(
        owner.suppressed(),
        "existing owner observes the next installed snapshot"
    );
    assert!(!owner.record_yield());
    assert_eq!(std::fs::read(&path).unwrap(), state);
}

#[test]
fn timed_hold_is_a_degraded_health_reason_until_it_expires() {
    let fixture = Fixture::new();
    let mut owner = fixture.owner("a");
    let health = super::super::super::shared_state::GatewayHandbackHealth::default();
    owner.health = Some(health.clone());
    let reason = || {
        health
            .read()
            .unwrap()
            .as_ref()
            .map(|(_, reason)| reason.clone())
    };
    empty(&mut owner);
    empty(&mut owner);
    assert!(owner.suppressed());
    assert_eq!(
        reason().as_deref(),
        Some("provider:claude:gateway_handback_breaker:auto:until=101800")
    );
    fixture.advance(1800);
    assert!(!owner.suppressed());
    assert_eq!(reason(), None);
}

use super::super::gateway_lease::self_fence_gateway;
use crate::services::discord::SharedData;
use crate::services::discord::catch_up::classification_order_tests::injected_catch_up_tests as sweep;
use crate::services::discord::catch_up::tenure_gate;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::ownership::release_gateway;
use poise::serenity_prelude as serenity;
use serde_json::json;
use std::time::Duration;
fn idle_shard_manager() -> Arc<serenity::gateway::ShardManager> {
    let (shard_manager, _) =
        serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
            data: Arc::new(serenity::prelude::RwLock::new(
                serenity::prelude::TypeMap::new(),
            )),
            event_handlers: vec![],
            raw_event_handlers: vec![],
            framework: Arc::new(std::sync::OnceLock::new()),
            shard_index: 0,
            shard_init: 0,
            shard_total: 1,
            ws_url: Arc::new(tokio::sync::Mutex::new("ws://127.0.0.1:1".into())),
            cache: Arc::new(serenity::Cache::new()),
            http: Arc::new(serenity::Http::new("unused-token")),
            intents: serenity::GatewayIntents::empty(),
            presence: None,
        });
    shard_manager
}

async fn set_preferred(pool: &sqlx::PgPool, status: &str, heartbeat_secs: i64, waiting: &[&str]) {
    sqlx::query(
        "INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities)
         VALUES ('tenure-preferred',$1,NOW()-make_interval(secs => $2),$3)
         ON CONFLICT (instance_id) DO UPDATE SET status=EXCLUDED.status,
           last_heartbeat_at=EXCLUDED.last_heartbeat_at, capabilities=EXCLUDED.capabilities",
    )
    .bind(status)
    .bind(heartbeat_secs as f64)
    .bind(json!({"discord_gateway": {"waiting_providers": waiting}}))
    .execute(pool)
    .await
    .unwrap();
}

/// An armed non-preferred tenure: lease taken for `provider` and the keepalive owns its gate.
fn armed_tenure(shared: &SharedData, provider: &ProviderKind) {
    tenure_gate::begin(shared, Some("tenure-preferred"));
    crate::services::tui_o::ownership::gate(provider.as_str()).acquired();
    tenure_gate::armed(shared);
}

/// The real hand-back order: release closes the gate, then the self-fence persists the queue.
async fn hand_back(shared: &Arc<SharedData>, provider: &ProviderKind, channel: u64) -> String {
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    release_gateway(&gate, async {}).await;
    self_fence_gateway(shared, provider, &idle_shard_manager()).await;
    let file = crate::services::discord::runtime_store::discord_pending_queue_root()
        .expect("queue root")
        .join(provider.as_str())
        .join(&shared.token_hash)
        .join(format!("{channel}.json"));
    std::fs::read_to_string(file).unwrap_or_default()
}

/// One deploy restart: P's heartbeat passes the 30 s TTL (the GC already stored it offline), N's
/// first sweep runs, P re-registers and asks back, N hands back. No catch-up item is persisted.
#[tokio::test(flavor = "current_thread")]
async fn preferred_restart_crossing_heartbeat_ttl_leaves_no_catch_up_residue_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, channel) = (
        ProviderKind::Antigravity,
        serenity::ChannelId::new(8_518_101),
    );
    set_preferred(&pool, "offline", 45, &[]).await;
    armed_tenure(&shared, &provider);
    let (message, queued) =
        sweep::history_sweep_for_tests(root.path(), &shared, &provider, channel).await;
    set_preferred(&pool, "online", 0, &["antigravity"]).await;
    let asked_back = !tenure_gate::sweep_allowed(&shared, &provider).await;
    let persisted = hand_back(&shared, &provider, channel.get()).await;
    pool.close().await;
    fixture.drop().await;
    assert!(
        root.path().join("restart_pending").exists(),
        "premise: the self-fence ran"
    );
    assert_eq!(
        (
            queued,
            asked_back,
            persisted.contains(&message.get().to_string())
        ),
        (Vec::new(), true, false)
    );
}

/// Each case is a fresh tenure. Settles: P silent for T, or T without a waiter. Holds: P past the
/// TTL but under T (stored offline by the GC), P waiting, an unreadable pool, a closed gate.
#[tokio::test(flavor = "current_thread")]
async fn fresh_tenures_settle_only_for_a_refused_or_offline_preferred_node_pg() {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Unsupported("tenure-settle".into());
    let waited = tenure_gate::SETTLE_AFTER + Duration::from_secs(1);
    let mut observed = Vec::new();
    for (status, heartbeat, waiting, age) in [
        ("online", 5, &[][..], waited),
        ("online", 200, &[][..], Duration::ZERO),
        ("offline", 45, &[][..], Duration::ZERO),
        ("online", 5, &["tenure-settle"][..], waited),
    ] {
        set_preferred(&pool, status, heartbeat, waiting).await;
        tenure_gate::begin(&shared, Some("tenure-preferred"));
        tenure_gate::age_for_test(&shared, age);
        observed.push(tenure_gate::sweep_allowed(&shared, &provider).await);
    }
    set_preferred(&pool, "online", 200, &[]).await;
    armed_tenure(&shared, &provider);
    let open = tenure_gate::sweep_allowed(&shared, &provider).await;
    crate::services::tui_o::ownership::gate(provider.as_str()).close();
    observed.push(open && !tenure_gate::sweep_allowed(&shared, &provider).await);
    pool.close().await;
    tenure_gate::begin(&shared, Some("tenure-preferred"));
    tenure_gate::age_for_test(&shared, waited);
    observed.push(!tenure_gate::sweep_allowed(&shared, &provider).await);
    fixture.drop().await;
    assert_eq!(observed, [true, true, false, false, true, true]);
}

/// A brief tenure (P online, not yet asking) hands back through release and self-fence: the live
/// input is persisted, no catch-up item is.
#[tokio::test(flavor = "current_thread")]
async fn brief_tenure_self_fence_persists_no_catch_up_item_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, channel) = (ProviderKind::Codex, serenity::ChannelId::new(8_518_111));
    set_preferred(&pool, "online", 5, &[]).await;
    armed_tenure(&shared, &provider);
    let (message, _) =
        sweep::history_sweep_for_tests(root.path(), &shared, &provider, channel).await;
    let live = serenity::MessageId::new(message.get() + 7);
    let intervention = sweep::live_intervention_for_tests(live);
    crate::services::discord::mailbox_enqueue_intervention(
        &shared,
        &provider,
        channel,
        intervention,
    )
    .await;
    let persisted = hand_back(&shared, &provider, channel.get()).await;
    pool.close().await;
    fixture.drop().await;
    let has = |id: u64| persisted.contains(&id.to_string());
    assert_eq!(
        (has(message.get()), has(live.get())),
        (false, true),
        "{persisted}"
    );
}

/// A settle answer read while PG was held does not open the tenure a restart or a closed gate left.
#[tokio::test(flavor = "current_thread")]
async fn stale_settle_answer_does_not_open_a_restarted_or_closed_tenure_pg() {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Unsupported("tenure-stale".into());
    set_preferred(&pool, "online", 200, &[]).await;
    let mut observed = Vec::new();
    for close in [false, true] {
        armed_tenure(&shared, &provider);
        let mut held = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE worker_nodes IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *held)
            .await
            .unwrap();
        let (s, p) = (shared.clone(), provider.clone());
        let pending = tokio::spawn(async move { tenure_gate::sweep_allowed(&s, &p).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        if close {
            crate::services::tui_o::ownership::gate(provider.as_str()).close();
        } else {
            tenure_gate::restart(&shared);
        }
        held.rollback().await.unwrap();
        observed.push(pending.await.unwrap());
    }
    // Control: the same row settles an untouched fresh tenure.
    armed_tenure(&shared, &provider);
    observed.push(tenure_gate::sweep_allowed(&shared, &provider).await);
    pool.close().await;
    fixture.drop().await;
    assert_eq!(observed, [false, false, true]);
}
