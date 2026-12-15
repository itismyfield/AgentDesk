//! A kept port is still driven on the polls whose observation the memo answers.
use super::*;
use crate::services::discord::inflight;
use crate::services::discord::turn_finalizer::{
    native_prepare::BootInputs,
    operator_release,
    terminal_handler::native_supply::{self, BOOT_RECORDS, RECEIPT_SUBMISSIONS},
};
use crate::services::tui_input::human_frame::history::v2::Registry;
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, Snapshot, Terminal,
};
use crate::services::tui_o::writer::input_facts::native::{Barrier, Registration, terminal::Tail};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::test_support::wait::{WAIT_CAP, await_within};
use serde_json::json;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

type Held<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// The real port, counting its retry, snapshot and Idle abstain calls and what it is handed.
/// A set `stamp` replaces the registrations fingerprint of each offered observation.
struct Counted {
    inner: Arc<dyn EvidencePort>,
    calls: [AtomicUsize; 4],
    rejected_offers: AtomicUsize,
    receipt_lock: Mutex<Option<std::fs::File>>,
    direct_snapshots: AtomicUsize,
    before_receipt: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    stamp: std::sync::Mutex<Option<String>>,
}
fn port_for(f: &Fixture, shared: &Arc<SharedData>, capture: &SupplyCapture) -> NativePort {
    let bindings = capture.bindings.clone();
    native_supply::port(f.ticket.channel_id, shared.clone(), bindings)
}

fn counted(real: NativePort) -> (Arc<Counted>, NativePort) {
    let counters = Arc::new(Counted {
        inner: real.inner,
        calls: Default::default(),
        rejected_offers: Default::default(),
        receipt_lock: Default::default(),
        direct_snapshots: Default::default(),
        before_receipt: Default::default(),
        stamp: Default::default(),
    });
    (counters.clone(), NativePort { inner: counters })
}
impl EvidencePort for Counted {
    fn snapshot(&self, origin: NoticeOrigin) -> Held<'_, Result<Snapshot, String>> {
        self.calls[1].fetch_add(1, Ordering::SeqCst);
        self.direct_snapshots.fetch_add(1, Ordering::SeqCst);
        self.inner.snapshot(origin)
    }
    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        known: Option<&'a [u64]>,
    ) -> Held<'a, Result<Option<Snapshot>, String>> {
        Box::pin(async move {
            let snapshot = self.inner.snapshot_since(origin, known).await;
            if matches!(snapshot, Ok(Some(_))) {
                self.calls[1].fetch_add(1, Ordering::SeqCst);
            }
            snapshot
        })
    }
    fn offer(
        &self,
        mut observed: Observation,
        mut current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Held<'_, Result<bool, String>> {
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        if let Some(stamp) = self.stamp.lock().unwrap().clone() {
            observed.registrations_fingerprint = stamp.clone();
            current.registrations_fingerprint = stamp;
        }
        Box::pin(async move {
            let result = self.inner.offer(observed, current, index, origin).await;
            if result.is_err() {
                self.rejected_offers.fetch_add(1, Ordering::SeqCst);
            }
            result
        })
    }
    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<Barrier>, Vec<Barrier>),
        idle: bool,
        origin: NoticeOrigin,
    ) -> Held<'_, Result<(), String>> {
        self.calls[2].fetch_add(usize::from(idle), Ordering::SeqCst);
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        self.inner.abstain(observed, current, proofs, idle, origin)
    }
    fn receipt(
        &self,
        observed: Observation,
        current: Observation,
        origin: NoticeOrigin,
    ) -> Held<'_, Result<(), String>> {
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let before = self.before_receipt.lock().unwrap().take();
            if let Some(apply) = before {
                apply();
            }
            let lock = self.receipt_lock.lock().unwrap().take();
            if let Some(file) = &lock {
                file.try_lock().unwrap();
            }
            self.inner.receipt(observed, current, origin).await
        })
    }
    fn terminal(
        &self,
        observed: Observation,
        ticket: Registration,
        tail: Tail,
        origin: NoticeOrigin,
    ) -> Held<'_, Terminal> {
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        self.inner.terminal(observed, ticket, tail, origin)
    }
    fn retry(&self) -> Held<'_, ()> {
        self.calls[0].fetch_add(1, Ordering::SeqCst);
        self.inner.retry()
    }
}

async fn poll(capture: &mut SupplyCapture, port: &NativePort) {
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(port).await;
}

#[tokio::test(start_paused = true)]
async fn idle_native_retries_skip_the_mailbox_observation_without_custody() {
    let shared = b2b_shared(None);
    let channel = ChannelId::new(73369830);
    drop(shared.mailbox(channel));
    let mut barrier = shared.mailboxes.install_health_barrier_for_test(channel);
    await_within(shared.mailbox(channel).try_snapshot(), WAIT_CAP)
        .await
        .unwrap();
    barrier.first_answered().await;

    let bindings = crate::services::tui_o::writer::binding::ChannelBindingLog::new(
        channel.get(),
        ShadowProvider::Claude,
    );
    let port = native_supply::port(channel.get(), shared, Arc::new(bindings));
    for _ in 0..2 {
        await_within(port.inner.retry(), WAIT_CAP).await;
    }
}

