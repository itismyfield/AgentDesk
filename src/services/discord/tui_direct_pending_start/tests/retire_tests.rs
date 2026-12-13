//! A pending-start record whose turn already finished must never construct a
//! new episode: neither its waiting worker nor a restart restore may claim it.
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::sync::{Barrier, Notify};

const CHANNEL: u64 = 1_900_000_000_000_847_682;
const TMUX: &str = "AgentDesk-claude-adk-cc";

struct Rig {
    _worker: std::sync::MutexGuard<'static, ()>,
    _env_lock: std::sync::MutexGuard<'static, ()>,
    _env: EnvReset,
    _temp: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let worker = worker_test_lock();
        let env_lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let env = EnvReset(std::env::var_os("AGENTDESK_ROOT_DIR"));
        let temp = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
        reset_present_for_tests();
        POST_ABORT_PROMOTE_CALLS.store(0, Ordering::SeqCst);
        Self {
            _worker: worker,
            _env_lock: env_lock,
            _env: env,
            _temp: temp,
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        reset_present_for_tests();
        POST_ABORT_PROMOTE_CALLS.store(0, Ordering::SeqCst);
    }
}

fn shared_at_generation(generation: u64) -> Arc<SharedData> {
    let mut shared = super::super::super::make_shared_data_for_tests();
    Arc::get_mut(&mut shared)
        .expect("fresh shared state")
        .restart
        .current_generation = generation;
    shared
}

fn adk_record(anchor: u64, generation: u64) -> TuiDirectPendingStart {
    TuiDirectPendingStart {
        tmux_session_name: TMUX.to_string(),
        generation,
        attempt_count: PENDING_START_MAX_CLAIM_ATTEMPTS,
        ..record("claude", CHANNEL, anchor)
    }
}

#[test]
fn post_abort_promote_arguments() {
    let _rig = Rig::new();
    let shared = shared_at_generation(140);
    let mut pending = adk_record(1_553_362_498_563_084_318, 140);
    let mut calls = 0;
    promote_queued_follow_up_after_abort_with(
        &shared,
        &pending,
        |got, provider, channel, reason| {
            calls += 1;
            assert!(Arc::ptr_eq(&shared, &got));
            assert_eq!(provider, ProviderKind::Claude);
            assert_eq!(channel.get(), CHANNEL);
            assert_eq!(
                reason,
                "tui_direct_pending_start backstop abort follow-up promote (#3540)"
            );
        },
    );
    assert_eq!(calls, 1);

    pending.provider = "unknown-provider".to_owned();
    calls = 0;
    promote_queued_follow_up_after_abort_with(&shared, &pending, |_, _, _, _| calls += 1);
    assert_eq!(calls, 0);
}

fn recording_claim(claimed: bool) -> (ClaimFn, Arc<Mutex<Vec<u64>>>) {
    let claims = Arc::new(Mutex::new(Vec::new()));
    let claims_for_fn = claims.clone();
    let claim: ClaimFn = Box::new(move |_shared, record| {
        let claims = claims_for_fn.clone();
        let anchor = record.anchor_message_id;
        Box::pin(async move {
            claims.lock().unwrap().push(anchor);
            claimed
        })
    });
    (claim, claims)
}

pub(in super::super) async fn run_worker(
    shared: Arc<SharedData>,
    record: TuiDirectPendingStart,
    view_fn: ViewFn,
    claim_fn: ClaimFn,
    abort_cleanup_fn: AbortCleanupFn,
    reclaim_orphan_fn: ReclaimOrphanFn,
) {
    run_worker_with_idle_probe(
        shared,
        record,
        view_fn,
        claim_fn,
        abort_cleanup_fn,
        reclaim_orphan_fn,
        Arc::new(restore_gate::idle_unconfirmed),
    )
    .await;
}

async fn run_worker_with_idle_probe(
    shared: Arc<SharedData>,
    record: TuiDirectPendingStart,
    view_fn: ViewFn,
    claim_fn: ClaimFn,
    abort_cleanup_fn: AbortCleanupFn,
    reclaim_orphan_fn: ReclaimOrphanFn,
    provider_idle: ProviderIdleProbe,
) {
    let _active_guard = ActiveWorkerGuard::new(&record.provider, record.channel_id);
    run_worker_inner(
        shared,
        record,
        view_fn,
        claim_fn,
        abort_cleanup_fn,
        reclaim_orphan_fn,
        provider_idle,
    )
    .await;
}

fn recording_idle_probe(idle: bool) -> (ProviderIdleProbe, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let probe: ProviderIdleProbe = Arc::new(move |session| {
        observed.lock().unwrap().push(session.to_owned());
        idle
    });
    (probe, calls)
}

fn finalized_after_barrier(barrier: Arc<Barrier>, entered: Option<Arc<Notify>>) -> ViewFn {
    Box::new(move |_, _| {
        let barrier = barrier.clone();
        let entered = entered.clone();
        Box::pin(async move {
            if let Some(entered) = entered {
                entered.notify_one();
            }
            barrier.wait().await;
            Some(obs(base_view()))
        })
    })
}

