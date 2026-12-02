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

use super::super::gateway_lease::self_fence_gateway;
use crate::services::discord::SharedData;
use crate::services::discord::catch_up::tenure_gate;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::ownership::release_gateway;
use poise::serenity_prelude as serenity;
use serde_json::json;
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