/// A registered native turn without custody yet, its capture and the counted real port.
struct Rig {
    runtime: crate::config::TestRuntimeRootGuard,
    db: crate::db::test_postgres_db::TestPostgresDb,
    pool: sqlx::PgPool,
    f: Fixture,
    shared: Arc<SharedData>,
    turn: (TurnKey, Arc<CancelToken>),
    capture: SupplyCapture,
    counted: Arc<Counted>,
    port: NativePort,
}
impl Rig {
    /// A withdrawn input's notice needs the pool, so its one connection lets a test starve it.
    async fn new(channel: u64, withdraw: bool) -> Self {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = match withdraw {
            true => db.connect_and_migrate_with_max_connections(1).await,
            false => db.connect_and_migrate().await,
        };
        let f = Fixture::at(runtime.path().join("runtime/kept-port.json"), channel, true);
        supply_rows(&f, withdraw, true);
        let shared = b2b_shared(Some(pool.clone()));
        let turn = b2b_active(&f, &shared).await;
        b2b_row(&f);
        let capture = SupplyCapture::new(&f, &runtime.path().join("kept-port-store"), true);
        let real = port_for(&f, &shared, &capture);
        let (counted, port) = counted(real);
        Self {
            runtime,
            db,
            pool,
            f,
            shared,
            turn,
            capture,
            counted,
            port,
        }
    }
    fn calls(&self) -> [usize; 4] {
        self.counted
            .calls
            .each_ref()
            .map(|c| c.load(Ordering::SeqCst))
    }
    fn saved(&self) -> crate::services::tui_input::human_frame::history::v2::native::Settlement {
        let (history, ticket) = (&self.f.history, &self.f.ticket);
        history.native_settlement("native-fixture", ticket).unwrap()
    }
    fn receipts(&self) -> Vec<String> {
        let mut seen = (self.f.history.native_classification_registrations()).unwrap();
        seen.remove(0).receipts.clone()
    }
    async fn custody(&self) {
        let (key, actor) = self.turn.clone();
        supply_register(&self.f, &self.shared, key, Some(actor)).await;
    }
    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

use crate::services::discord::turn_completion_events::subscribe_turn_completion_events as completions;

#[tokio::test]
async fn a_cleanup_left_by_a_failed_submit_is_finished_by_the_kept_ports_retry_pg() {
    let mut rig = Rig::new(83850022, true).await;
    rig.custody().await;
    let mut events = completions(&rig.shared);
    // The only connection is busy, so the notice cannot be queued: the result is saved and its
    // cleanup stays owed.
    let held = rig.pool.acquire().await.unwrap();
    poll(&mut rig.capture, &rig.port).await;
    let owed = rig.saved();
    assert!(owed.outcome.is_some() && !owed.cleanup_complete && events.try_recv().is_err());
    drop(held);
    let retried = rig.calls()[0];
    poll(&mut rig.capture, &rig.port).await;
    let done = rig.saved();
    assert_eq!(
        (rig.calls()[0], &done.outcome),
        (retried + 1, &owed.outcome)
    );
    assert!(done.cleanup_complete && events.try_recv().unwrap().queue_is_eligible());
    rig.close().await;
}

#[tokio::test]
async fn a_held_native_offer_resumes_after_turn_owner_returns_pg() {
    use serenity::model::id::{MessageId, UserId};

    let mut rig = Rig::new(83850025, false).await;
    rig.custody().await;
    let (key, actor) = &rig.turn;
    let mailbox = rig.shared.mailbox(key.channel_id);
    let user = UserId::new(7);
    let message = MessageId::new(key.user_msg_id);
    let successor = CancelToken::from_persisted_turn_nonce(actor.turn_nonce().map(str::to_owned));
    mailbox
        .restore_active_turn(Arc::new(successor), user, message)
        .await;
    let mut events = completions(&rig.shared);

    for _ in 0..3 {
        poll(&mut rig.capture, &rig.port).await;
    }
    assert_eq!(rig.counted.rejected_offers.load(Ordering::SeqCst), 1);
    assert!(rig.saved().outcome.is_none() && events.try_recv().is_err());

    mailbox
        .restore_active_turn(actor.clone(), user, message)
        .await;
    poll(&mut rig.capture, &rig.port).await;
    let saved = rig.saved();
    assert_eq!(saved.outcome.unwrap().disposition, Disposition::Executed);
    assert!(saved.cleanup_complete && events.try_recv().unwrap().queue_is_eligible());
    poll(&mut rig.capture, &rig.port).await;
    assert!(events.try_recv().is_err());
    rig.close().await;
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    fn subscribe(level: tracing::Level) -> (Self, tracing::subscriber::DefaultGuard) {
        let logs = Self::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(level)
            .with_writer(move || writer.clone())
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

#[tokio::test]
async fn executed_native_cleanup_retries_without_a_new_stamp() {
    use crate::services::tui_o::shadow::capture::Fingerprint;

    let runtime = crate::config::TestRuntimeRootGuard::new();
    let fixture = Fixture::at(runtime.path().join("runtime/retry.json"), 83850033, true);
    supply_rows(&fixture, false, true);
    {
        let source = fixture.ticket.source.as_ref().unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&source.transcript)
            .unwrap();
        let child = serde_json::json!({"type":"progress","isSidechain":true,
            "sessionId":source.session_id,"agentId":"child","data":{"type":"agent_progress"}});
        writeln!(file, "{child}").unwrap();
    }
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&fixture, &shared).await;
    b2b_row(&fixture);
    supply_register(&fixture, &shared, key, Some(actor.clone())).await;
    let channel = key.channel_id;
    let mailbox = shared.mailbox(channel);
    let row = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        channel.get(),
    );

