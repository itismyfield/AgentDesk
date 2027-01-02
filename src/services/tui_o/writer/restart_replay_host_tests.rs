use super::*;
use crate::services::tui_o::shadow::{CaptureBatch, CapturedRecord};
use crate::services::tui_o::store::ledger::confirmed_post;
use crate::services::tui_o::store::ledger::{LedgerEntry, LocalRetryMark};
use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink, Successor};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::boot;
use crate::services::tui_o::writer::pieces::{PieceWork, SummaryInputs};
use crate::services::tui_o::writer::rotation::Sources;
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
use std::io::{BufWriter, Write};

fn fixture(settled: usize) -> (Harness, SourceId, PieceWork) {
    fixture_records(settled, None)
}

fn fixture_records(settled: usize, open: Option<bool>) -> (Harness, SourceId, PieceWork) {
    fixture_with_debt(settled, open, false)
}

fn fixture_with_debt(
    settled: usize,
    open: Option<bool>,
    early_debt: bool,
) -> (Harness, SourceId, PieceWork) {
    let (harness, path, source) = switched_over(b"");
    let mut raw = Vec::new();
    let mut records = Vec::new();
    let mut entries = Vec::new();
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut fresh_piece = None;
    let at = Utc::now();
    for index in 0..=settled + usize::from(open.is_some()) {
        let is_open = open.is_some() && index == settled;
        let partial = early_debt && index == 0;
        let text = if partial {
            "a".repeat(2500)
        } else if index < settled {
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
        let piece = match derived.as_slice() {
            [Derived::Piece(first), Derived::Piece(_)] if partial => first,
            [Derived::Piece(piece)] if !partial => piece,
            _ => panic!("unexpected fixture pieces: {derived:?}"),
        };
        if index < settled {
            let serial = index as u64;
            entries.push(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                serial,
                unit_key: piece.unit_key.clone(),
                piece_index: piece.index,
                payload: piece.payload.clone(),
                anchor_id: if serial == 0 { 100 } else { 999 + serial },
                epoch: 1,
                nonce: None,
                local_retry: None,
            });
            entries.push(LedgerEntry::Posted {
                serial,
                msg_id: 1000 + serial,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            });
            harness.port.say(BOT, &piece.payload);
        } else if is_open {
            entries.push(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                reply_to: None,
                summary: None,
                notice_origin: None,
                serial: settled as u64,
                unit_key: piece.unit_key.clone(),
                piece_index: piece.index,
                payload: piece.payload.clone(),
                anchor_id: 999 + settled as u64,
                epoch: 1,
                nonce: None,
                local_retry: open.unwrap().then_some(LocalRetryMark::Budget),
            });
            harness.port.say(BOT, &text);
        } else if index >= settled {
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
            settled_coord: None,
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
    *harness.port.ledger.lock().unwrap() = None;
    (harness, source, fresh_piece.unwrap())
}

fn linked_spools(source_count: usize, bodies: &[String], fork: bool) -> Harness {
    let harness = Harness::new();
    let mut store = harness.channel();
    let mut rotation = Rotation::default();
    let mut log = Vec::new();
    let chain_len = source_count.div_ceil(2);
    let mut old = None;
    for index in 0..source_count {
        let (chain, depth) = (index / chain_len, index % chain_len);
        let rank = depth * 2 + chain;
        let range = rank * bodies.len() / source_count..(rank + 1) * bodies.len() / source_count;
        let mut raw = if fork && index == 1 {
            row(&bodies[0], &bodies[0])
        } else {
            Vec::new()
        };
        let inherited = raw.len() as u64;
        raw.extend(bodies[range].iter().flat_map(|body| row(body, body)));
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
        let mut parent = None;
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
                    replaced_by: None,
                },
            );
            if inherited == 0 {
                event.cause = p5::BindingCause::Clear;
            } else {
                parent = Some(old_source.clone());
                event.cause = p5::BindingCause::Fork;
            }
            event.old = Some(old_source);
        }
        old = Some((source.clone(), batch.captured_through));
        rotation.links.insert(
            source_key(&source),
            SourceLink {
                source,
                seq: event.seq,
                parent,
                committed_at: event.committed_at,
                boundary: Boundary::Owed { from: inherited },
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

fn replay_linked(harness: &Harness) -> (VecDeque<Derived>, usize, boot::Event) {
    replay_linked_with_native(harness, false)
}

fn replay_linked_with_native(
    harness: &Harness,
    native: bool,
) -> (VecDeque<Derived>, usize, boot::Event) {
    let mut writer = harness.writer();
    let ledger = writer.store().ledger();
    let provider = ShadowProvider::Claude;
    let mut deriver = UnitDeriver::new(CHANNEL, provider).with_turn_summary(SummaryInputs {
        turn_marks: ledger.summary_turn_marks(),
        disposed: ledger.summary_disposed_unit_hashes(),
        context_window: None,
    });
    p5::set_test_root(Some(harness._runtime.path()));
    let log = Arc::new(ChannelBindingLog::new(CHANNEL, provider));
    let mut sources = Sources::new(CHANNEL, provider, log).with_native_inputs(native);
    let mut owed = VecDeque::new();
    boot::capture();
    let result = sources.resume(&mut writer, &mut deriver, &mut owed);
    p5::set_test_root(None);
    result.unwrap();
    let event = boot::events()
        .into_iter()
        .find(|event| event.stage == "resume_replay" && event.status == "ok")
        .unwrap();
    (owed, sources.owe_key_builds, event)
}

#[test]
fn retired_legacy_backfill_replays_only_debt_without_reading_more_history() {
    check_legacy_backfill(true);
}

#[test]
fn active_legacy_backfill_replays_only_debt_without_reading_more_history() {
    check_legacy_backfill(false);
}

fn check_legacy_backfill(retired: bool) {
    let mut warmed_records = Vec::new();
    for history in [20, 200] {
        let (harness, source, item) = fixture_with_debt(history, None, true);
        if retired {
            harness.channel().set_retired(&source, true).unwrap();
        }
        let (cold, _, cold_event) = replay_linked(&harness);
        assert_eq!(cold_event.details.records, history as u64 + 1);
        assert_eq!(cold.len(), 2);
        assert!(matches!(&cold[0], Derived::Piece(piece) if piece.index == 1));
        assert!(matches!(&cold[1], Derived::Piece(piece) if piece.unit_key == item.unit_key));
        let (warm, _, warm_event) = replay_linked(&harness);
        assert_eq!(warm, cold);
        let costs = warm_event.details.resume_replay.unwrap();
        assert_eq!(costs.source_opens, u64::from(!retired));
        assert_eq!(harness.recovered_spool_records(), 0);
        warmed_records.push(warm_event.details.records);
    }
    assert_eq!(warmed_records, [2, 2]);
}

async fn deliver_captured(harness: &Harness) {
    use crate::services::tui_o::writer::{actor::Actor, progress::Publisher};

    harness.gate.acquired();
    let mut writer = harness.writer();
    let ledger = writer.store().ledger();
    let provider = ShadowProvider::Claude;
    let deriver = UnitDeriver::new(CHANNEL, provider).with_turn_summary(SummaryInputs {
        turn_marks: ledger.summary_turn_marks(),
        disposed: ledger.summary_disposed_unit_hashes(),
        context_window: None,
    });
    p5::set_test_root(Some(harness._runtime.path()));
    let bindings = Arc::new(ChannelBindingLog::new(CHANNEL, provider));
    let sources = Sources::new(CHANNEL, provider, bindings.clone());
    let mut actor = Actor::new_for_test(writer, deriver, sources, bindings);
    actor.resume_sources_for_test().unwrap();
    actor.deliver_owed_for_test(&Publisher::new(CHANNEL)).await;
    drop(actor);
    p5::set_test_root(None);
}

fn capture_more(harness: &Harness, source: &SourceId, rows: &[&[u8]]) {
    let mut store = harness.channel();
    let cursor = store.cursor(source).unwrap();
    let mut capture =
        SourceCapture::reopen(source.clone(), cursor.captured_through, &cursor.prefix_hash)
            .unwrap();
    append(&source.path, &rows.concat());
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("rows must be captured");
    };
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
}

#[tokio::test]
async fn restart_inside_an_answer_replays_only_what_follows_the_settled_history() {
    let prompt = b"{\"type\":\"user\",\"uuid\":\"ask\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n";
    let ended = b"{\"type\":\"system\",\"subtype\":\"turn_duration\",\"durationMs\":5}\n";
    let tool = b"{\"type\":\"assistant\",\"uuid\":\"u-call\",\"apiBlockIndex\":0,\"message\":{\"id\":\"call\",\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]}}\n";
    let result = b"{\"type\":\"user\",\"uuid\":\"u-result\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"toolu_1\",\"content\":\"ok\"}]}}\n";
    for history in [20, 200] {
        let (harness, source, _) = fixture(history);
        capture_more(&harness, &source, &[ended]);
        deliver_captured(&harness).await;
        capture_more(
            &harness,
            &source,
            &[prompt, &row("sent", "already sent"), tool, result],
        );
        deliver_captured(&harness).await;
        capture_more(&harness, &source, &[&row("waiting", "not sent yet")]);
        assert!(harness.port.posts().contains(&"already sent".to_owned()));

        let (owed, _, event) = replay_linked(&harness);
        assert_eq!(event.details.records, 5, "history={history}");

        let path = ledger_path(&harness);
        let full: String = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                let mut entry: serde_json::Value = serde_json::from_str(line).unwrap();
                if let Some(coord) = entry["entry"]["settled_coord"].as_object_mut() {
                    coord.remove("replay");
                }
                format!("{entry}\n")
            })
            .collect();
        std::fs::write(&path, full).unwrap();
        let (expected, _, event) = replay_linked(&harness);
        assert!(event.details.records > history as u64);
        assert!(!expected.is_empty());
        assert_eq!(owed, expected);
    }
}

