//! Neither catch-up phase replays a message an injection already put into a pane, from the
//! process table or the provider file; a channel that never injected scans as before.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::services::discord;
use crate::services::discord::inject_disposition::{self, InjectionOutcome, test_support};
use crate::services::turn_orchestrator::{InjectionSettlement, ReserveOutcome};

async fn authorize(shared: &discord::SharedData) {
    let mut settings = shared.settings.write().await;
    settings.owner_user_id = Some(OWNER_ID);
    settings.allow_all_users = true;
}

fn on_disk(
    provider: &ProviderKind,
    channel_id: ChannelId,
    message: MessageId,
    outcome: InjectionOutcome,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    inject_disposition::record_terminal(provider, channel_id, message, outcome, now_ms)
        .expect("ring write");
}

fn checkpoint(shared: &discord::SharedData, channel_id: ChannelId) -> Option<u64> {
    shared.last_message_ids.get(&channel_id).map(|id| *id)
}

/// Phase 2's capacity defer after `injected`: fills the queue, so the fresh message defers and
/// publishes where the frontier stopped. `also_queued` puts `injected` itself among the entries.
async fn phase2_after(
    shared: &Arc<discord::SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    injected: MessageId,
    also_queued: bool,
) -> (u64, u64) {
    let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
    let bot_id = message_id_with_age(1, Duration::from_secs(300));
    let fresh_id = message_id_with_age(3, Duration::from_secs(30));
    write_checkpoint(&root, provider, channel_id, bot_id.get());
    for index in 0..MAX_INTERVENTIONS_PER_CHANNEL {
        let id = if also_queued && index == 0 {
            injected
        } else {
            MessageId::new(8_300_000_000_000_000_000 + channel_id.get() % 1000 * 100 + index as u64)
        };
        let intervention = queued_intervention(id, index);
        let outcome =
            discord::mailbox_enqueue_intervention(shared, provider, channel_id, intervention);
        assert!(discord::catch_up::catch_up_enqueue_accepted(&outcome.await));
    }
    let api = TestCatchUpApi::new(Vec::new()).with_phase2_messages(vec![
        discord_message(
            channel_id,
            fresh_id,
            HUMAN_ID,
            false,
            "newer unanswered request",
        ),
        discord_message(
            channel_id,
            injected,
            HUMAN_ID,
            false,
            "typed into the busy turn",
        ),
        discord_message(
            channel_id,
            bot_id,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        ),
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&api, shared, provider)).await;
    let retry = shared.catch_up_retry_pending.get(&channel_id);
    let retry = retry.expect("the capacity-blocked fresh message stays recoverable");
    (retry.checkpoint, bot_id.get())
}

/// Phase 1 skips a message the provider file records as injected, observed or unconfirmed,
/// with nothing in memory (a restart), and the checkpoint passes it.
#[tokio::test(flavor = "current_thread")]
async fn phase1_skips_a_message_the_ring_records_and_passes_it() {
    let root = scoped_runtime_root();
    let shared = discord::make_shared_data_for_tests();
    authorize(&shared).await;
    let provider = ProviderKind::Claude;
    let mut observed = Vec::new();
    for (n, outcome) in [InjectionOutcome::Observed, InjectionOutcome::Unconfirmed]
        .into_iter()
        .enumerate()
    {
        let channel_id = ChannelId::new(5_845_301 + n as u64);
        let message = message_id_with_age(11 + n as u64, Duration::from_secs(60));
        write_checkpoint(root.path(), &provider, channel_id, message.get() - 1);
        on_disk(&provider, channel_id, message, outcome);
        let api = TestCatchUpApi::new(vec![discord_message(
            channel_id,
            message,
            HUMAN_ID,
            false,
            "typed into the busy turn",
        )]);
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
        let queued = queued_sources(&shared, channel_id).await;
        let passed = checkpoint(&shared, channel_id) == Some(message.get());
        observed.push(format!(
            "{outcome:?}: queued={} passed={passed}",
            queued.len()
        ));
    }
    assert_eq!(
        observed,
        [
            "Observed: queued=0 passed=true",
            "Unconfirmed: queued=0 passed=true"
        ]
    );
}