    // A separate control registry lets the drive read its result while the mailbox's
    // exact release contends on a real registry lock.
    let control_path = runtime.path().join("runtime/retry-control.json");
    let control = Registry::at(control_path.clone());
    let prepared = NativePrepared::capture(
        &fixture.history,
        "native-fixture",
        fixture.ticket.clone(),
        key,
        Some(actor.clone()),
        &shared,
    )
    .await
    .unwrap();
    prepared.install_control(&control, &shared).await.unwrap();
    let lock = std::fs::File::create(control_path.with_extension("lock")).unwrap();
    lock.try_lock().unwrap();

    let mut events = completions(&shared);
    let mut capture = SupplyCapture::new(&fixture, &runtime.path().join("retry-store"), true);
    await_within(capture.poll(&shared), WAIT_CAP).await;
    let saved = || {
        fixture
            .history
            .native_boot_record("native-fixture", &fixture.ticket)
            .unwrap()
    };
    assert_eq!(
        saved().settlement.outcome.unwrap().disposition,
        Disposition::Executed
    );
    assert_eq!(mailbox.has_active_turn().await, Ok(true));
    lock.unlock().unwrap();
    control.adopt_native_records(&[saved()]).unwrap();
    lock.try_lock().unwrap();

    let (logs, _logs) = Captured::subscribe(tracing::Level::INFO);
    let port = || native_supply::port(channel.get(), shared.clone(), capture.bindings.clone());
    tokio::time::pause();
    // A reopened port retries immediately. The same deferral should produce only one INFO.
    await_within(port().inner.retry(), WAIT_CAP).await;
    let kept = port();
    let attempted_at = Instant::now();
    await_within(kept.inner.retry(), WAIT_CAP).await;
    assert_eq!(mailbox.has_active_turn().await, Ok(true));
    assert!(!saved().settlement.cleanup_complete && events.try_recv().is_err());

    let stamp = || {
        (
            fixture.history.native_classification_revision().unwrap(),
            Fingerprint::of(&std::fs::metadata(&row).unwrap()).unwrap(),
        )
    };
    let held_stamp = stamp();
    lock.unlock().unwrap();
    assert_eq!(stamp(), held_stamp);
    assert!(Arc::ptr_eq(
        &mailbox.cancel_token().await.unwrap().unwrap(),
        &actor
    ));

    tokio::time::advance(Duration::from_millis(750)).await;
    await_within(kept.inner.retry(), WAIT_CAP).await;
    assert_eq!(
        mailbox.has_active_turn().await,
        Ok(false),
        "the exact mailbox lease must release at the 750ms retry",
    );
    assert!(attempted_at.elapsed() < Duration::from_secs(1));
    assert!(saved().settlement.cleanup_complete);
    assert!(events.try_recv().unwrap().queue_is_eligible());
    assert!(!row.exists());
    let logs = logs.text();
    assert_eq!(
        logs.lines()
            .filter(|line| line.contains("native settlement pending")
                && line.contains("native cleanup deferred"))
            .count(),
        1,
        "unchanged native cleanup deferral must be reported once: {logs}",
    );
}

/// A watcher-owned native turn in custody whose transcript already proves it Done.
async fn proven_terminal_watcher_turn(channel: u64) -> Rig {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::discord::{self as discord, turn_finalizer::watcher_backstop};

    let rig = Rig::new(channel, false).await;
    let key = rig.turn.0;
    let channel = key.channel_id;
    let mut row =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
    row.runtime_kind = Some(ClaudeTui);
    row.last_offset = std::fs::metadata(row.output_path.as_deref().unwrap())
        .unwrap()
        .len();
    inflight::save_inflight_state(&row).unwrap();
    let session = row.tmux_session_name.clone().unwrap();
    crate::services::tmux_common::write_tmux_runtime_kind_marker(&session, ClaudeTui).unwrap();
    rig.shared.tmux_watchers.insert(
        channel,
        discord::TmuxWatcherHandle {
            tmux_session_name: session,
            output_path: row.output_path.unwrap(),
            paused: Arc::default(),
            resume_offset: Arc::default(),
            cancel: Arc::default(),
            pause_epoch: Arc::default(),
            turn_delivered: Arc::default(),
            last_heartbeat_ts_ms: Arc::new(discord::tmux_watcher_now_ms().into()),
        },
    );
    rig.shared
        .tmux_relay_coord(channel)
        .confirmed_end_offset
        .store(row.last_offset, Ordering::Release);
    rig.custody().await;
    rig.shared.turn_finalizer.register_start(
        key,
        ProviderKind::Claude,
        RelayOwnerKind::Watcher,
        &rig.shared,
    );
    assert!(watcher_backstop::watcher_backstop_turn_is_terminal(
        &rig.shared,
        key,
        &ProviderKind::Claude,
        false
    ));
    rig
}

