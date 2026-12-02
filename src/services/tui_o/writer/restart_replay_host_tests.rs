use super::*;
use crate::services::tui_o::shadow::CaptureBatch;
use crate::services::tui_o::store::ledger::LocalRetryMark;
use crate::services::tui_o::writer::boot;
use std::io::BufWriter;
use std::time::Duration;

const REPLAY_CHANNEL: u64 = 960_125_808;

fn fixture_records(settled: usize, open: Option<bool>) -> (Harness, SourceId, PieceWork) {
    let (harness, path, source) = switched_over_on(REPLAY_CHANNEL, b"");
    let mut raw = Vec::new();
    let mut records = Vec::new();
    let mut entries = Vec::new();
    let mut deriver = UnitDeriver::new(REPLAY_CHANNEL, ShadowProvider::Claude);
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
    let event = p5_event(
        REPLAY_CHANNEL,
        "claude",
        p5::BindingTarget::Source(source.clone()),
    );
    p5_log(harness._runtime.path(), REPLAY_CHANNEL, &event);
    // The latency probe measures the host, without the fake port reading the entire ledger.
    *harness.port.ledger.lock().unwrap() = None;
    (harness, source, fresh_piece.unwrap())
}

#[tokio::test(start_paused = true)]
async fn restart_replay_host_refilters_after_unmarked_open_history_settlement() {
    let _selected = test_override::force_candidates(&[(REPLAY_CHANNEL, ClaudeTui)]);
    let (harness, _, _) = fixture_records(1, Some(false));
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    boot::capture();
    let mut handles = managed(&harness, &io, &ready);
    assert_eq!(handles.len(), 1);
    polls(12).await;
    handles.pop().unwrap().stop_and_join().await.unwrap();
    p5::set_test_root(None);

    assert_eq!(harness.port.posts(), ["new piece"]);
    assert_eq!(harness.port.history_reads.load(Ordering::SeqCst), 1);
    let store = harness.channel();
    let ledger = store.ledger();
    assert!(ledger.unresolved().is_none());
    assert_eq!(
        ledger.piece(1).unwrap().outcome,
        Some(PieceOutcome::Posted(1001))
    );
    assert_eq!(ledger.next_serial(), 3);
    let events = boot::events();
    let refilters: Vec<_> = events
        .iter()
        .filter(|event| event.stage == "refilter")
        .collect();
    assert_eq!(refilters.len(), 1);
    assert_eq!(refilters[0].details.replay.posted, 2);
}

#[tokio::test]
async fn restart_replay_cooperative_drain_observes_stop_before_a_fresh_backlog_finishes() {
    let _selected = test_override::force_candidates(&[(REPLAY_CHANNEL, ClaudeTui)]);
    let (harness, _, _) = fixture_records(128, None);
    let ledger = harness
        ._runtime
        .path()
        .join("o_store")
        .join(REPLAY_CHANNEL.to_string())
        .join("ledger.jsonl");
    std::fs::write(&ledger, b"").unwrap();
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        if let Some(send) = send.lock().unwrap().take() {
            send.send(()).unwrap();
        }
    }));
    let mut handles = managed(&harness, &io, &ready);
    assert_eq!(handles.len(), 1);
    let handle = handles.pop().unwrap();
    let stopper = tokio::spawn(async move {
        receive.await.unwrap();
        handle.stop_and_join().await.unwrap();
    });
    tokio::time::timeout(Duration::from_secs(5), stopper)
        .await
        .unwrap()
        .unwrap();
    p5::set_test_root(None);
    let posted = harness.port.posts();
    assert!(!posted.is_empty());
    assert!(
        posted.len() < 129,
        "drain never yielded to its stop: {}",
        posted.len()
    );
    assert_eq!(
        harness.channel().ledger().next_serial(),
        posted.len() as u64
    );
}
