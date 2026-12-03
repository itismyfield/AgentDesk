//! Actual Deferred adoption holds intake writes and waits for durable Legacy body delivery.

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::intake_outbox::{FailedPreAcceptSweepOutcome, sweep_failed_pre_accept_once};
use crate::db::o_channel_activation::{activation_rows, fenced_activation_rows};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::krx_tui_o_test_host::host_deferred_support::*;
use crate::services::discord::krx_tui_o_test_host::host_start_support::{
    Raised, TestIo, adoption, init_path, root,
};
use crate::services::message_outbox::{OutboxMessage, enqueue_outbox_pg_returning_id_with_ttl};
use crate::services::tui_o::channel_policy::Adoption;
use crate::services::tui_o::cutover::{BodyClaim, BodySend, claim_then_send, test_override};
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::writer::WriterAlarm;
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::activation::test_hook::Step;
use crate::services::tui_o::writer::adoption::LegacyView;
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::FencedFacts;
use crate::services::tui_o::writer::host::{Custody, HostIo, HostParts, start};
use crate::services::tui_o::writer::test_support::{CHANNEL, FakeLease, FakePort, append, row};
use crate::services::tui_prompt_dedupe::binding_events as p5;
use sqlx::PgPool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The real DB fence over the existing channel host fixture, including every observed blocker.
struct PgIo {
    base: Arc<TestIo>,
    pool: PgPool,
    fenced: Mutex<Vec<(i64, i64)>>,
}

impl HostIo for PgIo {
    type Port = FakePort;
    type Lease = Arc<FakeLease>;
    type Alarms = Raised;
    type Bindings = ChannelBindingLog;

    fn port(&self) -> impl Future<Output = Arc<FakePort>> + Send {
        self.base.port()
    }

    fn lease(&self) -> Self::Lease {
        self.base.lease()
    }

    fn alarms(&self) -> Raised {
        self.base.alarms()
    }

    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        self.base.bindings(channel, provider)
    }

    async fn activation_facts(
        &self,
        channel: u64,
        _: ShadowProvider,
    ) -> Result<ActivationFacts, String> {
        let rows = activation_rows(&self.pool, &channel.to_string(), "gateway")
            .await
            .map_err(|error| error.to_string())?;
        Ok(ActivationFacts {
            open_intake: rows.open_intake,
            runner_sessions: rows.foreign_sessions,
            node_override: None,
        })
    }

    async fn intake_fence(&self, channel: u64, _: ShadowProvider) -> Result<FencedFacts, String> {
        let (hold, rows, queued_bodies) =
            fenced_activation_rows(&self.pool, &channel.to_string(), "gateway")
                .await
                .map_err(|error| error.to_string())?;
        self.fenced
            .lock()
            .unwrap()
            .push((rows.open_intake, queued_bodies));
        Ok(FencedFacts {
            hold,
            facts: ActivationFacts {
                open_intake: rows.open_intake,
                runner_sessions: rows.foreign_sessions,
                node_override: None,
            },
            queued_bodies,
        })
    }

    fn local_custody(&self, channel: u64, provider: ShadowProvider) -> Result<Custody, String> {
        self.base.local_custody(channel, provider)
    }

    fn legacy(&self) -> Arc<dyn LegacyView> {
        self.base.legacy()
    }

    fn legacy_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
        self.base.legacy_busy(channel)
    }

    fn relaying(&self, channel: u64) -> bool {
        self.base.relaying(channel)
    }

    fn adopted(&self, channel: u64, provider: ShadowProvider) {
        self.base.adopted(channel, provider);
    }
}

/// Keeps SQL and blocking transcript reads from implicitly advancing the paused clock.
struct Clock(tokio::task::JoinHandle<()>);

impl Clock {
    fn paused() -> Self {
        tokio::time::pause();
        Self(tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        }))
    }

    async fn advance(&self, by: Duration) {
        // SQL setup pauses at a fractional timer tick; cross Tokio's rounded sleep deadline.
        let by = by + Duration::from_millis(1);
        if adoption(CHANNEL) != Adoption::Deferred {
            tokio::time::advance(by).await;
            wall_yield(Duration::from_millis(40)).await;
            return;
        }
        let completed = hook_reached(Step::DeferredTick, || {});
        tokio::time::advance(by).await;
        wait_until("real Deferred iteration finished", || {
            completed.load(Ordering::SeqCst) || adoption(CHANNEL) != Adoption::Deferred
        })
        .await;
    }

    async fn tick(&self) {
        self.advance(Duration::from_secs(5)).await;
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.abort();
        tokio::time::resume();
    }
}