#[tokio::test]
async fn a_pulled_native_turn_reoffers_then_warns_with_its_last_error_pg() {
    let mut rig = proven_terminal_watcher_turn(83850034).await;
    let (key, actor) = rig.turn.clone();
    let channel = key.channel_id;
    let (logs, _logs) = Captured::subscribe(tracing::Level::WARN);
    let successor = Arc::new(CancelToken::from_persisted_turn_nonce(
        actor.turn_nonce().map(str::to_owned),
    ));
    let mailbox = rig.shared.mailbox(channel);
    mailbox
        .restore_active_turn(
            successor.clone(),
            serenity::model::id::UserId::new(7),
            serenity::model::id::MessageId::new(key.user_msg_id),
        )
        .await;
    let mut events = completions(&rig.shared);
    poll(&mut rig.capture, &rig.port).await;
    let rejects = || rig.counted.rejected_offers.load(Ordering::SeqCst);
    assert_eq!(rejects(), 1);
    tokio::time::pause();
    for seconds in [2, 15, 1, 1, 1, 2] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
        await_within(poll(&mut rig.capture, &rig.port), WAIT_CAP).await;
    }
    tokio::time::resume();
    assert!(
        rejects() > 1,
        "the unchanged offer was retried after pull-in"
    );
    assert!(rig.saved().outcome.is_none() && events.try_recv().is_err());
    assert!(Arc::ptr_eq(
        mailbox.snapshot().await.cancel_token.as_ref().unwrap(),
        &successor
    ));
    let logs = logs.text();
    let stalled: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("native_settlement_stalled"))
        .collect();
    assert_eq!(stalled.len(), 1, "{logs}");
    assert!(
        stalled[0].contains("native primary episode/actor mismatch"),
        "{logs}"
    );
    rig.close().await;
}

