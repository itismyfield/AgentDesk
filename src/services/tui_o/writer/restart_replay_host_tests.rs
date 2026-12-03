use super::*;
use crate::services::tui_o::shadow::CaptureBatch;
use crate::services::tui_o::store::ledger::{LocalRetryMark, PieceDisposition};
use crate::services::tui_o::writer::rotation::Owe;
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::{boot, replay};
use std::io::BufWriter;
use std::time::{Duration, Instant};

const SETTLED: usize = 20_000;
// Large startup fixtures share their I/O budget; the library still uses its default parallelism.
static STARTUP_FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fixture(settled: usize) -> (Harness, SourceId, PieceWork) {
    fixture_records(settled, None)
}

fn fixture_records(settled: usize, open: Option<bool>) -> (Harness, SourceId, PieceWork) {
    let (harness, path, source) = switched_over(b"");
    let mut raw = Vec::new();
    let mut records = Vec::new();
    let mut entries = Vec::new();
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut fresh_piece = None;
    let at = Utc::now();
    for index in 0..=settled + usize::from(open.is_some()) {
        let is_open = open.is_some() && index == settled;
        let text = if index < settled {
            format!("settled body {index}")
        } else if is_open {
            "open already posted".to_owned()
        } else {
            "new piece".to_owned()
        };
        let line = row(&format!("restart-{index}"), &text);
        let start = raw.len() as u64;
        raw.extend_from_slice(&line);
        let record = CapturedRecord {
            start,
            end: raw.len() as u64,
            line: line[..line.len() - 1].to_vec(),
        };
        let derived = deriver.derive(&record);
        let [Derived::Piece(piece)] = derived.as_slice() else {
            panic!("fixture must derive one body piece: {derived:?}");
        };
        if index < settled {
            entries.push(LedgerEntry::Prepared {
                reply_to: None,
                notice_origin: None,
                serial: index as u64,
                unit_key: piece.unit_key.clone(),
                piece_index: piece.index,
                payload: piece.payload.clone(),
                anchor_id: if index == 0 { 100 } else { 999 + index as u64 },
                epoch: 1,
                local_retry: None,
            });
            entries.push(LedgerEntry::Posted {
                serial: index as u64,
                msg_id: 1000 + index as u64,
                confirmation: None,
            });
            harness.port.say(BOT, &text);
        } else if is_open {
            entries.push(LedgerEntry::Prepared {
                reply_to: None,
                notice_origin: None,
                serial: settled as u64,
                unit_key: piece.unit_key.clone(),
                piece_index: piece.index,
                payload: piece.payload.clone(),
                anchor_id: 999 + settled as u64,
                epoch: 1,
                local_retry: open.unwrap().then_some(LocalRetryMark::Budget),
            });
            harness.port.say(BOT, &text);
        } else {
            fresh_piece = Some(piece.clone());
        }
        records.push(record);
    }
    std::fs::write(&path, &raw).unwrap();
    let mut channel = harness.channel();
    let batch = CaptureBatch {
        source: source.clone(),
        records,
        captured_through: raw.len() as u64,
    };
    channel
        .append_spool(&batch, &hex::encode(Sha256::digest(&raw)))
        .unwrap();
    drop(channel);
    let ledger = harness.port.ledger.lock().unwrap().clone().unwrap();
    let mut output = BufWriter::new(std::fs::File::create(ledger).unwrap());
    for entry in entries {
        serde_json::to_writer(&mut output, &serde_json::json!({"at": at, "entry": entry})).unwrap();
        output.write_all(b"\n").unwrap();
    }
    output.flush().unwrap();
    output.get_ref().sync_all().unwrap();
    drop(output);
    let channel = harness.channel();
    assert_eq!(
        channel.ledger().next_serial(),
        settled as u64 + u64::from(open.is_some())
    );
    assert_eq!(channel.ledger().violation(), None);
    drop(channel);
    p5_log(harness._runtime.path(), CHANNEL, &startup(source.clone()));
    // The latency probe measures the host, without the fake port reading the entire ledger.
    *harness.port.ledger.lock().unwrap() = None;
    (harness, source, fresh_piece.unwrap())
}

async fn open_host(marked: bool) {
    let _fixture = STARTUP_FIXTURE.lock().await;
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (harness, _, _) = fixture_records(SETTLED, Some(marked));
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    boot::capture();
    RESTART_POLICY_CALLS.with(|calls| calls.set(Some((CHANNEL, 0))));
    let calls_at_history = Arc::new(AtomicUsize::new(0));
    let history_count = Arc::clone(&calls_at_history);
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        history_count.store(
            RESTART_POLICY_CALLS.with(|calls| calls.get().unwrap().1),
            Ordering::SeqCst,
        );
    }));
    let mut handles = managed(&harness, &io, &ready);
    assert_eq!(handles.len(), 1);
    polls(12).await;
    handles.pop().unwrap().stop_and_join().await.unwrap();
    let calls = calls_at_history.load(Ordering::SeqCst);
    RESTART_POLICY_CALLS.with(|calls| calls.set(None));
    p5::set_test_root(None);
    assert_eq!(harness.port.posts(), ["new piece"]);
    assert_eq!(harness.port.history_reads.load(Ordering::SeqCst), 1);
    assert!(
        calls > 0 && calls < 32,
        "marked={marked} policy calls={calls}"
    );
    let store = harness.channel();
    assert!(store.ledger().unresolved().is_none());
    assert!(matches!(
        store.ledger().piece(SETTLED as u64).unwrap().outcome,
        Some(PieceOutcome::Posted(_))
    ));
    assert_eq!(store.ledger().next_serial(), SETTLED as u64 + 2);
    let events = boot::events();
    let refilters = events
        .iter()
        .filter(|event| event.stage == "refilter")
        .collect::<Vec<_>>();
    assert_eq!(refilters.len(), 1, "one refilter after existing settlement");
    assert_eq!(refilters[0].details.replay.posted, SETTLED + 1);
    let drain = events
        .iter()
        .find(|event| event.stage == "first_drain" && event.status == "ok")
        .unwrap();
    assert!(
        drain.details.done <= 2,
        "old drain scaled: {}",
        drain.details.done
    );
    eprintln!(
        "open_host marked={marked} calls={calls} drain_steps={} refilter_skip={}",
        drain.details.done, refilters[0].details.replay.posted
    );
}

#[tokio::test(start_paused = true)]
async fn restart_replay_host_refilters_after_unmarked_open_history_settlement() {
    open_host(false).await;
}
