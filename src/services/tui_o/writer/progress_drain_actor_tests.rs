use std::time::Duration;

use crate::services::chat::status::o_verdict_for_tests;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
use crate::services::tui_o::writer::progress;
use crate::services::tui_o::writer::test_support::*;
use std::sync::Arc;
use std::sync::atomic::Ordering;

struct Drained {
    posts: usize,
    debt: usize,
    verdict: &'static str,
}

fn startup_log_on(channel: u64, writer: &mut Writer) -> Arc<FakeBindings> {
    let bindings = Arc::new(FakeBindings::new());
    let sources: Vec<SourceId> = writer.store().cursors().map(|c| c.source.clone()).collect();
    for (seq, source) in (1..).zip(sources) {
        let target = BindingTarget::Source(source);
        let mut event = bound(seq, None, target, BindingCause::Startup, None);
        event.channel_id = channel;
        bindings.commit(event);
    }
    bindings
}

async fn drain(channel: u64, release: bool) -> Drained {
    let (harness, path, _) = switched_over_on(channel, &row("m0", "before"));
    harness.gate.acquired();
    harness.lease.busy.store(true, Ordering::SeqCst);
    *harness.port.delay.lock().unwrap() = Some(Duration::from_secs(1));
    let mut writer = harness.writer();
    let bindings = startup_log_on(channel, &mut writer);
    let (stop, task) = spawn_with(writer, ShadowProvider::Claude, bindings);
    let rows: Vec<u8> = (1..=400)
        .flat_map(|n| row(&format!("m{n}"), &format!("piece {n}")))
        .collect();
    append(&path, &rows);
    for _ in 0..100 {
        if progress::read(channel).is_some_and(|at| at.debt >= 399) {
            break;
        }
        polls(1).await;
    }
    let first = progress::read(channel).unwrap_or_else(|| {
        let alarms = harness.alarms.taken();
        panic!(
            "no position: ended {} alarms {alarms:?}",
            task.is_finished()
        )
    });
    assert!(first.debt >= 399, "{first:?}");
    assert_eq!(o_verdict_for_tests(channel, 900), "none", "first seen now");
    let seen = tokio::time::Instant::now();
    harness.lease.busy.store(!release, Ordering::SeqCst);
    tokio::time::sleep_until(seen + Duration::from_secs(302)).await;
    let debt = progress::read(channel).expect("the actor still runs").debt;
    let verdict = o_verdict_for_tests(channel, 900);
    let posts = harness.port.posts().len();
    halt(stop, task).await;
    Drained {
        posts,
        debt,
        verdict,
    }
}

#[tokio::test(start_paused = true)]
async fn a_drain_posting_every_second_for_300_s_is_no_delivery_stall() {
    let drained = drain(7_333_601, true).await;
    assert!(drained.posts > 300, "300 answered: {}", drained.posts);
    assert!(drained.debt > 0, "the drain still runs");
    assert_eq!(drained.verdict, "none");
}

#[tokio::test(start_paused = true)]
async fn a_drain_held_on_a_busy_lease_for_300_s_is_a_delivery_stall() {
    let drained = drain(7_333_602, false).await;
    assert_eq!(drained.posts, 0);
    assert_eq!(drained.verdict, "o_delivery_stalled");
}

#[tokio::test(start_paused = true)]
async fn local_retry_publishing_checks_an_excluded_root_once_without_reposting() {
    use crate::services::tui_o::store::ledger::{LedgerEntry, LocalRetryMark};
    use crate::services::tui_o::writer::actor::{POLL_INTERVAL, run_channel};
    use tokio::sync::watch;
    use tokio::time::{Instant, timeout};

    let (harness, path, _) = switched_over_on(8_385_001, b"");
    harness.gate.acquired();
    let mut store = harness.channel();
    let mut unit_key = unit("excluded-retry");
    unit_key.channel_id = store.init().channel;
    for entry in [
        LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            summary: None,
            notice_origin: None,
            serial: 0,
            unit_key: unit_key.clone(),
            piece_index: 0,
            payload: "excluded".into(),
            anchor_id: store.ledger().anchor(),
            epoch: 1,
            nonce: None,
            local_retry: Some(LocalRetryMark::Budget),
        },
        LedgerEntry::NotFound { serial: 0 },
        LedgerEntry::Excluded {
            unit_key,
            reason: "excluded".into(),
            settled_coord: None,
        },
    ] {
        store.append_ledger(entry).unwrap();
    }
    let mut writer = writer_over(&harness, store);
    let channel = writer.channel();
    let bindings = startup_log_on(channel, &mut writer);
    let (stop, stopped) = watch::channel(false);
    let (resumed, mut resumed_rx) = watch::channel(false);
    let start = Instant::now();
    let task = tokio::spawn(run_channel(
        writer,
        ShadowProvider::Claude,
        bindings,
        stopped,
        resumed,
    ));

    timeout(POLL_INTERVAL, resumed_rx.wait_for(|up| *up))
        .await
        .expect("resume without waiting for a retry")
        .unwrap();
    assert_eq!(Instant::now(), start);
    assert_eq!(progress::read(channel).map(|p| p.debt), Some(0));
    assert!(harness.port.posts().is_empty());

    append(&path, &row("next", "next answer"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["next answer"]);
    assert_eq!(progress::read(channel).map(|p| p.debt), Some(0));
    halt(stop, task).await;
}