/// A stalled native turn releases its own lease after the re-offers, so a held person input
/// wakes; a contended history lock only delays it, and the turn's receipt lands first.
#[tokio::test]
async fn a_stalled_native_settlement_releases_its_own_actor_lease_pg() {
    let rig = proven_terminal_watcher_turn(83850038).await;
    let (key, _) = rig.turn.clone();
    let channel = key.channel_id;
    let row = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        channel.get(),
    );
    let mailbox = rig.shared.mailbox(channel);
    let session_key = crate::services::discord::adk_session::build_namespaced_session_key(
        &rig.shared.token_hash,
        &ProviderKind::Claude,
        "fixture-pane",
    );
    sqlx::query("INSERT INTO sessions (session_key, provider, status, active_turn_nonce) VALUES ($1, 'claude', 'turn_active', $2)")
        .bind(&session_key)
        .bind(rig.turn.1.turn_nonce().unwrap())
        .execute(&rig.pool).await.unwrap();
    let mut events = completions(&rig.shared);
    let (logs, _logs) = Captured::subscribe(tracing::Level::INFO);
    let history_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(rig.runtime.path().join("runtime/kept-port.lock"))
        .unwrap();
    history_lock.try_lock().unwrap();
    // The native port is never driven: its settlement stalls with the custody actor in place.
    tokio::time::pause();
    for seconds in [2, 15, 1, 1, 1, 2] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    let attempted = async {
        while !logs.text().contains("stalled native turn lease release") {
            tokio::task::yield_now().await;
        }
    };
    await_within(attempted, WAIT_CAP).await;
    assert!(
        mailbox.snapshot().await.cancel_token.is_some(),
        "a contended history lock refuses the release: {}",
        logs.text()
    );
    assert_eq!(
        receipt(&rig, key).await,
        None,
        "a refused release records no receipt"
    );
    drop(history_lock);
    let released = async {
        while mailbox.snapshot().await.cancel_token.is_some() {
            tokio::task::yield_now().await;
        }
    };
    await_within(released, WAIT_CAP).await;
    let cleared = async {
        while row.exists() {
            tokio::task::yield_now().await;
        }
    };
    await_within(cleared, WAIT_CAP).await;
    assert_eq!(receipt(&rig, key).await.as_deref(), Some("failed"));
    // The release publishes MailboxReleased first; the held front wakes on QueueEligible.
    loop {
        let event = await_within(events.recv(), WAIT_CAP).await.unwrap();
        if event.channel_id == channel && event.queue_is_eligible() {
            break;
        }
    }
    await_within(
        async {
            loop {
                let status: String =
                    sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
                        .bind(&session_key)
                        .fetch_one(&rig.pool)
                        .await
                        .unwrap();
                if status == "idle" {
                    break;
                }
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    rig.close().await;
}

/// A stalled native release clears the input's pending hourglass to a single checkmark.
#[tokio::test]
async fn a_stalled_native_release_completes_the_input_reaction_once_pg() {
    use crate::services::discord::turn_view_reconciler as tv;
    use poise::serenity_prelude::{Http, MessageId};

    let rig = proven_terminal_watcher_turn(1_430_000_000_000_008_691).await;
    let (key, http) = (rig.turn.0, Arc::new(Http::new("test-token")));
    let msg = MessageId::new(key.user_msg_id);
    let target = tv::TurnViewTarget::intake_user_message(key.channel_id, msg);
    let started = tv::note_intake_turn_started_current(
        &rig.shared,
        &http,
        key.channel_id,
        msg,
        "queued_replay_input_started",
    );
    assert!(started.await);
    let (logs, _logs) = Captured::subscribe(tracing::Level::INFO);
    tokio::time::pause();
    for s in [2, 15, 1, 1, 1, 2] {
        tokio::time::advance(Duration::from_secs(s)).await;
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    let done = async {
        while !logs.text().contains("operator_released") {
            tokio::task::yield_now().await;
        }
    };
    await_within(done, WAIT_CAP).await;
    let ops = || {
        rig.shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .filter(|op| op.target == target)
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>()
    };
    assert_eq!(ops(), [('⏳', true), ('⏳', false), ('✅', true)]);
    let late = tv::note_intake_turn_completed(
        &rig.shared,
        &http,
        key.channel_id,
        msg,
        key.generation,
        "late_completion",
    );
    assert!(late.await);
    assert_eq!(ops(), [('⏳', true), ('⏳', false), ('✅', true)]);
    rig.close().await;
}

/// The turn's `terminal_outcome`, read without waiting for a row.
async fn receipt(
    rig: &Rig,
    key: crate::services::discord::turn_finalizer::TurnKey,
) -> Option<String> {
    let turn = format!("discord:{}:{}", key.channel_id, key.user_msg_id);
    sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id = $1")
        .bind(turn)
        .fetch_optional(&rig.pool)
        .await
        .unwrap()
        .flatten()
}

/// Output written after the stall proof but before the mailbox removes the token keeps the
/// lease and leaves no receipt, so the turn's own completion records `completed`.
#[tokio::test]
async fn late_output_after_the_stall_proof_keeps_the_lease_pg() {
    let mut rig = proven_terminal_watcher_turn(83850039).await;
    let (key, actor) = rig.turn.clone();
    let channel = key.channel_id;
    let row =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
    let pause = operator_release::ClaimPause::default();
    operator_release::STALL_RELEASE_PAUSE.with(|slot| *slot.borrow_mut() = Some(pause.clone()));
    let (shared, held_actor) = (rig.shared.clone(), actor.clone());
    let release = tokio::spawn(async move {
        let release = operator_release::release_stalled_native;
        release(&shared, &ProviderKind::Claude, key, &held_actor).await
    });
    await_within(pause.0.notified(), WAIT_CAP).await;
    let mut transcript = std::fs::OpenOptions::new()
        .append(true)
        .open(row.output_path.as_deref().unwrap())
        .unwrap();
    let late = serde_json::json!({
        "type": "assistant", "uuid": "late", "apiBlockIndex": 0,
        "sessionId": row.session_id,
        "message": {"id": "late-message", "role": "assistant", "content": [{"type": "text", "text": "late"}],
                    "stop_reason": null},
    });
    writeln!(transcript, "{late}").unwrap();
    pause.1.notify_one();
    let refused = release.await.unwrap();
    operator_release::STALL_RELEASE_PAUSE.with(|slot| slot.borrow_mut().take());
    assert!(refused.is_err(), "{refused:?}");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    await_within(
        rig.shared.turn_finalizer.native_scope(key, &actor),
        WAIT_CAP,
    )
    .await
    .unwrap();
    let held = rig.shared.mailbox(channel).snapshot().await.cancel_token;
    assert!(held.is_some_and(|held| Arc::ptr_eq(&held, &actor)));
    let current =
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).unwrap();
    assert_eq!(current.save_generation, row.save_generation);
    let saved = rig.saved();
    assert!(saved.outcome.is_none() && !saved.extra.contains_key("control_intent"));
    assert_eq!(receipt(&rig, key).await, None);

    writeln!(
        transcript,
        "{}",
        serde_json::json!({"type":"system", "subtype":"turn_duration"})
    )
    .unwrap();
    let mut events = completions(&rig.shared);
    await_within(poll(&mut rig.capture, &rig.port), WAIT_CAP).await;
    assert_eq!(
        rig.saved().outcome.unwrap().disposition,
        Disposition::Executed
    );
    assert!(rig.saved().cleanup_complete);
    assert!(
        rig.shared
            .mailbox(channel)
            .snapshot()
            .await
            .cancel_token
            .is_none()
    );
    assert!(
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get()).is_none()
    );
    assert!(events.try_recv().unwrap().queue_is_eligible());
    assert_eq!(receipt(&rig, key).await.as_deref(), Some("completed"));
    rig.close().await;
}

/// A stalled release whose receipt waits on a locked `turns` row leaves the finalizer free:
/// another channel's terminal is answered while the lock is still held.
#[tokio::test]
async fn a_locked_receipt_row_never_holds_another_channels_terminal_pg() {
    let rig = proven_terminal_watcher_turn(83850040).await;
    let (key, actor) = rig.turn.clone();
    let channel = key.channel_id;
    let turn = format!("discord:{}:{}", channel, key.user_msg_id);
    let mut lock = rig.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO turns (turn_id, channel_id, provider, started_at, finished_at)
         VALUES ($1, $2, 'claude', NOW(), NOW())",
    )
    .bind(&turn)
    .bind(channel.to_string())
    .execute(&mut *lock)
    .await
    .unwrap();
    let other = Fixture::at(
        rig.runtime.path().join("runtime/receipt-isolation.json"),
        83850041,
        true,
    );
    supply_rows(&other, false, true);
    let (other_key, other_actor) = b2b_active(&other, &rig.shared).await;
    b2b_row(&other);
    supply_register(&other, &rig.shared, other_key, Some(other_actor)).await;
    let mut capture = SupplyCapture::new(
        &other,
        &rig.runtime.path().join("receipt-isolation-store"),
        true,
    );
    let other_mailbox = rig.shared.mailbox(other_key.channel_id);
    assert_eq!(other_mailbox.has_active_turn().await, Ok(true));
    let mut events = completions(&rig.shared);
    let (shared, held_actor) = (rig.shared.clone(), actor.clone());
    let release = tokio::spawn(async move {
        let release = operator_release::release_stalled_native;
        release(&shared, &ProviderKind::Claude, key, &held_actor).await
    });
    let waiting = async {
        loop {
            let waits: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&rig.pool)
            .await
            .unwrap();
            if waits > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    await_within(waiting, WAIT_CAP).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    let answered = capture.poll(&rig.shared);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), answered)
            .await
            .is_ok(),
        "another channel's native completion ACK waited on the locked receipt row"
    );
    assert_eq!(other_mailbox.has_active_turn().await, Ok(false));
    assert!(
        inflight::load_inflight_state_read_only(&ProviderKind::Claude, other_key.channel_id.get())
            .is_none()
    );
    assert_eq!(receipt(&rig, other_key).await.as_deref(), Some("completed"));
    let other_saved = other
        .history
        .native_settlement("native-fixture", &other.ticket)
        .unwrap();
    assert!(other_saved.cleanup_complete);
    let notices: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(
        notices
            .iter()
            .any(|event| { event.channel_id == other_key.channel_id && event.queue_is_eligible() })
    );
    assert!(
        !notices
            .iter()
            .any(|event| { event.channel_id == channel && event.queue_is_eligible() })
    );
    let waits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_stat_activity
         WHERE datname = current_database() AND wait_event_type = 'Lock'",
    )
    .fetch_one(&rig.pool)
    .await
    .unwrap();
    assert_eq!(waits, 1, "one owner is waiting for the locked receipt");
    lock.rollback().await.unwrap();
    assert!(await_within(release, WAIT_CAP).await.unwrap().is_ok());
    let cleared = async {
        while inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
            .is_some()
        {
            tokio::task::yield_now().await;
        }
    };
    await_within(cleared, WAIT_CAP).await;
    assert_eq!(receipt(&rig, key).await.as_deref(), Some("failed"));
    rig.close().await;
}

