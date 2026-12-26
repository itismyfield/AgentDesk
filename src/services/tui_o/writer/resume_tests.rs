//! A writer halted by a store write, driven through the real host: it waits, recovers its store as
//! a restart would and starts again in process, unless the stop was permanent.

use std::io::ErrorKind::StorageFull;
use std::time::Duration;

use tokio::time::Instant;

use super::*;
use crate::services::tui_o::cutover::test_override::ChannelsGuard;
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::writer::host::start_managed;

const SECOND: Duration = Duration::from_secs(1);

/// One selected, switched-over channel hosted with its gate owned; the host's store recoveries are
/// recorded from the start.
struct Scene {
    harness: Harness,
    path: PathBuf,
    io: Arc<TestIo>,
    ready: Arc<Readiness>,
    hosts: Vec<tokio::task::JoinHandle<()>>,
    store: fault::Watch,
    _selected: ChannelsGuard,
}

impl Drop for Scene {
    fn drop(&mut self) {
        abort(std::mem::take(&mut self.hosts));
    }
}

impl Scene {
    async fn hosted() -> Self {
        Self::hosted_on(Arc::default()).await
    }

    async fn hosted_on(ready: Arc<Readiness>) -> Self {
        let (harness, path, source) = switched_over(&row("m0", "before the switch"));
        p5_log(harness._runtime.path(), CHANNEL, &startup(source));
        let selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        let io = TestIo::over(&harness);
        let store = fault::watch(&Self::dir_of(&harness));
        harness.gate.acquired();
        let hosts = hosted(&harness, &io, true, &ready);
        polls(3).await;
        assert!(ready.accepts(CHANNEL), "the boot actor is up");
        assert_eq!(
            std::mem::take(&mut *io.alarms.1.lock().unwrap()),
            [(CHANNEL, "cleared")],
            "boot clears stale halt once before this recovery scenario begins"
        );
        Self {
            harness,
            path,
            io,
            ready,
            hosts,
            store,
            _selected: selected,
        }
    }

    fn dir_of(harness: &Harness) -> PathBuf {
        let store = harness._runtime.path().join("o_store");
        store.join(CHANNEL.to_string())
    }

    fn spool(&self) -> PathBuf {
        Self::dir_of(&self.harness).join("spool")
    }

    fn say(&self, id: &str, text: &str) {
        append(&self.path, &row(id, text));
    }

    fn posts(&self) -> Vec<String> {
        self.harness.port.posts()
    }

    fn halts(&self) -> usize {
        self.io.alarms.halted().len()
    }

    /// Alarms that stop a writer: a halt, a refused POST or a ledger violation.
    fn stops(&self) -> usize {
        let raised = self.io.alarms.0.lock().unwrap();
        let stops = raised.iter().filter(|(_, alarm)| {
            let stop = matches!(alarm, WriterAlarm::Blocked { .. });
            stop || matches!(
                alarm,
                WriterAlarm::Halted { .. } | WriterAlarm::LedgerViolation { .. }
            )
        });
        stops.count()
    }

    fn resumes(&self) -> Vec<&'static str> {
        let reports = self.io.alarms.1.lock().unwrap();
        reports.iter().map(|(_, report)| *report).collect()
    }

    /// Seconds after `since` at which the host recovered the store.
    fn opens_after(&self, since: Instant) -> Vec<u64> {
        after(since, self.store.opens())
    }

    /// Seconds after `since` at which a writer was built, each with no other writer alive.
    fn writers_after(&self, since: Instant) -> Vec<u64> {
        let leases = self.io.leases.lock().unwrap().clone();
        let alive: Vec<_> = leases.iter().map(|(_, writers, _)| *writers).collect();
        assert!(alive.iter().all(|writers| *writers == 0), "{alive:?}");
        after(since, leases.iter().map(|(at, ..)| *at).collect())
    }

    /// Waits for the next stop and returns when it was seen.
    async fn halt(&self) -> Instant {
        let before = self.stops();
        for _ in 0..20_000 {
            if self.stops() > before {
                return Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no halt after {before}: {:?}", self.posts());
    }

    /// Ends the host, waits until its last writer is gone, then checks a restart recovers the
    /// store undamaged and posts nothing more.
    async fn restart_posts_nothing(mut self) {
        abort(std::mem::take(&mut self.hosts));
        for _ in 0..1000 {
            if Arc::strong_count(&self.harness.lease) == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            Arc::strong_count(&self.harness.lease),
            2,
            "the last writer is gone"
        );
        let posted = self.posts();
        let reopened = self.harness.channel();
        assert_eq!(reopened.ledger().violation(), None);
        drop(reopened);
        let (io, ready) = (TestIo::over(&self.harness), Arc::new(Readiness::default()));
        let hosts = hosted(&self.harness, &io, true, &ready);
        polls(3).await;
        assert!(ready.accepts(CHANNEL), "a restart takes the channel over");
        assert_eq!(self.posts(), posted, "a restart reposts nothing");
        abort(hosts);
    }
}

fn after(since: Instant, times: Vec<Instant>) -> Vec<u64> {
    let later = times.into_iter().filter(|at| *at > since);
    later
        .map(|at| (at - since).as_secs_f64().round() as u64)
        .collect()
}

/// Each time is within two seconds of the one expected.
fn near(actual: &[u64], expected: &[u64]) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(*e) <= 2)
}