#[tokio::test]
async fn live_settlement_skips_first_restart_and_backfills_on_retirement() {
    let (harness, source, _) = fixture(0);
    let through = std::fs::metadata(&source.path).unwrap().len();
    append(
        &source.path,
        b"{\"type\":\"system\",\"subtype\":\"turn_duration\",\"durationMs\":5}\n",
    );
    let mut capture = SourceCapture::open(source.clone(), through).unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("missing Claude turn end")
    };
    harness
        .channel()
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    deliver_captured(&harness).await;

    let cursor = harness._runtime.path().join(format!(
        "o_store/{CHANNEL}/cursor/{}.json",
        source_key(&source)
    ));
    let saved =
        || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&cursor).unwrap()).unwrap();
    assert!(saved().get("settled_replay").is_none());
    assert_eq!(harness.recovered_spool_records(), 0);
    let (owed, _, active) = replay_linked(&harness);
    assert!(owed.is_empty());
    assert_eq!(active.details.records, 0);
    let posts = harness.port.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0], "new piece");
    assert!(posts[1].starts_with("-# "));

    harness.channel().set_retired(&source, true).unwrap();
    assert!(saved().get("settled_replay").is_some());
    assert_eq!(harness.recovered_spool_records(), 0);
    let (owed, _, retired) = replay_linked(&harness);
    assert!(owed.is_empty());
    assert_eq!(retired.details.records, 0);
    assert_eq!(harness.port.posts(), posts);
}