#[tokio::test]
async fn a_cut_source_submits_nothing_until_a_reopened_seed_reads_new_rows_pg() {
    use sha2::Digest;
    let mut rig = Rig::new(83850021, false).await;
    // Populate the seed before custody arrives. An empty view can skip the Idle handoff.
    poll(&mut rig.capture, &rig.port).await;
    assert!(rig.capture.sources.native_reductions() > 0 && rig.receipts().is_empty());
    rig.custody().await;
    // Cut the same inode inside the row the receipt names; the registration offset is 0.
    let path = rig.f.ticket.source.as_ref().unwrap().transcript.clone();
    let bytes = std::fs::read(&path).unwrap();
    let ends = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n');
    let kept = ends.map(|(at, _)| at + 1).nth(1).unwrap();
    let file = std::fs::File::options().append(true).open(&path).unwrap();
    file.set_len(kept as u64).unwrap();
    let (before, capture) = (rig.calls(), &mut rig.capture);
    capture.sources.follow(&mut capture.writer).unwrap();
    let read =
        (capture.sources).capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed);
    assert!(read.is_err(), "the cut halts the channel");
    capture.sources.offer_native(&rig.port).await;
    assert_eq!(
        rig.calls()[3],
        before[3],
        "nothing of the cut prefix is offered"
    );
    assert!(rig.receipts().is_empty() && rig.saved().outcome.is_none());
    // Opened again at the surviving prefix, the source is a new seed and receipts its new row.
    let user = serde_json::json!({"type":"user","uuid":"again","sessionId":"native","message":{"content":"한국어 원본 입력"}});
    let end = serde_json::json!({"type":"system","subtype":"turn_duration"});
    std::io::Write::write_all(&mut &file, format!("{user}\n{end}\n").as_bytes()).unwrap();
    let prefix = hex::encode(sha2::Sha256::digest(&bytes[..kept]));
    let store = rig.runtime.path().join("reopened-store");
    let mut reopened = SupplyCapture::resume_at(&rig.f, &store, true, kept as u64, prefix);
    reopened.poll(&rig.shared).await;
    assert_eq!(rig.receipts(), ["again"]);
    assert_eq!(
        rig.saved().outcome.unwrap().disposition,
        Disposition::Executed
    );
    rig.close().await;
}

async fn restored_receipt(
    root: &std::path::Path,
    channel: u64,
) -> (Fixture, SupplyCapture, NativePort) {
    let f = Fixture::at(root.join("injected_frames.json"), channel, true);
    let row = serde_json::json!({"type":"user", "uuid":"own", "sessionId":"native",
        "message":{"content":f.input["payload"]["frame"]}});
    let path = &f.ticket.source.as_ref().unwrap().transcript;
    std::fs::write(path, format!("{row}\n")).unwrap();
    let mut shared = b2b_shared(None);
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    BootInputs::prepare_off_worker(root.to_owned(), 2)
        .await
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let capture = SupplyCapture::new(&f, &root.join("writer"), true);
    let port = native_supply::port(channel, shared, capture.bindings.clone());
    (f, capture, port)
}