fn finalized_view() -> ViewFn {
    Box::new(|_shared, _record| Box::pin(async move { Some(obs(base_view())) }))
}

/// Mailbox held by another turn with no inflight row: the live 20:53 shape.
fn mailbox_blocked_view() -> ViewFn {
    Box::new(|_shared, _record| {
        Box::pin(async move {
            Some(obs(PriorTurnView {
                mailbox_blocking_turn_present: true,
                ..base_view()
            }))
        })
    })
}

fn durable_anchors() -> Vec<u64> {
    records_for_channel("claude", CHANNEL)
        .into_iter()
        .map(|record| record.anchor_message_id)
        .collect()
}

/// Restart with the three finished 2026-09-26 records while the provider is
/// idle: no claim, no ABORT, and the next real turn is the only claimant.
#[tokio::test]
async fn restored_finished_records_retire_without_claim_or_abort() {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

    let _rig = Rig::new();
    let shared = shared_at_generation(140);
    let anchors = [
        1_553_362_498_563_084_318u64,
        1_553_366_388_964_466_719,
        1_553_373_830_309_744_762,
    ];
    for anchor in anchors {
        persist(&adk_record(anchor, 139)).unwrap();
    }
    assert_eq!(
        records_for_channel("claude", 1_900_000_000_000_847_682).len(),
        3,
        "all finished records are stored under the synthetic channel"
    );
    let (claim, claims) = recording_claim(true);
    let claim = Arc::new(claim);
    let (abort_cleanup, abort_calls, _) = recording_abort_cleanup();
    let abort_cleanup = Arc::new(abort_cleanup);
    let run = |record, view, probe| {
        let claim = claim.clone();
        let abort_cleanup = abort_cleanup.clone();
        run_worker_with_idle_probe(
            shared.clone(),
            record,
            view,
            Box::new(move |shared, record| claim(shared, record)),
            Box::new(move |shared, record, foreign| abort_cleanup(shared, record, foreign)),
            never_reclaim_orphan(),
            probe,
        )
    };
    let barrier = Arc::new(Barrier::new(2));
    let idle_at_view = Arc::new(Notify::new());
    let (idle_probe, idle_calls) = recording_idle_probe(true);
    let idle_worker = tokio::spawn(run(
        adk_record(anchors[0], 139),
        finalized_after_barrier(barrier.clone(), Some(idle_at_view.clone())),
        idle_probe,
    ));
    await_within(idle_at_view.notified(), WAIT_CAP).await;

    let busy = TuiDirectPendingStart {
        generation: 139,
        ..record("claude", CHANNEL + 1, anchors[0] + 1)
    };
    let busy_anchor = busy.anchor_message_id;
    let busy_session = busy.tmux_session_name.clone();
    persist(&busy).unwrap();
    let (busy_claim, busy_claims) = recording_claim(true);
    let (busy_abort, busy_aborts, _) = recording_abort_cleanup();
    let (busy_probe, busy_calls) = recording_idle_probe(false);
    let busy_worker = tokio::spawn(run_worker_with_idle_probe(
        shared.clone(),
        busy,
        finalized_after_barrier(barrier, None),
        busy_claim,
        busy_abort,
        never_reclaim_orphan(),
        busy_probe,
    ));
    await_within(idle_worker, WAIT_CAP).await.unwrap();
    await_within(busy_worker, WAIT_CAP).await.unwrap();

    assert_eq!(*idle_calls.lock().unwrap(), vec![TMUX.to_owned()]);
    assert_eq!(*busy_calls.lock().unwrap(), vec![busy_session]);
    assert!(claims.lock().unwrap().is_empty(), "the idle worker retired");
    assert_eq!(*busy_claims.lock().unwrap(), vec![busy_anchor]);
    assert_eq!(busy_aborts.load(Ordering::SeqCst), 0);
    assert!(records_for_channel("claude", CHANNEL + 1).is_empty());
    assert_eq!(durable_anchors().as_slice(), &anchors[1..]);

    for record in load_all() {
        let (probe, calls) = recording_idle_probe(true);
        run(record, finalized_view(), probe).await;
        assert_eq!(*calls.lock().unwrap(), vec![TMUX.to_owned()]);
    }

    assert!(
        claims.lock().unwrap().is_empty(),
        "a finished turn must not construct an episode"
    );
    assert_eq!(abort_calls.load(Ordering::SeqCst), 0, "no ABORT cascade");
    assert_eq!(POST_ABORT_PROMOTE_CALLS.load(Ordering::SeqCst), 0);
    assert!(
        durable_anchors().is_empty(),
        "retired through the runtime path"
    );
    assert!(!pending_synthetic_start_present("claude", CHANNEL));

    let next_turn = 1_553_380_238_036_312_147u64;
    let (excluded_probe, excluded_calls) = recording_idle_probe(true);
    let next = adk_record(next_turn, 140);
    persist(&next).unwrap();
    run(next, finalized_view(), excluded_probe.clone()).await;
    assert_eq!(
        *claims.lock().unwrap(),
        vec![next_turn],
        "the next turn is the only claimant"
    );

    for pending in [
        adk_record(next_turn + 1, 0),
        TuiDirectPendingStart {
            captured_source: Some(("transcript.jsonl".to_owned(), 42)),
            ..adk_record(next_turn + 2, 139)
        },
    ] {
        persist(&pending).unwrap();
        run(pending, finalized_view(), excluded_probe.clone()).await;
    }
    assert!(excluded_calls.lock().unwrap().is_empty());
    assert_eq!(
        *claims.lock().unwrap(),
        vec![next_turn, next_turn + 1, next_turn + 2]
    );
    assert_eq!(abort_calls.load(Ordering::SeqCst), 0);
    assert_eq!(POST_ABORT_PROMOTE_CALLS.load(Ordering::SeqCst), 0);
    assert!(durable_anchors().is_empty());
}