async fn check_linked_replay(sources: usize, count: usize, prefix: usize) -> Vec<String> {
    let bodies: Vec<_> = (0..count).map(|i| format!("body {i:03}")).collect();
    let harness = linked_spools(sources, &bodies, false);
    harness.gate.acquired();
    let (mut expected, _, _) = replay_linked(&harness);
    assert_eq!(expected.len(), count + sources);
    let keys = expected.iter().filter_map(|item| match item {
        Derived::Piece(piece) => Some((piece.unit_key.clone(), piece.index)),
        _ => None,
    });
    assert!(keys.eq(bodies.iter().map(|body| (unit(&format!("{body}:0")), 0))));
    let mut writer = harness.writer();
    let mut posted = 0;
    for item in expected.drain(..prefix) {
        posted += usize::from(matches!(item, Derived::Piece(_)));
        assert_eq!(writer.deliver(&item).await, Step::Done);
    }
    drop(writer);
    assert_eq!(harness.port.posts(), bodies[..posted]);
    let (owed, builds, event) = replay_linked(&harness);
    let summary = event.details.replay;
    assert_eq!(event.details.records, bodies.len() as u64);
    assert_eq!(summary.before, bodies.len() + sources);
    assert_eq!(
        (summary.posted, summary.excluded, summary.kept),
        (posted, prefix - posted, expected.len())
    );
    assert!(!summary.deferred);
    assert_eq!(owed, expected);
    assert_eq!(
        owed.iter()
            .filter_map(|item| match item {
                Derived::Piece(piece) => Some(&piece.payload),
                _ => None,
            })
            .collect::<Vec<_>>(),
        bodies[posted..].iter().collect::<Vec<_>>()
    );
    assert!(
        (1..=sources).contains(&builds),
        "{builds} source keys for {sources} sources"
    );
    harness.port.posts()
}