#[tokio::test]
async fn receipt_evidence_reopens_after_a_non_native_rival_is_abandoned() {
    let ns = "native-fixture";
    let blocked: [Result<(), String>; 1] = [Err("native receipt ownership unresolved".into())];
    for extra in [false, true] {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let root = runtime.path().join("runtime");
        let (f, mut capture, real) = restored_receipt(&root, 8926004).await;
        let (counted, port) = counted(real);
        let history = Registry::runtime().unwrap();
        history.note_native_any_key(ns, &f.ticket).unwrap();
        let mut rival = f.input.clone();
        rival["attempt"]["nonce"] = json!("other-attempt");
        history.prepare(ns, &rival).unwrap();
        let channel = f.ticket.channel_id;
        let view = || history.native_classification_for_channel(channel).unwrap();
        let revision = view().revision;
        poll(&mut capture, &port).await;
        assert_eq!(counted.direct_snapshots.swap(0, Ordering::SeqCst), 1);
        let target = json!({"host":"herdr","owner":"other-pane","execution_nonce":"other"});
        let mut b = Fixture::at_target(root.join("b.json"), 8926006, false, target);
        assert!(history.same_control_registry(&f.history));
        b.input["payload"]["frame"] = json!("different body");
        for i in 0..4 {
            b.input["attempt"]["nonce"] = json!(format!("b-{i}"));
            b.ticket.key["attempt"] = b.input["attempt"].clone();
            f.history.prepare("b", &b.input).unwrap();
            f.history.prepare_native("b", &b.ticket).unwrap();
            poll(&mut capture, &port).await;
        }
        assert_eq!(RECEIPT_SUBMISSIONS.take(), blocked);
        assert_eq!(counted.direct_snapshots.load(Ordering::SeqCst), 0);
        assert_eq!(counted.calls[1].load(Ordering::SeqCst), 6);
        assert!(view().registrations[0].receipts.is_empty());
        let abandon = |input: &serde_json::Value| {
            let mut queue = json!({"namespace": ns, "head_injection": f.input});
            queue["refused_inputs"] = json!([{"input":input}]);
            history.project(&queue).unwrap();
        };
        abandon(&rival);
        if extra {
            rival["attempt"]["nonce"] = json!("second");
            let (writer, late) = (f.history.clone(), rival.clone());
            *counted.before_receipt.lock().unwrap() =
                Some(Box::new(move || writer.prepare(ns, &late).unwrap()));
            for _ in 0..2 {
                poll(&mut capture, &port).await;
            }
            assert_eq!(RECEIPT_SUBMISSIONS.take(), blocked);
            assert!(view().registrations[0].receipts.is_empty());
            abandon(&rival);
            let mut raw = history.json().unwrap();
            let live = raw["live"].as_array().unwrap();
            let own = |e: &&serde_json::Value| e["registration"]["key"] == f.ticket.key;
            let mut entry = live.iter().find(own).unwrap().clone();
            entry.as_object_mut().unwrap().remove("registration");
            entry["id"] = json!("keyless");
            entry["events"] = json!([{"kind":"user","row":"own","key":"user:own"}]);
            let passive = json!({"registration":null, "state":"settled", "entry":entry});
            raw["passive"].as_array_mut().unwrap().push(passive);
            let save = |data: &serde_json::Value| {
                let candidate = root.join("passive-test.json");
                std::fs::write(&candidate, data.to_string()).unwrap();
                std::fs::rename(candidate, root.join("injected_frames.json")).unwrap()
            };
            save(&raw);
            poll(&mut capture, &port).await;
            assert_eq!(
                RECEIPT_SUBMISSIONS.take(),
                [Err("native receipt row occupied".into())]
            );
            let reads = counted.direct_snapshots.load(Ordering::SeqCst);
            raw["passive"].as_array_mut().unwrap().rotate_right(1);
            save(&raw);
            poll(&mut capture, &port).await;
            assert!(RECEIPT_SUBMISSIONS.take().is_empty());
            assert_eq!(counted.direct_snapshots.load(Ordering::SeqCst), reads);
            raw["passive"][0]["entry"]["events"] = json!([]);
            save(&raw);
        }
        assert_eq!(view().revision, revision);
        for _ in 0..2 {
            poll(&mut capture, &port).await;
        }
        assert_eq!(RECEIPT_SUBMISSIONS.take(), [Ok(())]);
        assert_eq!(view().registrations[0].receipts, ["own"]);
    }
}

#[tokio::test]
async fn receipt_evidence_ignores_sidechain_growth_after_the_exact_row() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let (f, mut capture, port) = restored_receipt(&runtime.path().join("runtime"), 8926005).await;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.ticket.source.as_ref().unwrap().transcript)
        .unwrap();
    for _ in 0..4 {
        poll(&mut capture, &port).await;
    }
    let registrations = f.history.native_classification_registrations().unwrap();
    assert!(registrations[0].receipts.is_empty());
    for i in 0..3 {
        let before = capture.sources.native_reductions();
        let child = serde_json::json!({"type":"user", "uuid":format!("child-{i}"),
            "sessionId":"native", "isSidechain":true, "message":{"content":"child"}});
        writeln!(file, "{child}").unwrap();
        poll(&mut capture, &port).await;
        assert!(capture.sources.native_reductions() > before);
    }
    assert_eq!(
        RECEIPT_SUBMISSIONS.take(),
        [Err("native receipt identity/hash/key mismatch".into())]
    );
}

fn assert_own_receipt(f: &Fixture) {
    assert_eq!(RECEIPT_SUBMISSIONS.take(), [Ok(())]);
    let registrations = f.history.native_classification_registrations().unwrap();
    assert_eq!(registrations[0].receipts, ["own"]);
}