async fn sleep_until(at: Instant) {
    tokio::time::sleep_until(at).await;
}

/// The spool cannot take `three`: the writer halts, waits, and once space is back posts what was
/// owed, what it failed on and what arrived while it was stopped, each once.
async fn out_of_space(keep: Keep) {
    let scene = Scene::hosted().await;
    let booted = Instant::now();
    scene.say("m1", "one");
    polls(3).await;
    scene.harness.gate.lost();
    scene.say("m2", "two");
    polls(3).await;
    assert_eq!(scene.posts(), ["one"], "{keep:?}");
    let full = fault::plant(&scene.spool(), At::Append(keep), StorageFull, None);
    scene.say("m3", "three");
    let halted = scene.halt().await;
    scene.say("m4", "four");
    sleep_until(halted + 25 * SECOND).await;
    assert!(
        scene.opens_after(booted).is_empty(),
        "{keep:?}: no recovery before the first wait"
    );
    assert!(scene.writers_after(booted).is_empty());
    assert_eq!(scene.posts(), ["one"]);
    assert!(!scene.ready.is_ready(CHANNEL));
    assert_eq!(scene.resumes(), ["pending"]);
    drop(full);
    scene.harness.gate.acquired();
    sleep_until(halted + 35 * SECOND).await;
    polls(3).await;
    assert_eq!(scene.posts(), ["one", "two", "three", "four"], "{keep:?}");
    assert!(
        near(&scene.opens_after(halted), &[30]),
        "{:?}",
        scene.opens_after(halted)
    );
    assert!(near(&scene.writers_after(halted), &[30]));
    assert_eq!(scene.resumes(), ["pending", "cleared", "settled"]);
    assert_eq!(scene.halts(), 1);
    assert!(scene.ready.accepts(CHANNEL));
    let unavailable = scene.harness.lease.unavailable.lock().unwrap().clone();
    assert!(
        unavailable.is_empty(),
        "a transient halt is not terminal: {keep:?}"
    );
    scene.restart_posts_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn an_out_of_space_spool_append_halts_then_resumes_in_process_and_posts_each_unit_once() {
    for keep in [Keep::Nothing, Keep::Half, Keep::All] {
        out_of_space(keep).await;
    }
}

#[tokio::test(start_paused = true)]
async fn persistent_recovery_io_exhausts_five_safe_retries_and_alarms() {
    use crate::services::tui_o::{cutover::intake_route, ownership, writer::host};
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::persistent_recovery_io_exhausts_five_safe_retries_and_alarms"
    )) {
        return;
    }
    ownership::gate("claude").acquired();
    let intake = async || {
        let route = intake_route::observe_input_placement("claude", CHANNEL).await;
        let Ok(intake_route::IntakeRoute::Hold(detail)) = route else {
            panic!("a halted writer must hold its input");
        };
        let wait = intake_route::classify_input_placement("claude", CHANNEL).await;
        let custody = intake_route::check_hold("claude", CHANNEL, &detail);
        (wait.is_err(), custody)
    };
    let scene = Scene::hosted_on(host::process_readiness()).await;
    let full = fault::plant(&scene.spool(), At::Append(Keep::Nothing), StorageFull, None);
    let unreadable = fault::plant(
        &Scene::dir_of(&scene.harness),
        At::SpoolRecovery,
        StorageFull,
        None,
    );
    scene.say("m1", "unsettled output");
    let halted = scene.halt().await;
    sleep_until(halted + 25 * SECOND).await;
    assert_eq!(intake().await, (true, Ok(())), "recovery is pending");
    sleep_until(halted + 780 * SECOND).await;
    assert_eq!(intake().await, (false, Err("startup_failed")));
    assert!(
        intake_route::startup_failed("claude", CHANNEL),
        "exhausted recovery must settle previously accepted custody"
    );
    assert!(near(&scene.opens_after(halted), &[30, 90, 210, 450, 750]));
    assert!(scene.posts().is_empty());
    assert!(
        scene
            .io
            .alarms
            .halted()
            .iter()
            .any(|(channel, detail)| *channel == CHANNEL
                && detail.contains("store retry cap reached"))
    );
    assert_eq!(scene.resumes(), ["pending", "settled"]);
    assert!(!scene.ready.accepts(CHANNEL));
    assert_eq!(*scene.harness.lease.unavailable.lock().unwrap(), [CHANNEL]);
    drop((full, unreadable));
    sleep_until(halted + 1100 * SECOND).await;
    assert!(near(&scene.opens_after(halted), &[30, 90, 210, 450, 750]));
    assert!(scene.posts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_writer_stopped_while_recovery_waits_leaves_its_successor_taking_input() {
    use crate::services::tui_o::{cutover::intake_route, ownership, writer::host};
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::a_writer_stopped_while_recovery_waits_leaves_its_successor_taking_input"
    )) {
        return;
    }
    ownership::gate("claude").acquired();
    let intake = async || {
        let route = intake_route::observe_input_placement("claude", CHANNEL).await;
        let Ok(intake_route::IntakeRoute::Hold(detail)) = route else {
            panic!("a writer that is not ready must hold its input");
        };
        let wait = intake_route::classify_input_placement("claude", CHANNEL).await;
        (
            wait.is_err(),
            intake_route::check_hold("claude", CHANNEL, &detail),
        )
    };
    let (harness, path, source) = switched_over(&row("m0", "before the switch"));
    p5_log(harness._runtime.path(), CHANNEL, &startup(source));
    p5::set_test_root(Some(harness._runtime.path()));
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), host::process_readiness());
    harness.gate.acquired();
    let start = || {
        start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || HostParts {
                io: io.clone(),
                runtime_root: Some(root(&harness)),
                gate: harness.gate.clone(),
                readiness: ready.clone(),
            },
        )
    };
    let handle = start().pop().expect("a hosted channel");
    polls(3).await;
    assert!(ready.accepts(CHANNEL), "the boot actor is up");
    let dir = Scene::dir_of(&harness);
    let _full = fault::plant(
        &dir.join("spool"),
        At::Append(Keep::Nothing),
        StorageFull,
        None,
    );
    let _unreadable = fault::plant(&dir, At::SpoolRecovery, StorageFull, None);
    append(&path, &row("m1", "unsettled output"));
    let halted = Instant::now();
    sleep_until(halted + 25 * SECOND).await;
    assert_eq!(intake().await, (true, Ok(())), "recovery is pending");
    handle.stop_and_join().await.unwrap();
    let successor = start().pop().expect("a successor writer");
    polls(3).await;
    assert_eq!(intake().await, (true, Ok(())), "the successor takes input");
    assert!(!intake_route::startup_failed("claude", CHANNEL));
    successor.stop_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn startup_store_recovery_exhausts_five_retries_without_opening_the_writer() {
    let (harness, _, _) = switched_over(&row("m0", "before the switch"));
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let path = Scene::dir_of(&harness);
    let store = fault::watch(&path);
    let unreadable = fault::plant(&path, At::SpoolRecovery, StorageFull, None);
    harness.gate.acquired();
    let start = || {
        start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || HostParts {
                io: io.clone(),
                runtime_root: Some(root(&harness)),
                gate: harness.gate.clone(),
                readiness: ready.clone(),
            },
        )
    };
    let started = Instant::now();
    let host = start().pop().expect("a hosted channel");
    sleep_until(started + 780 * SECOND).await;
    assert_eq!(store.opens().len(), 6);
    assert!(near(
        &after(started, store.opens()),
        &[30, 90, 210, 450, 750]
    ));
    assert!(!ready.accepts(CHANNEL));
    assert!(harness.port.posts().is_empty());
    assert_eq!(
        io.alarms.halted(),
        [(
            CHANNEL,
            String::from("writer host: boot store retry cap reached")
        )]
    );
    assert_eq!(*harness.lease.unavailable.lock().unwrap(), [CHANNEL]);
    assert_eq!(ready.hosted_by(CHANNEL), Some(host.generation()));
    assert!(start().is_empty());
    drop(unreadable);
    sleep_until(started + 1100 * SECOND).await;
    assert!(
        start().is_empty(),
        "new evidence must not restart a quarantined writer"
    );
    assert_eq!(store.opens().len(), 6);
    host.stop_and_join().await.unwrap();
    assert_eq!(ready.hosted_by(CHANNEL), None);
}