#[test]
fn restart_replay_host_reuses_source_keys_and_preserves_settlement_order() {
    use proptest::prelude::*;
    use proptest::test_runner::{RngSeed, TestRunner};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    assert_eq!(
        runtime.block_on(check_linked_replay(16, 128, 2)),
        ["body 000"]
    );
    let cases = (1usize..=4)
        .prop_map(|depth| depth * 2)
        .prop_flat_map(|sources| (Just(sources), sources..=24))
        .prop_flat_map(|(sources, count)| (Just(sources), Just(count), 0..=count + sources));
    TestRunner::new(ProptestConfig {
        cases: 20,
        rng_seed: RngSeed::Fixed(8803),
        failure_persistence: None,
        ..Default::default()
    })
    .run(&cases, |(sources, count, prefix)| {
        runtime.block_on(check_linked_replay(sources, count, prefix));
        Ok(())
    })
    .unwrap_or_else(|error| panic!("seed=8803 {error}"));
}

#[tokio::test]
async fn stale_replay_proofs_backfill_across_twenty_five_sources_without_replaying_settled_history()
{
    use std::collections::BTreeMap;

    const SOURCES: usize = 25;
    const DEBT: usize = 2;
    for history_per_source in [4, 40] {
        let total = SOURCES * history_per_source;
        let mut bodies: Vec<_> = (0..total).map(|i| format!("body {i:04}")).collect();
        bodies[total - history_per_source] = "a".repeat(2500);
        let mut expected_debt = Vec::new();
        let harness = linked_spools(SOURCES, &bodies, true);
        let mut store = harness.channel();
        let rotation = store.rotation().unwrap();
        let (mut entries, mut serial) = (Vec::new(), 0u64);
        let mut cursors: Vec<_> = store.cursors().cloned().collect();
        let rank = |source: &SourceId| {
            let index: usize = source
                .session_id
                .strip_prefix("replay-")
                .unwrap()
                .parse()
                .unwrap();
            let chain_len = SOURCES.div_ceil(2);
            (index % chain_len) * 2 + index / chain_len
        };
        cursors.sort_by_key(|cursor| rank(&cursor.source));
        assert_eq!(cursors.len(), SOURCES);
        for cursor in &cursors {
            let start = rank(&cursor.source) * history_per_source;
            let link = rotation.link(&cursor.source).unwrap();
            let Boundary::Owed { from } = link.boundary else {
                panic!("expected bound fork")
            };
            let mut through = from;
            let records: Vec<_> = bodies[start..start + history_per_source]
                .iter()
                .map(|body| {
                    let offset = through;
                    through += row(body, body).len() as u64;
                    (body, offset..through)
                })
                .collect();
            assert_eq!(through, cursor.captured_through);
            let last_source = start + records.len() == total;
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
            let mut holes = Vec::new();
            let mut settled = Vec::new();
            for (index, (body, range)) in records.iter().enumerate() {
                let line = row(body, body);
                let record = CapturedRecord {
                    start: range.start,
                    end: range.end,
                    line: line[..line.len() - 1].to_vec(),
                };
                for item in deriver.derive(&record) {
                    let Derived::Piece(piece) = item else {
                        panic!("expected seeded body")
                    };
                    if last_source
                        && ((index == 0 && piece.index == 1) || index + 1 == records.len())
                    {
                        holes.push(range.clone());
                        expected_debt.push(piece.payload);
                    } else {
                        settled.push((piece, range.clone()));
                    }
                }
            }
            let settled_count = settled.len();
            for (index, (piece, range)) in settled.into_iter().enumerate() {
                let mut coord = settled_coord_for_test(cursor.source.clone(), range);
                if index + 1 == settled_count {
                    let seq = rotation.link(&cursor.source).unwrap().seq;
                    let open_holes = certify_settled_coord_for_test(
                        &mut store,
                        &mut coord,
                        (seq, from, if start == 0 { 4 } else { 0 }),
                        &holes,
                    );
                    assert_eq!(open_holes, holes.len());
                }
                entries.push(LedgerEntry::Prepared {
                    tool_card_members: Vec::new(),
                    reply_to: None,
                    summary: None,
                    notice_origin: None,
                    serial,
                    unit_key: piece.unit_key,
                    piece_index: piece.index,
                    payload: piece.payload.clone(),
                    anchor_id: if serial == 0 { 100 } else { 999 + serial },
                    epoch: 1,
                    nonce: None,
                    local_retry: None,
                });
                let message = harness.port.say(BOT, &piece.payload);
                entries.push(LedgerEntry::Posted {
                    serial,
                    msg_id: message.id,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: Some(coord),
                });
                serial += 1;
            }
        }
        drop(store);
        let mut output = BufWriter::new(std::fs::File::create(ledger_path(&harness)).unwrap());
        for entry in entries {
            writeln!(
                output,
                "{}",
                serde_json::json!({"at": Utc::now(), "entry": entry})
            )
            .unwrap();
        }
        output.flush().unwrap();
        output.get_ref().sync_all().unwrap();
        drop(output);
        let mut store = harness.channel();
        assert_eq!(store.ledger().violation(), None);
        for cursor in &cursors {
            store.set_retired(&cursor.source, true).unwrap();
            let doc = harness._runtime.path().join(format!(
                "o_store/{CHANNEL}/cursor/{}.json",
                source_key(&cursor.source)
            ));
            let doc: serde_json::Value =
                serde_json::from_slice(&std::fs::read(doc).unwrap()).unwrap();
            assert_eq!(
                doc["settled_replay"]["projection"],
                if rank(&cursor.source) == 0 { 4 } else { 0 }
            );
            assert_eq!(
                doc["settled_replay"]["captured_through"],
                cursor.captured_through
            );
        }
        drop(store);
        let changed = harness._runtime.path().join(format!(
            "o_store/{CHANNEL}/spool/{}-{:020}.seg",
            source_key(&cursors[0].source),
            0
        ));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(changed)
            .unwrap();
        let old = file.metadata().unwrap().modified().unwrap();
        file.set_modified(old - std::time::Duration::from_secs(5))
            .unwrap();
        drop(file);
        let scanned = harness.recover_boot_segments(ShadowProvider::Claude);
        assert_eq!(
            (
                scanned.verified,
                scanned.scanned,
                scanned.no_proof_sources,
                scanned.manifest_mismatch_sources,
                scanned.spool_records
            ),
            (24, 1, 0, 1, history_per_source as u64)
        );

        let (cold, _, event) = replay_linked_with_native(&harness, true);
        assert_eq!(event.details.records, total as u64 + 1);
        let costs = event.details.resume_replay.unwrap();
        assert_eq!(
            costs.replay_branches,
            BTreeMap::from([
                ("descendant_needs_history", (1, history_per_source as u64)),
                (
                    "incompatible_proof",
                    (SOURCES - 1, (total - history_per_source) as u64 + 1)
                ),
            ])
        );
        assert_eq!(
            costs.backfill_branches,
            BTreeMap::from([("saved", SOURCES)])
        );
        let scanned = harness.recover_boot_segments(ShadowProvider::Claude);
        assert_eq!(
            (
                scanned.verified,
                scanned.scanned,
                scanned.no_proof_sources,
                scanned.manifest_mismatch_sources,
                scanned.spool_records
            ),
            (25, 0, 0, 0, 0)
        );
        let (warm, _, event) = replay_linked_with_native(&harness, true);
        assert_eq!(warm, cold);
        assert_eq!(event.details.records, DEBT as u64);
        let costs = event.details.resume_replay.unwrap();
        assert_eq!(
            costs.replay_branches,
            BTreeMap::from([
                ("proof_tail", (1, DEBT as u64)),
                ("retired_proof", (SOURCES - 1, 0)),
            ])
        );
        assert_eq!(
            costs.backfill_branches,
            BTreeMap::from([("partial_proof", 1), ("retired_proof", SOURCES - 1)])
        );
        assert_eq!(harness.recovered_spool_records(), 0);
        assert!(
            warm.iter()
                .filter_map(|item| match item {
                    Derived::Piece(piece) => Some(piece.payload.as_str()),
                    _ => None,
                })
                .eq(expected_debt.iter().map(String::as_str))
        );
        assert_eq!(expected_debt.len(), DEBT);
        harness.gate.acquired();
        let mut writer = harness.writer();
        for item in warm {
            assert_eq!(writer.deliver(&item).await, Step::Done);
        }
        drop(writer);
        assert_eq!(harness.port.posts(), expected_debt);
        assert!(replay_linked_with_native(&harness, true).0.is_empty());
        assert_eq!(harness.port.posts(), expected_debt);
    }
}