#[tokio::test]
async fn restored_receipt_resubmits_once_when_its_key_arrives() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let (f, mut capture, port) = restored_receipt(&runtime.path().join("runtime"), 8926002).await;
    poll(&mut capture, &port).await;
    let before = RECEIPT_SUBMISSIONS.take();
    assert!(matches!(before.as_slice(), [Err(_)]));
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    for _ in 0..3 {
        poll(&mut capture, &port).await;
    }
    assert_own_receipt(&f);
}

#[tokio::test]
async fn busy_restored_receipt_retries_on_the_next_poll() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    let (f, mut capture, real) = restored_receipt(&root, 8926003).await;
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let file = std::fs::File::open(root.join("injected_frames.lock")).unwrap();
    let (counted, port) = counted(real);
    *counted.receipt_lock.lock().unwrap() = Some(file);
    poll(&mut capture, &port).await;
    let first = RECEIPT_SUBMISSIONS.take();
    assert!(
        matches!(first.as_slice(), [Err(e)] if Registry::is_native_control_busy(e)),
        "{first:?}"
    );
    poll(&mut capture, &port).await;
    assert_own_receipt(&f);
}

/// A restored input's record refused at an unchanged history is not tried again on every
/// publishing cycle; a new stamp is recorded at once.
#[tokio::test]
async fn a_refused_boot_record_is_tried_once_until_its_input_changes_pg() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 83850031, true);
    supply_rows(&f, false, true);
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let source = f.ticket.source.as_ref().unwrap();
    let own = (
        source.transcript.as_path(),
        0,
        "user",
        Some("own"),
        "한국어 원본 입력",
    );
    assert_eq!(
        f.history.receipt("native-fixture", &f.ticket.key, own),
        Some(true)
    );
    b2b_row(&f);
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    BootInputs::prepare(&root, 2)
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("refused-boot-store"), true);
    let real = port_for(&f, &shared, &capture);
    let (counted, port) = counted(real);
    *counted.stamp.lock().unwrap() = Some("stale".into());
    let saved = || {
        let saved = f.history.native_settlement("native-fixture", &f.ticket);
        saved.unwrap().outcome
    };
    let records = || BOOT_RECORDS.with(std::cell::Cell::get);
    for _ in 0..3 {
        poll(&mut capture, &port).await;
    }
    assert_eq!((records(), saved()), (1, None));
    *counted.stamp.lock().unwrap() = None;
    poll(&mut capture, &port).await;
    assert_eq!(records(), 2);
    assert_eq!(saved().unwrap().disposition, Disposition::Executed);
    pool.close().await;
    db.drop().await;
}

/// The real port names an idle registry by one generation, so a seed's fingerprint memo holds,
/// and a history write is a new generation on the very next snapshot.
#[tokio::test]
async fn the_ports_registry_generation_holds_while_idle_and_moves_on_a_write() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let path = runtime.path().join("runtime/injected_frames.json");
    let f = Fixture::at(path.clone(), 83850061, true);
    supply_rows(&f, false, true);
    let shared = b2b_shared(None);
    let (key, actor) = b2b_active(&f, &shared).await;
    b2b_row(&f);
    supply_register(&f, &shared, key, Some(actor)).await;
    let capture = SupplyCapture::new(&f, &runtime.path().join("generation-store"), true);
    let port = port_for(&f, &shared, &capture);
    let work_stamp = || match port.inner.work_stamp() {
        std::task::Poll::Ready(Some(stamp)) => stamp,
        _ => panic!("a readable registry has a channel work stamp"),
    };
    let first = work_stamp();
    let s = f.ticket.source.as_ref().unwrap();
    let origin = NoticeOrigin {
        record: crate::services::tui_o::shadow::SourceRange {
            source: SourceId {
                session_id: s.session_id.clone(),
                path: s.transcript.clone(),
                dev: s.file[0],
                ino: s.file[1],
            },
            start: 0,
            end: 0,
        },
        logical_session: "fixture-pane".into(),
        binding_seq: 1,
        execution_nonce: "incarnation-1".into(),
    };
    let idle = port.inner.snapshot(origin.clone()).await.unwrap();
    assert!(!idle.registry_revisions.is_empty() && !idle.registrations.is_empty());
    for _ in 0..3 {
        let again = port.inner.snapshot(origin.clone()).await.unwrap();
        assert_eq!(again.registry_revisions, idle.registry_revisions);
    }
    let known = Some(idle.registry_revisions.as_slice());
    let unchanged = port.inner.snapshot_since(origin.clone(), known).await;
    assert!(unchanged.unwrap().is_none());

    Fixture::at(path.clone(), 83850062, true);
    assert!(
        work_stamp() == first,
        "other-channel history does not dirty the writer"
    );
    let foreign = port.inner.snapshot_since(origin.clone(), known).await;
    assert!(
        foreign.unwrap().is_none(),
        "another channel keeps this generation"
    );

    Fixture::at_message(
        path.clone(),
        f.ticket.channel_id,
        83850064,
        true,
        s.target.clone(),
    );
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let probe = port.inner.clone();
    let deferred = await_within(
        tokio::task::spawn_blocking(move || probe.work_stamp()),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert!(matches!(deferred, std::task::Poll::Pending));
    drop(lock);
    assert!(
        work_stamp() != first,
        "the same-channel write remains pending after a busy lock"
    );
    let moved = port.inner.snapshot_since(origin.clone(), known).await;
    let moved = moved
        .unwrap()
        .expect("a same-channel write is a new generation");
    assert_ne!(moved.registry_revisions, idle.registry_revisions);
}