#[tokio::test(start_paused = true)]
async fn source_proof_wait_exhausts_without_synthesizing_a_proof() {
    use adk_failure_policy::Alarm;
    let mut observed = Vec::new();
    let since = Instant::now();
    let result = crate::services::tui_o::writer::resume::with_proof_budget(
        std::future::pending::<()>(),
        |alarm| observed.push(alarm),
    )
    .await;
    assert_eq!(result, None);
    assert_eq!(observed, [Alarm::RetryCapReached]);
    assert_eq!(since.elapsed(), Duration::from_secs(900));
}

#[tokio::test(start_paused = true)]
async fn i9935_failed_clear_append_keeps_the_writer_blocked_until_clear_succeeds() {
    let scene = Scene::hosted().await;
    scene
        .harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Refused(400));
    scene.say("m1", "refused");
    scene.halt().await;
    polls(3).await;
    let ledger = Scene::dir_of(&scene.harness).join("ledger.jsonl");
    let full = fault::plant(&ledger, At::Append(Keep::Nothing), StorageFull, None);
    assert!(scene.ready.clear_blocked(CHANNEL).await.is_err());
    assert!(!scene.ready.accepts(CHANNEL));
    drop(full);
    scene.ready.clear_blocked(CHANNEL).await.unwrap();
    assert!(scene.ready.accepts(CHANNEL));
    scene.say("m2", "fresh");
    polls(3).await;
    assert_eq!(scene.posts(), ["refused", "fresh"]);
    scene.restart_posts_nothing().await;
}

