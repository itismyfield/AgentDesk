//! Neither catch-up phase replays a message an injection already put into a pane, from the
//! process table or the provider file; a channel that never injected scans as before.

use super::super::{RestartWork, tenure_gate};
use super::*;
use crate::services::discord;
use crate::services::discord::inject_disposition::{self, InjectionOutcome};
use std::sync::atomic::{AtomicUsize, Ordering};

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

#[cfg(unix)]
pub(in crate::services::discord) async fn assert_steer_not_recovered(message: &serenity::Message) {
    use inject_disposition::test_support::age;
    let (channel, id) = (message.channel_id, message.id);
    let provider = ProviderKind::Antigravity;
    let root = crate::config::runtime_root().unwrap();
    let clock = SweepAt {
        wall: *id.created_at() + chrono::Duration::seconds(30),
        instant: Instant::now(),
        samples: AtomicUsize::new(0),
    };
    for restarted in [false, true] {
        if restarted {
            age(&provider, id.get(), inject_disposition::MEMORY_TTL);
        }
        let mut shared = discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        authorize(&shared).await;
        shared
            .settings
            .write()
            .await
            .allowed_bot_ids
            .push(message.author.id.get());
        write_checkpoint(&root, &provider, channel, id.get() - 1);
        let mut history = vec![message.clone()];
        let mut expected = Vec::new();
        if restarted {
            let mut fresh = message.clone();
            fresh.id = MessageId::new(id.get() + 1);
            fresh.content = "next bot update".into();
            expected.push(fresh.id);
            history.insert(0, fresh);
        }
        let api = TestCatchUpApi::new(history);
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider).with_clock(&clock)).await;
        assert_eq!(
            queued_sources(&shared, channel).await,
            expected,
            "restarted={restarted}"
        );
        assert_eq!(
            checkpoint(&shared, channel),
            Some(expected.first().copied().unwrap_or(id).get()),
            "restarted={restarted}"
        );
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

async fn preferred_node_pg() -> (crate::db::test_postgres_db::TestPostgresDb, sqlx::PgPool) {
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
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

#[tokio::test(flavor = "current_thread")]
async fn provisional_boot_catch_up_does_not_hold_checkpoint_only_channels_pg() {
    use crate::services::turn_orchestrator::save_channel_queue;
    use discord::runtime_bootstrap::{complete_active_reconcile, register_candidates};

    let root = scoped_runtime_root();
    let (fixture, pool) = preferred_node_pg().await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let (checkpoint_only, queued) = (ChannelId::new(8_518_002), ChannelId::new(8_518_003));
    let checkpoint = message_id_with_age(1, Duration::from_secs(60));
    for channel in [checkpoint_only, queued] {
        write_checkpoint(root.path(), &provider, channel, checkpoint.get());
    }
    let saved = queued_intervention(message_id_with_age(2, Duration::from_secs(30)), 0);
    save_channel_queue(&provider, &shared.token_hash, queued, &[saved], None).unwrap();
    shared
        .restart
        .reconcile_done
        .store(false, Ordering::Release);
    tenure_gate::begin(&shared, Some("tenure-preferred"));
    let history_allowed =
        || tenure_gate::history_allowed(&shared, &provider, tenure_gate::system_sample());
    assert!(matches!(history_allowed().await, Err(Some(_))));
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy("http://127.0.0.1:1")
            .ratelimiter_disabled(true)
            .build(),
    );

    tenure_gate::boot_catch_up(
        &http,
        &shared,
        &provider,
        register_candidates,
        std::future::ready(()),
    )
    .await;
    complete_active_reconcile(&shared).await;
    let reconciled = shared.restart.reconcile_done.load(Ordering::Acquire);
    let history_still_deferred = matches!(history_allowed().await, Err(Some(_)));
    let checkpoint_pending = shared.channel_restart_recovery_pending(checkpoint_only);
    let queued_pending = shared.channel_restart_recovery_pending(queued);
    let history_work = shared.remaining_restart_work(RestartWork::History);
    let queue_work = shared.remaining_restart_work(RestartWork::Queue);
    shared.restart.shutting_down.store(true, Ordering::Release);
    pool.close().await;
    fixture.drop().await;

    assert!(reconciled);
    assert!(history_still_deferred);
    assert!(
        !checkpoint_pending,
        "deferred history must not gate live intake"
    );
    assert!(queued_pending);
    assert!(history_work.is_empty());
    assert_eq!(queue_work, vec![queued]);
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

/// One message, swept when the tenure first refuses and again 150 s later when it settles: 240 s
/// old at the refusal it is recovered, 310 s old it still ages out.
#[tokio::test(flavor = "current_thread")]
async fn tenure_wait_does_not_age_out_a_message_recoverable_when_it_began_pg() {
    let root = scoped_runtime_root();
    let (fixture, pool) = preferred_node_pg().await;
    let provider = ProviderKind::Claude;
    let mut observed = Vec::new();
    for (n, age) in [86_340, 86_410].into_iter().enumerate() {
        let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        authorize(&shared).await;
        super::super::tenure_gate::begin(&shared, Some("tenure-preferred"));
        let channel_id = ChannelId::new(8_518_031 + n as u64);
        let message = message_id_with_age(1, Duration::from_secs(age));
        write_checkpoint(root.path(), &provider, channel_id, message.get() - 1);
        let text = "sent while the preferred node was down";
        let api = TestCatchUpApi::new(vec![discord_message(
            channel_id, message, HUMAN_ID, false, text,
        )]);
        let (wall, instant) = (chrono::Utc::now(), std::time::Instant::now());
        let mut sweeps = Vec::new();
        for later in [0, 150] {
            let at = SweepAt {
                wall: wall + chrono::Duration::seconds(later),
                instant: instant + Duration::from_secs(later as u64),
                samples: AtomicUsize::new(0),
            };
            run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider).with_clock(&at)).await;
            sweeps.push((
                at.samples.load(Ordering::Relaxed),
                queued_sources(&shared, channel_id).await == vec![message],
            ));
        }
        observed.push(sweeps);
    }
    pool.close().await;
    fixture.drop().await;
    assert_eq!(
        observed,
        [[(1, false), (1, true)], [(1, false), (1, false)]]
    );
}
