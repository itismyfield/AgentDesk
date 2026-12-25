//! The re-post turn sends through the channel writer's lease, gate and ledger, never beside
//! another post of the channel.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use sqlx::PgPool;
use tokio::sync::Notify;

use crate::services::tui_o::writer::deliver::Step;
use crate::services::tui_o::writer::test_support::{BOT, CHANNEL, FakePort, Harness, piece, unit};

#[path = "reply_repost_tests.rs"]
mod reply_repost;
use super::repost_probe::absent_evidence;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::tui_o::repost::admission::{Admitter, OriginalAttempt};
use crate::services::tui_o::repost::dispatch::{self, Admission};
use crate::services::tui_o::repost::identity::PieceKey;
use crate::services::tui_o::repost::io::probe::ProbeRead;
use crate::services::tui_o::repost::io::probe::evidence::{EvidenceScope, RunScope};
use crate::services::tui_o::repost::io::probe::matcher::ObservedMessage;
use crate::services::tui_o::repost::o_piece_attempts::attempts;
use crate::services::tui_o::repost::o_piece_delivery::load;
use crate::services::tui_o::repost::provenance::ProvenanceLog;
use crate::services::tui_o::repost::runner::{DispatchIntent, Runner, TurnWriter};
use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, RepostEnvelope, WireOutcome,
};

fn key(native_key: &str) -> PieceKey {
    PieceKey::new(unit(native_key), 0).unwrap()
}

/// Admits `native_key` as an uncertain on original of `payload`, slot 0 spent.
async fn admitted(pool: &PgPool, native_key: &str, payload: &str) -> PieceKey {
    let dir = tempfile::tempdir().unwrap();
    let mut log = ProvenanceLog::open(&dir.path().join("s.jsonl")).unwrap();
    let admitter = Admitter::new(pool, "node-a", BOT);
    let original = OriginalAttempt {
        serial: 3,
        key: key(native_key),
        payload: payload.into(),
        anchor: 40,
    };
    admitter.adopt_uncertain(&mut log, &original).await.unwrap();
    original.key
}

fn run_scope() -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: "run-f6".into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

/// Re-post reads answer from the writer port's history. A send counts each request that leaves;
/// it may draw one 429 first, and it may stay in flight until `release`.
#[derive(Default)]
struct Io {
    port: Option<Arc<FakePort>>,
    reads: AtomicUsize,
    hidden_message: AtomicU64,
    wire: Arc<AtomicUsize>,
    /// Requests in flight now.
    active: Arc<AtomicUsize>,
    throttle_first: AtomicBool,
    hold: AtomicBool,
    /// Notified once a request waits, after its 429 or while held.
    waiting: Arc<Notify>,
    release: Arc<Notify>,
    outcome: Mutex<Option<WireOutcome>>,
    drop_count: Mutex<Option<Arc<AtomicUsize>>>,
    dropped_count: Arc<Mutex<Vec<usize>>>,
    /// Every request body as it would leave.
    bodies: Mutex<Vec<serde_json::Value>>,
}

struct ObserveRequestDrop(Option<Arc<AtomicUsize>>, Arc<Mutex<Vec<usize>>>);

impl Drop for ObserveRequestDrop {
    fn drop(&mut self) {
        if let Some(count) = &self.0 {
            self.1.lock().unwrap().push(count.load(Ordering::SeqCst));
        }
    }
}

impl Io {
    fn over(port: &Arc<FakePort>) -> Arc<Self> {
        Arc::new(Self {
            port: Some(Arc::clone(port)),
            ..Self::default()
        })
    }

    fn wire(&self) -> usize {
        self.wire.load(Ordering::SeqCst)
    }

    fn seen(&self, channel: u64) -> Vec<ObservedMessage> {
        let Some(port) = &self.port else {
            return Vec::new();
        };
        let history = port.history.lock().unwrap();
        let hidden = self.hidden_message.load(Ordering::SeqCst);
        let observed = history
            .iter()
            .filter(|message| message.id != hidden)
            .map(|message| ObservedMessage {
                id: message.id,
                channel_id: channel,
                author_id: message.author_id,
                content: message.content.clone(),
                rich_embeds: 0,
                footers: Vec::new(),
                nonce: None,
            });
        observed.collect()
    }
}

impl ProbeRead for Io {
    fn credentials(&self) -> String {
        "creds".into()
    }

    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<ObservedMessage>, String>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let found = self.seen(channel).into_iter().find(|seen| seen.id == id);
        async move { Ok(found) }
    }

    fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> impl Future<Output = Result<Vec<ObservedMessage>, String>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let mut page: Vec<_> = (self.seen(channel).into_iter())
            .filter(|seen| before.is_none_or(|before| seen.id < before))
            .collect();
        page.sort_by_key(|seen| std::cmp::Reverse(seen.id));
        page.truncate(limit.into());
        async move { Ok(page) }
    }
}

