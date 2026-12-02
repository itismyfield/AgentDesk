use super::*;
use crate::services::tui_o::writer::actor::POLL_INTERVAL;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};

#[path = "restart_replay_host_tests.rs"]
mod restart_replay;

fn managed(
    harness: &Harness,
    io: &Arc<TestIo>,
    ready: &Arc<Readiness>,
) -> Vec<ManagedWriterHandle> {
    p5::set_test_root(Some(harness._runtime.path()));
    let parts = || HostParts {
        io: Arc::clone(io),
        runtime_root: Some(root(harness)),
        gate: Arc::clone(&harness.gate),
        readiness: Arc::clone(ready),
    };
    start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        parts,
    )
}

/// A hosted channel's writer, its first piece posted.
async fn hosting() -> (
    Harness,
    PathBuf,
    Arc<TestIo>,
    Arc<Readiness>,
    ManagedWriterHandle,
) {
    let (harness, path) = fresh(startup);
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let mut writers = managed(&harness, &io, &ready);
    assert_eq!(writers.len(), 1);
    polls(3).await;
    append(&path, &row("m1", "first"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["first"]);
    let writer = writers.pop().unwrap();
    (harness, path, io, ready, writer)
}

// The wait for a stop may be cancelled: the channel stays hosted while the admitted POST runs, no
// new writer starts beside the old actor, and it frees once that actor ended.
#[tokio::test(start_paused = true)]
async fn a_cancelled_stop_frees_the_channel_only_after_its_post_in_flight_settled() {
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let _hosts = crate::config::session_hosts::force_for_test(Some("book"), &[(CHANNEL, "book")]);
    let (harness, path, io, ready, writer) = hosting().await;
    harness.port.lazy.store(true, Ordering::SeqCst);
    let returned_before = harness.lease.released.load(Ordering::SeqCst);
    let (release, hold) = tokio::sync::oneshot::channel();
    *harness.port.hold.lock().unwrap() = Some(hold);
    append(&path, &row("m2", "held"));
    polls(2).await;
    assert_eq!(*harness.port.started.lock().unwrap(), ["http"]);
    assert_eq!(
        crate::services::tui_o::writer::deliver::posts_in_flight(CHANNEL),
        Some(1)
    );

    let waited = tokio::time::timeout(POLL_INTERVAL, writer.stop_and_join()).await;
    assert!(waited.is_err(), "the stop waits for the POST in flight");
    polls(2).await;
    assert!(ready.is_hosted(CHANNEL), "hosted while its POST runs");
    assert_eq!(
        harness.lease.released.load(Ordering::SeqCst),
        returned_before
    );
    assert!(!ready.accepts(CHANNEL), "but it takes no work");
    assert!(
        managed(&harness, &io, &ready).is_empty(),
        "no writer beside it"
    );

    release.send(()).unwrap();
    polls(2).await;
    assert!(!ready.is_hosted(CHANNEL), "freed once its actor ended");
    assert_eq!(
        crate::services::tui_o::writer::deliver::posts_in_flight(CHANNEL),
        Some(0)
    );
    assert_eq!(
        harness.lease.released.load(Ordering::SeqCst),
        returned_before + 1
    );
    assert_eq!(harness.port.posts(), ["first", "held"]);
    let again = managed(&harness, &io, &ready);
    assert_eq!(again.len(), 1);
    for writer in again {
        writer.stop_and_join().await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_panicked_actor_never_reports_writer_stopped_or_releases_its_claim() {
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (harness, path, io, ready, writer) = hosting().await;
    let (panicked, witnessed) = tokio::sync::oneshot::channel();
    let panicked = Mutex::new(Some(panicked));
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        panicked.lock().unwrap().take().unwrap().send(()).unwrap();
        panic!("actor POST hook panicked");
    }));
    append(&path, &row("m2", "panic"));
    tokio::time::advance(POLL_INTERVAL * 2).await;
    witnessed.await.unwrap();
    let stopped = writer.stop_and_join().await;
    assert!(
        stopped.is_err(),
        "an abnormal actor end is not WriterStopped"
    );
    assert!(ready.is_hosted(CHANNEL), "its unconfirmed end stays fenced");
    assert!(!ready.accepts(CHANNEL));
    assert!(managed(&harness, &io, &ready).is_empty());
}