#[tokio::test]
async fn writer_restarts_replay_only_sources_bound_before_shutdown() {
    for (provider, kind, name) in [
        (ShadowProvider::Claude, ClaudeTui, "claude"),
        (ShadowProvider::Codex, CodexTui, "codex"),
    ] {
        let _selected = test_override::force_candidates(&[(CHANNEL, kind)]);
        let (harness, _, source) = switched_over(b"");
        let runtime = harness._runtime.path();
        let line = p5_event(CHANNEL, name, p5::BindingTarget::Source(source.clone()));
        p5_log(runtime, CHANNEL, &line);
        harness.gate.acquired();
        let mut current = source;
        let mut expected = vec![source_key(&current)];
        for restart in 0..=4 {
            let before = expected.len();
            p5::set_test_root(Some(runtime));
            p5::forget_channel_for_tests(CHANNEL);
            boot::capture();
            let io = TestIo::over(&harness);
            let mut handles =
                start_managed(provider, true, cutover::boot_ownership(), || HostParts {
                    io: Arc::clone(&io),
                    runtime_root: Some(root(&harness)),
                    gate: Arc::clone(&harness.gate),
                    readiness: Arc::new(Readiness::default()),
                });
            assert_eq!(handles.len(), 1);
            let drained = poll_within(
                async || {
                    boot::events()
                        .iter()
                        .any(|event| {
                            event.channel == CHANNEL
                                && event.stage == "first_drain"
                                && event.status == "ok"
                        })
                        .then_some(())
                        .ok_or_else(|| format!("{name} boot: {:?}", io.alarms.halted()))
                },
                WAIT_CAP,
                "first drain after restart",
            )
            .await;
            drained.unwrap();
            if restart < 2 {
                let session = format!("fresh-{restart}");
                let path = runtime.join(format!("{session}.jsonl"));
                std::fs::write(&path, b"").unwrap();
                let hook = p5::HookSignal::from_payload_for_test(
                    "session_start",
                    &serde_json::json!({"source":"clear"}),
                );
                let proposal = p5::Proposal {
                    channel_id: CHANNEL,
                    provider: name,
                    tmux_session: "tmux",
                    session_id: Some(&session),
                    path: path.to_str().unwrap(),
                    replaced: Some((current.path.to_str().unwrap(), Some(&current.session_id))),
                    cause: p5::CauseSource::Hook(hook.cause_for_test()),
                    hook: Some(&hook),
                };
                assert_eq!(
                    p5::record_source(&proposal).unwrap(),
                    p5::Committed::Appended
                );
                current = source_id_for(&session, &path).unwrap();
                expected.push(source_key(&current));
                expected.sort();
                poll_within(
                    async || {
                        let seq = harness.store.peek_binding_checkpoint(CHANNEL).unwrap();
                        (seq == Some(expected.len() as u64))
                            .then_some(())
                            .ok_or_else(|| {
                                format!("{name} checkpoint={seq:?} {:?}", io.alarms.halted())
                            })
                    },
                    WAIT_CAP,
                    "fresh session bind",
                )
                .await
                .unwrap();
            }
            await_within(handles.pop().unwrap().stop_and_join(), WAIT_CAP)
                .await
                .unwrap();
            p5::set_test_root(None);
            let count = boot::events()
                .into_iter()
                .find(|event| {
                    event.channel == CHANNEL
                        && event.stage == "resume_replay"
                        && event.status == "ok"
                })
                .unwrap()
                .details
                .resume_replay
                .unwrap()
                .sources;
            let keys: Vec<_> = harness
                .channel()
                .cursors()
                .map(|c| source_key(&c.source))
                .collect();
            eprintln!("provider={name} restart={restart} sources={count} keys={keys:?}");
            assert_eq!(count, before);
            assert_eq!(keys, expected);
        }
    }
}