impl BoundedTransport for Io {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static {
        let body = serde_json::to_value(
            envelope.message(poise::serenity_prelude::MessageFlags::SUPPRESS_EMBEDS),
        )
        .unwrap();
        self.bodies.lock().unwrap().push(body.clone());
        let footer = crate::services::tui_o::repost::send::component_footer(
            &body["components"],
            body["nonce"].as_str(),
        );
        let content = body["content"].as_str().unwrap_or_default().to_owned();
        let (wire, active) = (Arc::clone(&self.wire), Arc::clone(&self.active));
        let (waiting, release) = (Arc::clone(&self.waiting), Arc::clone(&self.release));
        let throttle = self.throttle_first.load(Ordering::SeqCst);
        let hold = self.hold.load(Ordering::SeqCst);
        let port = self.port.clone();
        let outcome = self.outcome.lock().unwrap().clone();
        let drop_count = self.drop_count.lock().unwrap().clone();
        let dropped_count = Arc::clone(&self.dropped_count);
        async move {
            let _drop = ObserveRequestDrop(drop_count, dropped_count);
            if let Some(outcome @ WireOutcome::Unsent(_)) = outcome.clone() {
                return outcome;
            }
            let leave = || guard.begin().map(|()| wire.fetch_add(1, Ordering::SeqCst));
            if let Err(reason) = leave() {
                return WireOutcome::Unsent(reason);
            }
            if throttle {
                guard.throttled();
                if outcome == Some(WireOutcome::Throttled(None)) {
                    return WireOutcome::Throttled(None);
                }
                waiting.notify_one();
                release.notified().await;
                if let Err(reason) = leave() {
                    return WireOutcome::Unsent(reason);
                }
            }
            active.fetch_add(1, Ordering::SeqCst);
            if hold {
                waiting.notify_one();
                release.notified().await;
            }
            active.fetch_sub(1, Ordering::SeqCst);
            if let Some(outcome) = outcome {
                return outcome;
            }
            // Discord ids grow, so the re-post lands after everything the channel already holds.
            let id = port.map_or(9_000, |port| port.say(BOT, &content).id);
            WireOutcome::Created(CreatedMessage {
                id,
                author_id: BOT,
                content,
                footers: footer.into_iter().collect(),
            })
        }
    }
}

/// Evidence for `key` as this run would gather it now.
async fn evidence(pool: &PgPool, key: &PieceKey) -> DispatchIntent<'static> {
    let row = load(pool, key).await.unwrap().unwrap();
    let spent = attempts(pool, key).await.unwrap();
    let scope = EvidenceScope::of(&row, &spent, &run_scope()).unwrap();
    DispatchIntent::Auto(Box::new(absent_evidence(scope, run_scope())))
}

// Delivery and turn selection share the ordinary gateway contract despite stale home state.
#[tokio::test(flavor = "current_thread")]
async fn residual_home_row_does_not_change_writer_or_turn_host_pg() {
    use crate::services::provider::ProviderKind;
    use crate::services::turn_host::{self, ExecutionMode, HerdrRefusal, TurnHost};

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _hosts = crate::config::session_hosts::force_for_test(Some("mini"), &[]);
    let _channels = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = CHANNEL.to_string();
    let poison_epoch = i64::MAX - 7;
    sqlx::query(
        "INSERT INTO o_channel_homes
          (channel_id, provider, state, holder, target, epoch, renewed_at, detail)
         VALUES ($1, 'codex', 'worker', 'stale-remote', NULL, $2,
                 NOW() - INTERVAL '1 year', 'poison: ignore this home authority')",
    )
    .bind(&channel)
    .bind(poison_epoch)
    .execute(&pool)
    .await
    .unwrap();
    let read = || async {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT row_to_json(h)::jsonb FROM o_channel_homes h WHERE channel_id=$1",
        )
        .bind(&channel)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let before = read().await;
    assert_eq!(before["epoch"], poison_epoch);
    assert_eq!(before["holder"], "stale-remote");
    assert_eq!(before["provider"], "codex");
    let harness = Harness::new();
    let mut writer = harness.writer();
    harness.gate.acquired();
    let posted = writer
        .deliver(&piece("poison-home", "ignored-home-row"))
        .await;
    let provider = ProviderKind::Claude;
    let key = || async { None };
    assert_eq!(posted, Step::Done);
    assert_eq!(
        turn_host::refusal_before_turn(
            Some(&pool),
            &provider,
            CHANNEL,
            key,
            ExecutionMode::NonTerminal
        )
        .await,
        Some(turn_host::HerdrRefusal::HostUnconfigured)
    );
    assert!(matches!(
        turn_host::for_key(
            Some(&pool),
            &provider,
            CHANNEL,
            None,
            ExecutionMode::NonTerminal
        )
        .await,
        TurnHost::NonTerminal
    ));
    assert!(matches!(
        turn_host::refusal_before_turn(
            Some(&pool),
            &provider,
            CHANNEL,
            key,
            ExecutionMode::Interactive
        )
        .await,
        Some(HerdrRefusal::HostUnconfigured)
    ));
    assert!(matches!(
        turn_host::for_turn(Some(&pool), &provider, CHANNEL, None).await,
        TurnHost::Refused(HerdrRefusal::HostUnconfigured)
    ));
    assert_eq!(harness.port.posts(), ["ignored-home-row"]);
    assert_eq!(read().await, before, "residual home row is untouched");
    pool.close().await;
    db.drop().await;
}