/// A retire that lands while the last backstop cycle awaits the orphan reclaim
/// must not leave an abort marker on the already completed anchor.
#[tokio::test(start_paused = true)]
async fn retire_during_final_orphan_reclaim_skips_the_abort() {
    let _rig = Rig::new();
    let shared = shared_at_generation(140);
    let finished = adk_record(1_553_373_830_309_744_762, 140);
    persist(&finished).unwrap();
    let view: ViewFn = Box::new(|_shared, _record| {
        Box::pin(async move {
            Some(PriorTurnObservation {
                view: PriorTurnView {
                    inflight_present: true,
                    mailbox_blocking_turn_present: true,
                    ..base_view()
                },
                foreign_inflight_identity: Some((1_552_939_872_535_318_579, "old".to_string())),
            })
        })
    });
    let reclaims = Arc::new(AtomicU32::new(0));
    let reclaim: ReclaimOrphanFn = {
        let reclaims = reclaims.clone();
        Box::new(move |_shared, record| {
            let call = reclaims.fetch_add(1, Ordering::SeqCst) + 1;
            if call == PENDING_START_MAX_BACKSTOP_CYCLES {
                assert!(retire_completed(record.key(), TMUX));
            }
            Box::pin(async move { ReclaimStaleForeignOutcome::None })
        })
    };
    let (claim, claims) = recording_claim(true);
    let (abort_cleanup, abort_calls, _) = recording_abort_cleanup();
    let worker = tokio::spawn(run_worker(
        shared,
        finished,
        view,
        claim,
        abort_cleanup,
        reclaim,
    ));
    for _ in 0..(PENDING_START_MAX_BACKSTOP_CYCLES + 1) {
        tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
        tokio::task::yield_now().await;
    }
    worker.await.unwrap();

    assert_eq!(
        reclaims.load(Ordering::SeqCst),
        PENDING_START_MAX_BACKSTOP_CYCLES
    );
    assert!(claims.lock().unwrap().is_empty());
    assert_eq!(
        abort_calls.load(Ordering::SeqCst),
        0,
        "no abort marker on a ✅ anchor"
    );
    assert_eq!(POST_ABORT_PROMOTE_CALLS.load(Ordering::SeqCst), 0);
    assert!(durable_anchors().is_empty());
}

/// The visible row-absent completion the watcher runs for an anchor retires
/// that anchor's record, and its live worker never claims afterwards.
#[tokio::test(start_paused = true)]
async fn visibly_completed_anchor_retires_record_and_stops_its_worker() {
    let _rig = Rig::new();
    let shared = shared_at_generation(140);
    let finished = adk_record(1_553_373_830_309_744_762, 140);
    let captured = TuiDirectPendingStart {
        captured_source: Some(("transcript.jsonl".to_string(), 42)),
        ..adk_record(1_553_381_551_168_036_906, 140)
    };
    persist(&finished).unwrap();
    persist(&captured).unwrap();
    let (claim, claims) = recording_claim(true);
    let (abort_cleanup, abort_calls, _) = recording_abort_cleanup();
    let worker = tokio::spawn(run_worker(
        shared,
        finished.clone(),
        mailbox_blocked_view(),
        claim,
        abort_cleanup,
        never_reclaim_orphan(),
    ));
    tokio::time::advance(PENDING_START_POLL * 3).await;
    tokio::task::yield_now().await;

    for anchor in [finished.anchor_message_id, captured.anchor_message_id] {
        super::super::super::tui_direct_abort_marker::resolve_own_claim_markers_for_visibly_completed_anchor(
            "claude", TMUX, CHANNEL, anchor,
        );
    }
    tokio::time::advance(PENDING_START_BACKSTOP + PENDING_START_POLL * 2).await;
    tokio::task::yield_now().await;
    worker.await.unwrap();

    assert!(claims.lock().unwrap().is_empty());
    assert_eq!(abort_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        durable_anchors(),
        vec![captured.anchor_message_id],
        "a captured-source restart obligation is not retired"
    );
}