struct RetainedBody {
    piece: (crate::services::tui_o::shadow::UnitKey, u32),
    text: &'static str,
    range: std::ops::Range<u64>,
}

fn retain_answer(
    harness: &Harness,
    source: &SourceId,
    (id, prompt, text): (&str, &str, &'static str),
    stopped: bool,
) -> RetainedBody {
    let mut store = harness.channel();
    let cursor = store.cursor(source).unwrap();
    let mut capture =
        SourceCapture::reopen(source.clone(), cursor.captured_through, &cursor.prefix_hash)
            .unwrap();
    let input = serde_json::json!({"type":"user","uuid":format!("user-{id}"),
        "message":{"role":"user","content":prompt}});
    let input = format!("{input}\n");
    let body = row(id, text);
    let start = cursor.captured_through + input.len() as u64;
    let range = start..start + body.len() as u64;
    append(&source.path, input.as_bytes());
    append(&source.path, &body);
    if stopped {
        append(
            &source.path,
            b"{\"type\":\"system\",\"subtype\":\"stop_hook_summary\"}\n",
        );
    }
    let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
        panic!("unposted {id} must be captured");
    };
    assert_eq!(batch.records.len(), 2 + usize::from(stopped));
    assert_eq!(batch.records[1].start..batch.records[1].end, range);
    assert_eq!(batch.source, *source);
    store.append_spool(&batch, &capture.prefix_hash()).unwrap();
    let mut key = unit(&format!("{id}:0"));
    key.channel_id = harness.channel_id;
    RetainedBody {
        piece: (key, 0),
        text,
        range,
    }
}