mod activation {
    use super::*;
    use std::time::Duration;
    use tokio::sync::watch;

    #[tokio::test]
    async fn repost_failed_dispatch_outcomes_warn_pg() {
        use crate::test_support::wait::await_within;
        use tracing::instrument::WithSubscriber;

        const PAYLOAD: &str = "private re-post payload";
        crate::logging::test_capture::pin_callsite_interest();
        let log = tempfile::NamedTempFile::new().unwrap();
        let subscriber = tracing::Dispatch::new(
            tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(log.reopen().unwrap())
                .finish(),
        );
        // The cap times the dispatches, not the wait for the shared PostgreSQL test lock.
        let db = TestPostgresDb::create().await;
        let keys = await_within(
            async move {
                let pool = db.connect_and_migrate().await;
                let mut keys = Vec::new();
                for (label, outcome) in [
                    ("withdrawn", None),
                    ("refused", Some(WireOutcome::Refused(403))),
                    ("throttled", Some(WireOutcome::Throttled(None))),
                    ("timed_out", Some(WireOutcome::TimedOut)),
                ] {
                    let key = admitted(&pool, &format!("dispatch-warn-{label}"), PAYLOAD).await;
                    let harness = Harness::new();
                    harness.port.use_fast_settlement();
                    harness.gate.acquired();
                    let (stop, stopped) = watch::channel(false);
                    let mut writer = harness.writer().with_repost_stop(stopped);
                    writer.set_live(true);
                    let io = Io::over(&harness.port);
                    let withdrawn = outcome.is_none();
                    io.throttle_first.store(
                        outcome == Some(WireOutcome::Throttled(None)),
                        Ordering::SeqCst,
                    );
                    *io.outcome.lock().unwrap() = outcome;
                    let mut runner = Runner::new(pool.clone(), BOT, run_scope());
                    let admission =
                        runner.try_next_dispatch(&mut writer, evidence(&pool, &key).await);
                    let Admission::Granted { permit, lease } = admission.await.unwrap() else {
                        panic!("granted");
                    };
                    if withdrawn {
                        stop.send_replace(true);
                    }
                    dispatch::start(&mut writer, permit, lease, &*io)
                        .await
                        .finish(&mut writer, &pool)
                        .await
                        .unwrap();
                    assert_eq!(io.wire(), usize::from(!withdrawn), "{label}");
                    keys.push((label, key));
                }
                pool.close().await;
                db.drop().await;
                keys
            }
            .with_subscriber(subscriber),
            Duration::from_secs(60),
        )
        .await;

        let log = std::fs::read_to_string(log.path()).unwrap();
        let events: Vec<_> = log
            .lines()
            .filter(|line| line.contains("re-post dispatch settled"))
            .collect();
        let levels: Vec<_> = events
            .iter()
            .map(|line| line.split_whitespace().next().unwrap())
            .collect();
        assert_eq!(levels, ["WARN"; 4], "{events:#?}");
        for (event, (label, key)) in events.into_iter().zip(keys) {
            assert!(event.contains(&format!("outcome={label:?}")), "{event}");
            assert!(event.contains(&format!("channel={CHANNEL} ")), "{event}");
            assert!(event.contains(&format!("key={key:?}")), "{event}");
            assert!(event.contains("slot=1 "), "{event}");
            assert!(!event.contains(PAYLOAD), "{event}");
            if label == "withdrawn" {
                assert!(event.contains("reason=\"writer_not_live\""), "{event}");
            }
        }
    }
}

#[path = "always_on_repost_tests.rs"]
mod always_on;