#[tokio::test(start_paused = true)]
async fn one_channels_spent_store_retry_leaves_another_channel_its_own() {
    let harness = Harness::before_adoption(CHANNEL);
    let runtime = root(&harness);
    let transcript = |channel: u64| runtime.join(format!("{channel}.jsonl"));
    let old = row("m0", "before the switch");
    let init = |channel| {
        std::fs::write(transcript(channel), &old).unwrap();
        let source = source_id_for(&format!("s{channel}"), &transcript(channel)).unwrap();
        let bound = p5::BindingTarget::Source(source.clone());
        p5_log(&runtime, channel, &p5_event(channel, "claude", bound));
        Ok(crate::services::tui_o::store::Initialized {
            initial_binding_seq: None,
            policy_parent: None,
            channel,
            sources: vec![InitSource {
                source_id: source,
                delivery_start: old.len() as u64,
                prefix_hash: hex::encode(Sha256::digest(&old)),
            }],
            initial_anchor: 100,
            build_digest: "b".into(),
            at: Utc::now(),
        })
    };
    harness
        .store
        .begin_fixture_era(&[CHANNEL, OTHER], Utc::now(), init)
        .unwrap();
    let _selected = test_override::force_channels(&[(CHANNEL, ClaudeTui), (OTHER, ClaudeTui)]);
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    harness.gate.acquired();
    let hosts = hosted(&harness, &io, true, &ready);
    assert_eq!(hosts.len(), 2);
    polls(3).await;
    for (channel, text, kept) in [
        (CHANNEL, "first", true),
        (OTHER, "second", true),
        (CHANNEL, "third", false),
    ] {
        assert!(ready.accepts(channel), "{text}");
        let spool = runtime.join(format!("o_store/{channel}/spool"));
        let full = fault::plant(&spool, At::Append(Keep::Nothing), StorageFull, None);
        append(&transcript(channel), &row(text, text));
        polls(3).await;
        assert!(!ready.accepts(channel), "{text}: the full spool halts it");
        drop(full);
        tokio::time::sleep(35 * SECOND).await;
        polls(3).await;
        assert_eq!(ready.accepts(channel), kept, "{text}");
        assert_eq!(
            harness.port.posts().contains(&text.to_owned()),
            kept,
            "{text}"
        );
    }
    append(&transcript(OTHER), &row("fourth", "fourth"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first", "second", "fourth"]);
    assert!(ready.accepts(OTHER));
    assert_eq!(*harness.lease.unavailable.lock().unwrap(), [CHANNEL]);
    abort(hosts);
}