async fn drain_retained_answers(harness: &Harness, expected: &[RetainedBody]) {
    let channel = harness.channel_id;
    let runtime = harness._runtime.path();
    p5::set_test_root(Some(runtime));
    p5::forget_channel_for_tests(channel);
    boot::capture();
    let io = TestIo::over(harness);
    let mut handles = managed(harness, &io, &Arc::new(Readiness::default()));
    assert_eq!(handles.len(), 1, "actual managed writer");
    let result = poll_within(
        async || {
            let replayed = boot::events().iter().any(|event| {
                event.channel == channel && event.stage == "resume_replay" && event.status == "ok"
            });
            (replayed
                && io.repost_turns.load(Ordering::SeqCst) > 0
                && expected
                    .iter()
                    .all(|body| confirmed_post(runtime, channel, &body.piece, BOT).is_some()))
            .then_some(())
            .ok_or_else(|| format!("unsettled replay: {:?}", io.alarms.halted()))
        },
        WAIT_CAP,
        "all retained bodies delivered",
    )
    .await;
    await_within(handles.pop().unwrap().stop_and_join(), WAIT_CAP)
        .await
        .unwrap();
    p5::set_test_root(None);
    result.unwrap();
    assert!(io.alarms.halted().is_empty());
}

fn assert_retained_deliveries(harness: &Harness, source: &SourceId, bodies: &[RetainedBody]) {
    #[derive(serde::Deserialize)]
    struct Observed {
        entry: LedgerEntry,
    }
    let posted = std::fs::read_to_string(ledger_path(harness))
        .unwrap()
        .lines()
        .filter_map(
            |line| match serde_json::from_str::<Observed>(line).unwrap().entry {
                LedgerEntry::Posted {
                    serial,
                    msg_id,
                    settled_coord: Some(coord),
                    ..
                } => Some((serial, msg_id, coord)),
                _ => None,
            },
        )
        .collect::<Vec<_>>();
    let channel = harness.channel();
    assert_eq!(channel.ledger().violation(), None);
    let posts = harness.port.posts();
    let edits = harness.port.edits();
    let messages = harness.port.history.lock().unwrap();
    assert_eq!(posts.len(), messages.len());
    for body in bodies {
        let (serial, _) = channel
            .ledger()
            .latest_piece(&body.piece.0, body.piece.1)
            .unwrap();
        let id = confirmed_post(
            harness._runtime.path(),
            harness.channel_id,
            &body.piece,
            BOT,
        )
        .unwrap();
        let coordinates: Vec<_> = posted
            .iter()
            .filter(|(s, _, _)| *s == serial)
            .map(|(_, message, coord)| (*message, &coord.source, &coord.range))
            .collect();
        assert_eq!(coordinates, [(id, source, &body.range)]);
        let deliveries: Vec<_> = messages
            .iter()
            .zip(&posts)
            .filter(|(seen, post)| {
                seen.id == id || post.contains(body.text) || seen.content.contains(body.text)
            })
            .map(|(seen, post)| (seen.id, post.as_str(), seen.content.as_str()))
            .collect();
        assert_eq!(deliveries, [(id, body.text, body.text)]);
        for (message, content) in &edits {
            if *message == id || content.contains(body.text) {
                assert_eq!((*message, content.as_str()), (id, body.text));
            }
        }
    }
}

fn bind_retained_source(harness: &Harness, source: &SourceId) {
    let channel = harness.channel_id;
    let mut event: p5::BindingEvent = serde_json::from_slice(&p5_event(
        channel,
        "claude",
        p5::BindingTarget::Source(source.clone()),
    ))
    .unwrap();
    event.execution_nonce = Some("e".repeat(32));
    let binding_line = serde_json::to_string(&event).unwrap() + "\n";
    p5_log(harness._runtime.path(), channel, binding_line.as_bytes());
}