async fn wall_yield(by: Duration) {
    let since = std::time::Instant::now();
    while since.elapsed() < by {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
}

async fn wait_until(why: &str, done: impl Fn() -> bool) {
    let since = std::time::Instant::now();
    while !done() {
        assert!(since.elapsed() < Duration::from_secs(10), "{why}");
        wall_yield(Duration::from_millis(1)).await;
    }
}

struct PgCase {
    open: Open,
    io: Arc<PgIo>,
    expired: bool,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl PgCase {
    fn new(pool: PgPool, expired: bool) -> Self {
        let open = Open::new();
        if expired {
            open.close();
            open.legacy.frontier.store(0, Ordering::SeqCst);
            *open.io.custody.lock().unwrap() = Ok(Custody::Row);
        }
        let io = Arc::new(PgIo {
            base: Arc::clone(&open.io),
            pool,
            fenced: Mutex::default(),
        });
        Self {
            open,
            io,
            expired,
            tasks: Vec::new(),
        }
    }

    async fn start(&mut self) {
        let reached = hook_reached(Step::DeferredStarted, || {});
        p5::set_test_root(Some(self.open.harness._runtime.path()));
        let parts = || HostParts {
            io: Arc::clone(&self.io),
            runtime_root: Some(root(&self.open.harness)),
            gate: Arc::clone(&self.open.harness.gate),
            readiness: Arc::clone(&self.open.ready),
        };
        self.tasks = start(ShadowProvider::Claude, true, parts);
        wait_until("actual Deferred retry entered", || {
            reached.load(Ordering::SeqCst)
        })
        .await;
        self.assert_waiting();
    }

    async fn eligible(&self, clock: &Clock) {
        if !self.expired {
            self.open.close();
        }
        for _ in 0..4 {
            clock.tick().await;
        }
        if self.expired {
            clock.advance(Duration::from_secs(40 * 60)).await;
        }
    }

    fn assert_waiting(&self) {
        assert_eq!(adoption(CHANNEL), Adoption::Deferred);
        assert!(!self.open.harness.store.has_channel_dir(CHANNEL));
        assert!(!self.open.ready.is_ready(CHANNEL));
        assert_eq!(self.open.alarms(), []);
    }

    fn samples(&self) -> Vec<(i64, i64)> {
        self.io.fenced.lock().unwrap().clone()
    }

    async fn stop(mut self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

async fn retryable_parent(pool: &PgPool) -> i64 {
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, labels, capabilities, last_heartbeat_at)
         VALUES ('worker', 'online', '[]',
            '{\"intake_worker\":{\"enabled\":true,\"providers\":[\"claude\"]}}', NOW())",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, channel_id, user_msg_id,
            request_owner_id, user_text, turn_kind, agent_id, provider, status,
            admission_kind, completed_at
         ) VALUES ('worker', 'leader', $1, 'deferred-fence-parent', 'user', 'hi',
            'standard', 'agent', 'claude', 'failed_pre_accept', 'local', NOW()) RETURNING id",
    )
    .bind(CHANNEL.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn independent_pool(url: &str) -> PgPool {
    crate::db::postgres::connect_test_pool_with_max_connections(url, "Deferred fence tests", 1)
        .await
        .unwrap()
}

async fn child_count(pool: &PgPool, parent: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id = $1")
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn sweep_before(url: String, parent: i64) {
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let pool = independent_pool(&url).await;
                let outcome = sweep_failed_pre_accept_once(&pool, "leader", 5, 60, None)
                    .await
                    .unwrap();
                assert!(matches!(outcome,
                    FailedPreAcceptSweepOutcome::Retried { source_id, .. } if source_id == parent));
                assert_eq!(child_count(&pool, parent).await, 1);
                pool.close().await;
            });
    })
    .join()
    .unwrap();
}

async fn sweep_first(expired: bool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let parent = retryable_parent(&pool).await;
    let mut case = PgCase::new(pool.clone(), expired);
    let clock = Clock::paused();
    case.start().await;
    assert_eq!(
        activation_rows(&pool, &CHANNEL.to_string(), "gateway")
            .await
            .unwrap()
            .open_intake,
        0
    );
    let url = db.database_url.clone();
    let reached = hook_reached(Step::BeforeFence, move || sweep_before(url, parent));
    case.eligible(&clock).await;
    wait_until("BeforeFence actual sweep finished", || {
        reached.load(Ordering::SeqCst)
    })
    .await;
    wait_until("fresh fence observed the committed retry child", || {
        !case.samples().is_empty()
    })
    .await;
    assert!(
        case.samples().iter().all(|sample| *sample == (1, 0)),
        "fresh facts must replace pre-fence facts: {:?}",
        case.samples()
    );
    assert_eq!(child_count(&pool, parent).await, 1);
    case.assert_waiting();
    case.stop().await;
    drop(clock);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn sweep_before_normal_deferred_fence_observes_fresh_child_pg() {
    if isolated(concat!(
        module_path!(),
        "::sweep_before_normal_deferred_fence_observes_fresh_child_pg"
    )) {
        sweep_first(false).await;
    }
}
