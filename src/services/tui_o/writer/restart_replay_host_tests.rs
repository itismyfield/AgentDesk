use super::*;
use crate::services::tui_o::shadow::{CaptureBatch, CapturedRecord};
use crate::services::tui_o::store::delivery_evidence;
use crate::services::tui_o::store::ledger::{LedgerEntry, LocalRetryMark};
use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink, Successor};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::boot;
use crate::services::tui_o::writer::pieces::PieceWork;
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
use std::io::{BufWriter, Write};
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
                tool_card_members: Vec::new(),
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
                tool_card_members: Vec::new(),
                confirmation: None,
            });
            harness.port.say(BOT, &text);
        } else if is_open {
            entries.push(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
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
    // Recover history for a retired transcript alongside the active spool.
    let retired_path = harness._runtime.path().join("retired.jsonl");
    let retired_row = row("retired", "excluded before the operator boundary");
    std::fs::write(&retired_path, &retired_row).unwrap();
    let retired =
        crate::services::tui_o::shadow::binding_reader::source_id_for("retired", &retired_path)
            .unwrap();
    let through = retired_row.len() as u64;
    let mut excluded = fresh_piece.as_ref().unwrap().unit_key.clone();
    excluded.native_key = "retired".to_owned();
    entries.extend([
        LedgerEntry::Excluded {
            unit_key: excluded,
            reason: "retired transcript history".into(),
        },
        LedgerEntry::BoundaryResolved {
            source: retired.clone(),
            from: through,
            excluded_range: 0..through,
            operator: "fixture operator".into(),
            at,
            evidence: None,
        },
        LedgerEntry::SpoolGc {
            source: retired,
            segment_start: 0,
            through,
        },
    ]);
    let ledger = harness.port.ledger.lock().unwrap().clone().unwrap();
    let mut output = BufWriter::new(std::fs::File::create(ledger).unwrap());
    #[derive(serde::Serialize)]
    struct Line {
        at: chrono::DateTime<Utc>,
        entry: LedgerEntry,
    }
    for entry in entries {
        serde_json::to_writer(&mut output, &Line { at, entry }).unwrap();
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

async fn observe_host(settled: usize) -> (Duration, usize) {
    let _fixture = STARTUP_FIXTURE.lock().await;
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let (harness, _, _) = fixture(settled);
    harness.gate.acquired();
    let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
    let first = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&first);
    let started = Instant::now();
    *harness.port.on_post.lock().unwrap() = Some(Box::new(move || {
        let calls = RESTART_POLICY_CALLS.with(|calls| calls.get().unwrap().1);
        seen.lock()
            .unwrap()
            .get_or_insert((started.elapsed(), calls));
    }));
    RESTART_POLICY_CALLS.with(|calls| calls.set(Some((CHANNEL, 0))));
    boot::capture();
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let mut handles = managed(&harness, &io, &ready);
    assert_eq!(handles.len(), 1, "actual managed host must be selected");
    let timeout = tokio::time::timeout(Duration::from_secs(30), async {
        while first.lock().unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    handles.pop().unwrap().stop_and_join().await.unwrap();
    RESTART_POLICY_CALLS.with(|calls| calls.set(None));
    p5::set_test_root(None);
    timeout.expect("managed host never posted the fresh piece");
    assert_eq!(harness.port.posts(), ["new piece"], "settled reposts = 0");
    let channel = harness.channel();
    assert_eq!(channel.ledger().violation(), None);
    assert_eq!(channel.ledger().next_serial(), settled as u64 + 1);
    let observed = first.lock().unwrap().unwrap();
    assert!(observed.1 > 0, "counter missed the actor runtime thread");
    let events = boot::events();
    for stage in [
        "recover",
        "wait_metadata",
        "port",
        "hosted",
        "resume",
        "resume_replay",
        "first_drain",
        "first_post",
        "first_posted",
    ] {
        assert!(
            events.iter().any(|event| event.channel == CHANNEL
                && event.stage == stage
                && event.status == "ok"),
            "missing stage {stage}: {events:?}"
        );
    }
    let output = std::fs::read_to_string(log.path()).unwrap();
    let channel_field = format!("channel={CHANNEL}");
    let resume = output
        .lines()
        .filter(|line| line.contains("[tui_o] writer boot stage"))
        .find(|line| {
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            fields.contains(&channel_field.as_str())
                && fields.contains(&"stage=\"resume\"")
                && fields.contains(&"status=\"ok\"")
        })
        .expect("expected a successful writer resume log");
    for field in ["pieces", "latest", "excluded", "gc", "resolved", "sealed"] {
        let key = format!("{field}_bytes_estimate=");
        let bytes = resume
            .split_ascii_whitespace()
            .find_map(|part| part.strip_prefix(&key))
            .and_then(|value| value.parse::<usize>().ok());
        assert!(bytes.is_some_and(|bytes| bytes > 0), "{key} in {resume}");
    }
    let mut replay_events = events
        .iter()
        .filter(|event| event.channel == CHANNEL && event.stage == "resume_replay");
    let resumed = replay_events.next().unwrap();
    assert!(replay_events.next().is_none());
    let costs = resumed.details.resume_replay.as_ref().unwrap();
    assert_eq!(costs.sources, 1);
    assert_eq!(costs.spool_calls, 1);
    assert_eq!(resumed.details.records, settled as u64 + 1);
    assert_eq!(resumed.details.replay.posted, settled);
    assert_eq!(
        resumed.details.replay.kept,
        if settled == 0 { 2 } else { 1 }
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.stage == "first_post")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.stage == "first_posted")
            .count(),
        1
    );
    eprintln!(
        "restart_replay_host settled={settled} first_post_ms={} policy_calls_before_post={} post_count=1",
        observed.0.as_millis(),
        observed.1
    );
    observed
}

// First-POST latency is observed, not gated: runner load alone can push it past the 2 s SLO.
#[tokio::test]
async fn restart_replay_host_settled_20000_posts_once_and_reports_first_post_ms() {
    let (elapsed, _) = observe_host(SETTLED).await;
    if elapsed >= Duration::from_secs(2) {
        eprintln!(
            "restart_replay_host first_post_ms={} exceeds_2s_slo=true",
            elapsed.as_millis()
        );
    }
}

fn linked_spools(source_count: usize, bodies: &[String]) -> Harness {
    let harness = Harness::new();
    let mut store = harness.channel();
    let mut rotation = Rotation::default();
    let mut log = Vec::new();
    let chain_len = source_count / 2;
    let per_source = bodies.len() / source_count;
    let mut old = None;
    for index in 0..source_count {
        let (chain, depth) = (index / chain_len, index % chain_len);
        let first = (depth * 2 + chain) * per_source;
        let raw: Vec<_> = bodies[first..first + per_source]
            .iter()
            .flat_map(|body| row(body, body))
            .collect();
        let session = format!("replay-{index}");
        let path = harness._runtime.path().join(format!("{session}.jsonl"));
        std::fs::write(&path, raw).unwrap();
        let source = source_id_for(&session, &path).unwrap();
        let mut capture = SourceCapture::open(source.clone(), 0).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("fixture must spool every record");
        };
        store.attach_source(&source).unwrap();
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();

        let mut event: p5::BindingEvent = serde_json::from_slice(&startup(source.clone())).unwrap();
        event.seq = index as u64 + 1;
        event.tmux_session = format!("replay-chain-{chain}");
        if depth > 0 {
            let (old_source, through) = old.take().unwrap();
            rotation.successors.insert(
                source_key(&old_source),
                Successor {
                    source: source.clone(),
                    seq: Some(event.seq),
                    tmux_session: Some(event.tmux_session.clone()),
                    drain_to: Some(through),
                    proof: None,
                },
            );
            event.old = Some(old_source);
            event.cause = p5::BindingCause::Clear;
        }
        old = Some((source.clone(), batch.captured_through));
        rotation.links.insert(
            source_key(&source),
            SourceLink {
                source,
                seq: event.seq,
                parent: None,
                committed_at: event.committed_at,
                boundary: Boundary::Owed { from: 0 },
                hot_candidate: None,
            },
        );
        serde_json::to_writer(&mut log, &event).unwrap();
        log.push(b'\n');
    }
    store.write_rotation(&rotation).unwrap();
    store.set_binding_checkpoint(source_count as u64).unwrap();
    p5_log(harness._runtime.path(), CHANNEL, &log);
    *harness.port.ledger.lock().unwrap() = None;
    harness
}

#[tokio::test]
async fn restart_replay_host_orders_many_sources_without_repeated_link_scans() {
    let _selected = test_override::force_candidates(&[(CHANNEL, ClaudeTui)]);
    let bodies: Vec<_> = (0..128)
        .map(|index| format!("replay body {index:03}"))
        .collect();
    let requested: Vec<_> = bodies
        .iter()
        .map(|body| (unit(&format!("{body}:0")), 0))
        .collect();
    let mut checks = Vec::new();
    for source_count in [16, 64, 128] {
        let harness = linked_spools(source_count, &bodies);
        harness.gate.acquired();
        let (io, ready) = (TestIo::over(&harness), Arc::new(Readiness::default()));
        boot::capture();
        let mut handles = managed(&harness, &io, &ready);
        assert_eq!(handles.len(), 1);
        let posted = poll_within(
            async || {
                (harness.port.posts().len() >= bodies.len())
                    .then_some(())
                    .ok_or_else(|| format!("host has not posted replay: {:?}", io.alarms.halted()))
            },
            WAIT_CAP,
            "restart replay delivery",
        )
        .await;
        await_within(handles.pop().unwrap().stop_and_join(), WAIT_CAP)
            .await
            .unwrap();
        p5::set_test_root(None);
        posted.unwrap();

        let resume = boot::events()
            .into_iter()
            .find(|event| {
                event.channel == CHANNEL && event.stage == "resume_replay" && event.status == "ok"
            })
            .expect("actual host must replay its retained spool");
        let inspected = resume.details.replay.order_links_checked;
        eprintln!(
            "restart_replay_host sources={source_count} records={} order_links_checked={inspected} resume_replay_ms={}",
            resume.details.records, resume.elapsed_ms
        );
        assert_eq!(resume.details.records, bodies.len() as u64);
        assert_eq!(
            harness.port.posts(),
            bodies,
            "replay order, bodies and no duplicate POSTs"
        );
        let store = harness.channel();
        assert_eq!(store.ledger().violation(), None);
        assert_eq!(store.ledger().next_serial(), bodies.len() as u64);
        let evidence = delivery_evidence::local(
            harness._runtime.path(),
            CHANNEL,
            &requested,
            tokio::time::Instant::now() + WAIT_CAP,
        )
        .unwrap();
        for ((key, piece_index), message) in requested
            .iter()
            .zip(harness.port.history.lock().unwrap().iter())
        {
            assert_eq!(
                evidence.confirmed_post(key, *piece_index, BOT),
                Some(message.id)
            );
        }
        checks.push((source_count, inspected));
    }
    for (source_count, inspected) in checks {
        assert!(
            (1..=2 * source_count).contains(&inspected),
            "{source_count} sources: inspected {inspected} links, expected at most {}",
            2 * source_count
        );
    }
}