/// Phase 2 counts an injected message as passed, unconfirmed included, so its frontier moves
/// past it; a message the queue also holds keeps the queue's open arm and stops the frontier.
#[tokio::test(flavor = "current_thread")]
async fn phase2_passes_an_injected_message_unless_the_queue_also_holds_it() {
    let _root = scoped_runtime_root();
    let shared = discord::make_shared_data_for_tests();
    authorize(&shared).await;
    let provider = ProviderKind::Claude;
    let mut observed = Vec::new();
    for (n, (outcome, also_queued)) in [
        (InjectionOutcome::Unconfirmed, false),
        (InjectionOutcome::Observed, true),
    ]
    .into_iter()
    .enumerate()
    {
        let channel_id = ChannelId::new(5_845_321 + n as u64);
        let injected = message_id_with_age(21 + n as u64, Duration::from_secs(120));
        on_disk(&provider, channel_id, injected, outcome);
        let (retry, bot) =
            phase2_after(&shared, &provider, channel_id, injected, also_queued).await;
        let stop = if retry == injected.get() {
            "past_injected"
        } else if retry == bot {
            "at_bot"
        } else {
            "other"
        };
        observed.push(format!("{outcome:?} queued={also_queued}: {stop}"));
    }
    assert_eq!(
        observed,
        [
            "Unconfirmed queued=false: past_injected",
            "Observed queued=true: at_bot"
        ]
    );
}

const VIRGIN_CHILD: &str = "ADK_INJECTED_VIRGIN_SCAN_CHILD";

struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One unanswered human message after the checkpoint, swept through the tenure gate.
pub(in crate::services::discord) async fn history_sweep_for_tests(
    root: &std::path::Path,
    shared: &Arc<discord::SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> (MessageId, Vec<MessageId>) {
    authorize(shared).await;
    let message = message_id_with_age(1, Duration::from_secs(60));
    write_checkpoint(root, provider, channel_id, message.get() - 1);
    let text = "missed while the preferred node restarted";
    let api = TestCatchUpApi::new(vec![discord_message(
        channel_id, message, HUMAN_ID, false, text,
    )]);
    crate::services::discord::catch_up::catch_up_missed_messages_with_api(&api, shared, provider)
        .await;
    (message, queued_sources(shared, channel_id).await)
}

pub(in crate::services::discord) fn live_intervention_for_tests(id: MessageId) -> Intervention {
    queued_intervention(id, 0)
}

async fn preferred_node_pg() -> (
    crate::db::auto_queue::test_support::TestPostgresDb,
    sqlx::PgPool,
) {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities) VALUES ('tenure-preferred','online',NOW()-INTERVAL '10 seconds','{}')")
        .execute(&pool).await.unwrap();
    (fixture, pool)
}

/// A provisional tenure (P online, not waiting, under T) sweeps nothing; once P's last heartbeat
/// is older than T the same tenure settles and recovers the missed message.
#[tokio::test(flavor = "current_thread")]
async fn provisional_tenure_defers_catch_up_until_the_preferred_node_is_offline_pg() {
    let root = scoped_runtime_root();
    let (fixture, pool) = preferred_node_pg().await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, channel_id) = (ProviderKind::Claude, ChannelId::new(8_518_001));
    super::super::tenure_gate::begin(&shared, Some("tenure-preferred"));
    let (_, held) = history_sweep_for_tests(root.path(), &shared, &provider, channel_id).await;
    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at = NOW() - INTERVAL '200 seconds'")
        .execute(&pool)
        .await
        .unwrap();
    let (message, after) =
        history_sweep_for_tests(root.path(), &shared, &provider, channel_id).await;
    pool.close().await;
    fixture.drop().await;
    assert_eq!((held, after), (Vec::new(), vec![message]));
}

async fn drain_retry(
    shared: &Arc<discord::SharedData>,
    provider: &ProviderKind,
) -> (bool, bool, bool) {
    let channel_id = ChannelId::new(8_518_021);
    let (_log, _rest) = discord::shared_state::test_rest::recording_mock(1, channel_id.get()).await;
    let retry = crate::services::discord::catch_up::CatchUpRetryState::new_at(
        message_id_with_age(1, Duration::from_secs(60)).get(),
        std::time::Instant::now(),
    );
    shared.catch_up_retry_pending.insert(channel_id, retry);
    let took =
        discord::maybe_schedule_catch_up_retry_after_queue_drain(shared, provider, channel_id, 0);
    (
        took,
        shared.catch_up_retry_pending.contains_key(&channel_id),
        shared.catch_up_scan_in_progress.contains_key(&channel_id),
    )
}

struct SweepAt {
    wall: chrono::DateTime<chrono::Utc>,
    instant: std::time::Instant,
    samples: AtomicUsize,
}

impl crate::services::discord::catch_up::clock::CatchUpClock for SweepAt {
    fn sample(&self) -> (chrono::DateTime<chrono::Utc>, std::time::Instant) {
        self.samples.fetch_add(1, Ordering::Relaxed);
        (self.wall, self.instant)
    }
}