fn end_retained_answer(harness: &Harness, source: &SourceId) {
    let channel = harness.channel_id;
    p5::set_test_root(Some(harness._runtime.path()));
    let history = ChannelBindingLog::new(channel, ShadowProvider::Claude)
        .binding_history(channel)
        .unwrap();
    let [binding] = history.as_slice() else {
        panic!("missing startup binding")
    };
    append_restart_end(harness, &source.path, binding, None);
    p5::set_test_root(None);
}

#[tokio::test]
async fn restart_after_a_physical_end_replays_only_new_answers_once() {
    const CHANNEL_ID: u64 = 7_651_013_464;
    let _selected = test_override::force_candidates(&[(CHANNEL_ID, ClaudeTui)]);
    let (harness, _, source) = switched_over_on(CHANNEL_ID, b"");
    harness.gate.acquired();
    bind_retained_source(&harness, &source);
    let history = b"{\"type\":\"progress\"}\n".repeat(200);
    capture_more(&harness, &source, &[&history]);
    let mut bodies = vec![retain_answer(
        &harness,
        &source,
        ("x", "first", "first reply"),
        false,
    )];
    end_retained_answer(&harness, &source);
    drain_retained_answers(&harness, &bodies).await;
    drain_retained_answers(&harness, &bodies).await;

    bodies.push(retain_answer(
        &harness,
        &source,
        ("y", "next", "next reply"),
        true,
    ));
    drain_retained_answers(&harness, &bodies).await;
    assert_retained_deliveries(&harness, &source, &bodies);
    let replay = boot::events()
        .into_iter()
        .find(|event| {
            event.channel == CHANNEL_ID && event.stage == "resume_replay" && event.status == "ok"
        })
        .unwrap();
    assert_eq!(
        replay.details.records, 3,
        "only the new prompt, reply and stop"
    );
}

#[tokio::test]
async fn unpublished_claude_resume_keeps_each_body_at_its_own_source_range() {
    use crate::services::tui_o::shadow::UnitKind;
    use crate::services::tui_o::store::restart_end;

    #[derive(Clone, Copy, PartialEq)]
    enum Case {
        Settled,
        Released,
        Unreleased,
        Partial,
    }
    const CHANNEL_ID: u64 = 7_651_006_253;
    const X: (&str, &str, &str) = ("x", "X PROMPT", "X OWN BODY");
    const Y: (&str, &str, &str) = ("y", "SUCCESSOR PROMPT", "SUCCESSOR BODY");
    let _selected = test_override::force_candidates(&[(CHANNEL_ID, ClaudeTui)]);
    for case in [
        Case::Settled,
        Case::Released,
        Case::Unreleased,
        Case::Partial,
    ] {
        let (harness, _, source) = switched_over_on(CHANNEL_ID, b"");
        harness.gate.acquired();
        let runtime = harness._runtime.path();
        bind_retained_source(&harness, &source);
        let mut bodies = vec![retain_answer(&harness, &source, X, case == Case::Settled)];
        if case == Case::Released {
            end_retained_answer(&harness, &source);
        }
        let ends = restart_end::read_durable(runtime, CHANNEL_ID).unwrap();
        let boundaries: Vec<_> = ends.iter().map(|end| (&end.source, end.cutoff)).collect();
        if case == Case::Released {
            assert_eq!(boundaries, [(&source, bodies[0].range.end)]);
        } else {
            assert!(boundaries.is_empty());
        }
        assert!(harness.port.posts().is_empty());
        assert!(
            harness
                .channel()
                .ledger()
                .latest_piece(&bodies[0].piece.0, 0)
                .is_none()
        );
        if case == Case::Settled {
            drain_retained_answers(&harness, &bodies).await;
            assert_retained_deliveries(&harness, &source, &bodies);
        }
        if case != Case::Partial {
            bodies.push(retain_answer(&harness, &source, Y, true));
            assert!(bodies[0].range.end < bodies[1].range.start);
        }
        drain_retained_answers(&harness, &bodies).await;
        assert_retained_deliveries(&harness, &source, &bodies);
        if case == Case::Released {
            let mark = crate::services::tui_o::shadow::UnitKey {
                kind: UnitKind::Tool,
                native_key: "y:0#turn".into(),
                ..bodies[1].piece.0.clone()
            };
            assert!(
                harness.channel().ledger().excluded(&mark).is_some(),
                "new turn after the recorded cutoff"
            );
        }
        let prior = (harness.port.posts(), harness.port.edits());
        drain_retained_answers(&harness, &bodies).await;
        assert_retained_deliveries(&harness, &source, &bodies);
        assert_eq!((harness.port.posts(), harness.port.edits()), prior);
    }
}
