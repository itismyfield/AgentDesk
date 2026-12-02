//! A writer halted by a store write, driven through the real host: it waits, recovers its store as
//! a restart would and starts again in process, unless the stop was permanent.

use std::io::ErrorKind::{
    self, Interrupted, InvalidData, NotFound, Other, PermissionDenied, QuotaExceeded, StorageFull,
    WouldBlock,
};
use std::time::Duration;

use tokio::time::Instant;

use super::*;
use crate::services::tui_o::cutover::test_override::ChannelsGuard;
use crate::services::tui_o::store::fault::{self, Keep, Step as At};
use crate::services::tui_o::writer::deliver::StopCause;
use crate::services::tui_o::writer::resume;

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
        let (harness, path, source) = switched_over(&row("m0", "before the switch"));
        p5_log(harness._runtime.path(), CHANNEL, &startup(source));
        let selected = test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
        let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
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

    fn ledger(&self) -> PathBuf {
        Self::dir_of(&self.harness).join("ledger.jsonl")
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

    fn ledger_has(&self, entry: &str) -> bool {
        let text = std::fs::read_to_string(self.ledger()).unwrap();
        text.contains(&format!("\"type\":\"{entry}\""))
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

/// The piece's unposted entry is taken back, its next POST goes out, and then its `Posted` fails
/// to append with `keep`; the halt that follows names nothing.
async fn posted_then_unrecorded(keep: Keep) {
    let scene = Scene::hosted().await;
    // Keep the injected append failure on Prepared, after the turn's opening mark is durable.
    scene.say("primed", "");
    polls(3).await;
    assert_eq!(
        scene.harness.channel().ledger().summary_turn_marks().len(),
        1
    );
    let first = fault::plant(&scene.ledger(), At::Append(Keep::All), StorageFull, Some(1));
    let (ledger, armed) = (scene.ledger(), Arc::new(Mutex::new(None)));
    let arming = Arc::clone(&armed);
    *scene.harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        let planted = fault::plant(&ledger, At::Append(keep), StorageFull, Some(1));
        arming.lock().unwrap().get_or_insert(planted);
    }));
    scene.say("p1", "p1");
    let unsent = scene.halt().await;
    let unrecorded = scene.halt().await;
    assert!(near(&after(unsent, vec![unrecorded]), &[30]), "{keep:?}");
    assert_eq!(scene.posts(), ["p1"]);
    sleep_until(unrecorded + 70 * SECOND).await;
    polls(3).await;
    assert_eq!(
        scene.posts(),
        ["p1"],
        "{keep:?}: a POST that went out is settled from history"
    );
    assert_eq!(scene.store.withdrawals(), 1, "{keep:?}");
    assert!(scene.ledger_has("posted") && !scene.ledger_has("not_found"));
    drop((first, armed));
    scene.restart_posts_nothing().await;
}

/// The unposted entry's withdrawal or the spool recovery after it fails once at `at`.
async fn withdrawal_fails_once(at: At, under: fn(&Scene) -> PathBuf, withdrawn: usize) {
    let scene = Scene::hosted().await;
    // Keep the injected append failure on Prepared, after the turn's opening mark is durable.
    scene.say("primed", "");
    polls(3).await;
    assert_eq!(
        scene.harness.channel().ledger().summary_turn_marks().len(),
        1
    );
    let first = fault::plant(&scene.ledger(), At::Append(Keep::All), StorageFull, Some(1));
    let failing = fault::plant(&under(&scene), at, Interrupted, Some(1));
    scene.say("p1", "p1");
    let halted = scene.halt().await;
    sleep_until(halted + 40 * SECOND).await;
    assert!(near(&scene.opens_after(halted), &[30]), "{at:?}");
    assert!(
        scene.writers_after(halted).is_empty(),
        "{at:?}: no writer over a failed recovery"
    );
    assert_eq!(scene.resumes(), ["pending"]);
    sleep_until(halted + 100 * SECOND).await;
    polls(3).await;
    assert!(near(&scene.opens_after(halted), &[30, 90]), "{at:?}");
    assert!(near(&scene.writers_after(halted), &[90]), "{at:?}");
    assert_eq!(
        scene.posts(),
        ["p1"],
        "{at:?}: the evidence outlives the failed attempt"
    );
    assert_eq!(scene.store.withdrawals(), withdrawn, "{at:?}");
    drop((first, failing));
    scene.restart_posts_nothing().await;
}
