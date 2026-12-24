use super::*;
use crate::config::TestRuntimeRootGuard;
use std::io::Write;

impl Snapshot {
    fn encode(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| e.to_string())
    }
}

pub(super) fn key(id: u64, source: &Path, pre: bool) -> Value {
    json!({"identity":{"primary":id,"queued_generation":5,"sources":[{"message_id":id,"queued_generation":5}]},
        "attempt":{"nonce":format!("nonce{id}"),"provider":"codex", "target":{"host":"tmux","owner":"history-pane","root":"/tmp","execution_nonce":"spawn"},
            "source":if pre { json!({"kind":"pre_source","expected_session_id":"native","expected_transcript":source,"binding_watermark":"watermark"}) }
            else { json!({"kind":"existing","session_id":"native","transcript":source,"file":file_id(&std::fs::metadata(source).unwrap()),"offset":0}) }}})
}
pub(super) fn input(key: &Value, frame: &str) -> Value {
    json!({"identity":key["identity"],"attempt":key["attempt"],"original":{"author_id":7},"payload":{"frame":frame}})
}
pub(super) fn source(key: &Value, path: &Path) -> Source {
    Source {
        target: key["attempt"]["target"].clone(),
        provider: "codex".into(),
        session_id: "native".into(),
        transcript: path.into(),
        file: file_id(&std::fs::metadata(path).unwrap()),
        offset: 0,
        binding_watermark: Some("watermark".into()),
    }
}
fn projection(head: Option<&Value>, retained: &[Value], terminal: &[Value]) -> Value {
    json!({"namespace":"history-test","head_injection":head,"retained_inputs":retained.iter().map(|input|json!({"input":input})).collect::<Vec<_>>(),
        "terminal_identities":terminal.iter().map(|key|json!({"identity":key["identity"]})).collect::<Vec<_>>()})
}
fn setup() -> (tempfile::TempDir, PathBuf, Registry) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("native.jsonl");
    std::fs::write(&source, "").unwrap();
    (root, source, Registry::runtime().unwrap())
}

#[test]
fn history_v2_same_body_retained_never_blocks_registration_or_claims_an_ambiguous_row() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let frame = super::super::super::idle("ann", "7", "same input");
    let a = key(100, &path, false);
    let b = key(200, &path, false);
    let ia = input(&a, &frame);
    let ib = input(&b, &frame);
    history.prepare("history-test", &ia).unwrap();
    history
        .project(&projection(None, std::slice::from_ref(&ia), &[]))
        .unwrap();
    history
        .prepare("history-test", &ib)
        .expect("retained identical frame cannot block B registration");
    for keys in [[&a, &b], [&b, &a]] {
        for key in keys {
            assert_eq!(
                history.receipt(
                    "history-test",
                    key,
                    (&path, 0, "codex", Some("ambiguous"), &frame)
                ),
                None,
                "ambiguous native row must remain unowned in both query orders"
            );
        }
    }
    let snapshot = history.json().unwrap();
    assert_eq!(snapshot["live"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["passive"].as_array().unwrap().len(), 1);
    assert!(super::super::known(&frame));
}

#[test]
fn history_v2_planned_binds_once_without_changing_the_full_attempt_key() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    std::fs::remove_file(&path).unwrap();
    let a = key(300, &path, true);
    let frame = "planned frame";
    history.prepare("history-test", &input(&a, frame)).unwrap();
    assert_eq!(
        history.json().unwrap()["planned"].as_array().unwrap().len(),
        1
    );
    let mut scope_entries = 0;
    with_attempt(&history, "history-test", &a, || {
        scope_entries += 1;
    })
    .unwrap();
    assert_eq!(
        scope_entries, 1,
        "planned custody enters bookkeeping scope before Source exists; scope is not an effect permit"
    );
    assert!(history.source("history-test", &a).is_err());
    std::fs::write(&path, "native source\n").unwrap();
    let pin = source(&a, &path);
    let mut wrong = pin.clone();
    wrong.target["execution_nonce"] = json!("other");
    assert!(
        history.bind("history-test", &a, &wrong).is_err(),
        "foreign source must never bind"
    );
    history.bind("history-test", &a, &pin).unwrap();
    history.bind("history-test", &a, &pin).unwrap();
    wrong = pin.clone();
    wrong.session_id = "foreign".into();
    assert!(
        history.bind("history-test", &a, &wrong).is_err(),
        "foreign source must never bind"
    );
    let s = history.json().unwrap();
    assert_eq!(
        s["live"][0]["registration"]["key"], a,
        "binding never mutates attempt identity"
    );
    assert!(s["planned"].as_array().unwrap().is_empty());
    assert!(
        history.source("other-namespace", &a).is_err(),
        "full receipt namespace must match"
    );
    let mut alias = a.clone();
    alias["identity"]["primary"] = json!(301);
    assert_eq!(
        history.receipt(
            "history-test",
            &alias,
            (&path, 0, "codex", Some("row"), frame)
        ),
        None
    );
    assert_eq!(
        history.receipt(
            "other-namespace",
            &a,
            (&path, 0, "codex", Some("row"), frame)
        ),
        None
    );
    assert_eq!(
        history.receipt("history-test", &a, (&path, 0, "codex", Some("row"), frame)),
        Some(true)
    );
    std::fs::rename(&path, path.with_extension("old")).unwrap();
    std::fs::write(&path, "replacement\n").unwrap();
    assert_eq!(
        history.receipt(
            "history-test",
            &a,
            (&path, 0, "codex", Some("other-row"), frame)
        ),
        None
    );
}

#[test]
fn history_v2_enqueue_evidence_survives_slot_return_and_blocks_late_command_misattribution() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let frame = "same Claude frame";
    let a = key(400, &path, false);
    let b = key(401, &path, false);
    let ia = input(&a, frame);
    history.prepare("history-test", &ia).unwrap();
    assert_eq!(
        history.receipt(
            "history-test",
            &a,
            (&path, 0, "enqueue", Some("enqueue-A"), frame)
        ),
        Some(true)
    );
    history
        .project(&projection(None, &[], std::slice::from_ref(&a)))
        .unwrap();
    history.prepare("history-test", &input(&b, frame)).unwrap();
    assert_eq!(
        history.receipt(
            "history-test",
            &b,
            (&path, 1, "command", Some("late-A"), frame)
        ),
        None,
        "late A command cannot confirm same-body B after A slot returned"
    );
    assert_eq!(
        history.receipt(
            "history-test",
            &a,
            (&path, 0, "enqueue", Some("enqueue-A"), frame)
        ),
        Some(true)
    );
}

#[test]
fn history_v2_five_thousand_registrations_return_slots_and_keep_old_recognition() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, mut history) = setup();
    // A reduced slot limit drives the same transaction and publication path past the boundary.
    const CAPACITY: usize = 32;
    history.capacity = CAPACITY;
    std::fs::write(
        &path,
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"native\",\"cwd\":\"/tmp\"}}\n",
    )
    .unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    // Probe the boundary and one registration further to catch a one-slot overrun.
    let capacity = CAPACITY as u64;
    let last = capacity + 1;
    let submits = [0, capacity - 1, capacity, last];
    // Batches divide CAPACITY, so registration CAPACITY + 1 needs every earlier slot returned.
    const BATCH: usize = 8;
    let mut pending = Vec::with_capacity(BATCH);
    let started = std::time::Instant::now();
    for id in 0..=last {
        let k = key(10_000 + id, &path, false);
        let frame = super::super::super::idle("ann", "7", &format!("prompt {id}"));
        history.prepare("history-test", &input(&k, &frame)).unwrap();
        if submits.contains(&id) {
            let offset = file.metadata().unwrap().len();
            writeln!(file, "{}", json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn", "item":{"type":"UserMessage","id":format!("row-{id}"),"content":[{"type":"input_text","text":frame}]}}})).unwrap();
            file.flush().unwrap();
            let nonce = k["attempt"]["nonce"].as_str().unwrap();
            assert_eq!(
                with_attempt(&history, "history-test", &k, || {
                    crate::services::codex_tui::busy_inject::submitted(&path, offset, nonce)
                })
                .unwrap(),
                Some(Some("turn".into()))
            );
        }
        pending.push(k);
        if pending.len() == BATCH || id == last {
            history.project(&projection(None, &[], &pending)).unwrap();
            pending.clear();
        }
        if matches!(id, 0 | 8 | 16) || id >= capacity {
            println!(
                "HISTORY_COST registered={} bytes={} elapsed_ms={}",
                id + 1,
                std::fs::metadata(&history.path).unwrap().len(),
                started.elapsed().as_millis()
            );
        }
    }
    let s = history.json().unwrap();
    assert_eq!(
        s["live"].as_array().unwrap().len(),
        0,
        "completed registrations return every live slot"
    );
    assert_eq!(s["passive"].as_array().unwrap().len(), CAPACITY + 2);
    let first = super::super::super::idle("ann", "7", "prompt 0");
    assert!(
        super::super::known(&first),
        "old frame recognition survives more registrations than the active capacity"
    );
    assert_eq!(
        history.receipt(
            "history-test",
            &key(10000, &path, false),
            (&path, 0, "codex", Some("row-0"), &first)
        ),
        Some(true)
    );
}

#[test]
fn history_v2_scope_validates_the_prepared_frame_and_is_removed_after_unwind() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let a = key(700, &path, false);
    let frame = "exact prepared body";
    history.prepare("history-test", &input(&a, frame)).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_attempt(&history, "history-test", &a, || {
            assert!(
                super::super::register(("codex", "history-pane", "nonce700", "7"), &path, 0, frame)
                    .is_ok()
            );
            assert!(
                super::super::register(("codex", "history-pane", "other", "7"), &path, 0, frame)
                    .is_err()
            );
            assert!(
                super::super::register(
                    ("codex", "history-pane", "nonce700", "7"),
                    &path,
                    0,
                    "other body"
                )
                .is_err()
            );
            panic!("scope unwind");
        })
    }));
    assert!(result.is_err());
    assert!(!scoped());
}

#[path = "rollback_reader_tests.rs"]
mod rollback_reader;

fn normalize(value: &mut Value) {
    match value {
        Value::Array(values) => {
            for value in values {
                normalize(value);
            }
        }
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if matches!(key.as_str(), "path" | "transcript" | "expected_transcript")
                    && value.is_string()
                {
                    *value = json!("/source/native.jsonl");
                } else if key == "file" {
                    *value = json!([11, 12]);
                } else {
                    normalize(value);
                }
            }
        }
        _ => {}
    }
}

#[test]
fn history_v2_actual_writer_golden_is_read_only_for_the_approved_rollback_reader() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let a = key(800, &path, false);
    let b = key(801, &path, true);
    let c = key(802, &path, false);
    let ia = input(&a, "retained frame");
    let ib = input(&b, "planned frame");
    let ic = input(&c, "live frame");
    history.prepare("history-test", &ia).unwrap();
    history
        .project(&projection(None, std::slice::from_ref(&ia), &[]))
        .unwrap();
    history.prepare("history-test", &ib).unwrap();
    history.prepare("history-test", &ic).unwrap();
    let before = std::fs::read(&history.path).unwrap();
    assert!(
        serde_json::from_slice::<Store>(&before).is_err(),
        "old V1 reader rejects real writer V2"
    );
    assert!(rollback_reader::inspect(&before).is_err());
    let logical = history.json().unwrap();
    let rollback_reader::HistoryRead::ReadOnlyV2(old) =
        rollback_reader::inspect(&serde_json::to_vec(&logical).unwrap()).unwrap()
    else {
        panic!("read-only V2")
    };
    assert_eq!((old.version, old.live.len(), old.passive.len()), (2, 1, 1));
    assert!(rollback_reader::read_legacy(&history.path).is_err());
    assert_eq!(
        std::fs::read(&history.path).unwrap(),
        before,
        "rollback reader preserves exact raw bytes"
    );
    let rollback_reader::HistoryRead::Legacy(old) =
        rollback_reader::inspect(b"{\"entries\":[]}").unwrap()
    else {
        panic!("V1 compatibility")
    };
    assert!(old.entries.is_empty());
    let mut golden = logical;
    normalize(&mut golden);
    let fixture = Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests/fixtures/input_owner/history-v2.json");
    if std::env::var_os("ADK_UPDATE_HISTORY_GOLDEN").is_some() {
        std::fs::write(
            &fixture,
            serde_json::to_string_pretty(&golden).unwrap() + "\n",
        )
        .unwrap();
        panic!("history golden regenerated; rerun without ADK_UPDATE_HISTORY_GOLDEN to compare");
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(fixture).unwrap()).unwrap(),
        golden,
        "actual V2 writer golden is pinned"
    );
}

#[test]
fn history_v2_passive_encoding_tracks_late_binding_receipts_and_settlement() {
    let _root = TestRuntimeRootGuard::new();
    let (_dir, path, history) = setup();
    let a = key(950, &path, true);
    let frame = "late bound frame";
    let input = input(&a, frame);
    history.prepare("history-test", &input).unwrap();
    history.project(&projection(None, &[input], &[])).unwrap();
    assert!(
        super::super::known(frame),
        "unbound retained PreSource keeps frame recognition"
    );
    history
        .bind("history-test", &a, &source(&a, &path))
        .unwrap();
    assert_eq!(
        history.receipt(
            "history-test",
            &a,
            (&path, 0, "codex", Some("late-row"), frame)
        ),
        Some(true)
    );
    with_attempt(&history, "history-test", &a, || {
        assert_eq!(super::super::receipt_row("nonce950", &path).as_deref(),Some("late-row"));
        assert!(matches!(super::super::observed_attempt("codex", "history-pane", &[frame.into()], Some("late-row")), ObservedAttempt::Known(id) if id=="nonce950"));
    }).unwrap();
    history
        .project(&projection(None, &[], std::slice::from_ref(&a)))
        .unwrap();
    let disk = Registry::at(history.path.clone()).json().unwrap();
    assert_eq!(
        disk,
        history.json().unwrap(),
        "cached encoding equals all current in-memory evidence"
    );
    assert_eq!(
        disk,
        Registry::at(history.path.clone()).json().unwrap(),
        "restart sees every late passive change"
    );
    assert_eq!(disk["passive"][0]["state"], "settled");
    assert_eq!(disk["passive"][0]["entry"]["events"][0]["row"], "late-row");
}

#[cfg(target_os = "linux")]
fn resident(key: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .unwrap();
    kib.trim()
        .trim_end_matches("kB")
        .trim()
        .parse::<u64>()
        .unwrap()
        * 1024
}

#[cfg(target_os = "linux")]
fn peak_start() -> u64 {
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    resident("VmRSS:")
}

#[cfg(target_os = "linux")]
fn v3_fixture(path: &Path) -> Snapshot {
    let row = |id: u64, pre: bool| {
        let key = key(id, path, pre);
        let text = super::super::super::idle("ann", "7", &format!("synthetic prompt {id}"));
        let frame = Frame::new("ann", &text);
        let source = source(&key, path);
        let key = Key::from(key);
        let mut entry = frame.bind(&key, &source);
        entry.events.push(Event {
            key: format!("event-{id}"),
            row: Some(format!("row-{id}")),
            kind: "receipt".into(),
        });
        let registration = Registration {
            namespace: "history-test".into(),
            key,
            frame,
            source: (!pre).then_some(source),
            native_settlement: None,
        };
        (registration, entry)
    };
    let mut snapshot = Snapshot {
        version: 3,
        ..Default::default()
    };
    for id in 0..8_000 {
        let (registration, entry) = row(id, id % 5 == 0);
        match id % 100 {
            0 => snapshot.planned.push(registration),
            1 => snapshot.live.push(Bound {
                entry,
                registration,
            }),
            _ => snapshot.passive.push(
                Passive {
                    registration: Some(registration),
                    entry: Some(entry),
                    state: if id % 3 == 0 { "retained" } else { "settled" }.into(),
                    retired_at: (id % 7 == 0).then_some(id),
                }
                .into(),
            ),
        }
    }
    snapshot
}

#[cfg(target_os = "linux")]
fn child_report(test: &str, var: &str, fixture: &Path, tag: &str) -> String {
    let test = module_path!().split_once("::").unwrap().1.to_owned() + "::" + test;
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env(var, fixture)
        .args([test.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = stdout
        .lines()
        .find_map(|l| Some(l.split_once(tag)?.1.to_owned()))
        .unwrap_or_else(|| panic!("{stdout}"));
    println!("{tag}{report}");
    report
}

#[cfg(target_os = "linux")]
fn reported(report: &str, field: &str) -> u64 {
    report
        .split(&format!("{field}="))
        .nth(1)
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// The V2 writer's snapshot is read without building the whole document as a value
/// tree. A child process decodes one synthetic V3 file and reports its peak resident growth.
#[cfg(target_os = "linux")]
#[test]
fn history_v2_snapshot_decode_peak_is_capped_and_reads_the_same_snapshot() {
    const CHILD: &str = "ADK_HISTORY_DECODE_PEAK_CHILD";
    if let Some(fixture) = std::env::var_os(CHILD) {
        let raw = std::fs::read_to_string(fixture).unwrap();
        let before = peak_start();
        let decoded = migration::decode(&raw).unwrap();
        let peak = resident("VmHWM:").saturating_sub(before);
        let migration::Decoded::V2(snapshot) = decoded else {
            panic!("V3 snapshot")
        };
        let counts = (
            snapshot.live.len(),
            snapshot.planned.len(),
            snapshot.passive.len(),
        );
        let mut key_nodes = std::collections::BTreeMap::new();
        for registration in collision::candidates(&snapshot).filter_map(|candidate| candidate.0) {
            let key = &registration.key;
            let kind = match key.expected() {
                Some(Expected::Existing { .. }) => "existing",
                Some(Expected::PreSource { .. }) => "pre_source",
                None => "unknown",
            };
            let (before, after) = key.json_node_counts();
            let totals = key_nodes.entry(kind).or_insert([0usize; 4]);
            totals[0] += 1;
            totals[1] += usize::from(after == 0);
            totals[2] += before;
            totals[3] += after;
        }
        println!(
            "DECODE_PEAK raw={} peak={peak} counts={counts:?} keys_total_typed_nodes_before_after={key_nodes:?}",
            raw.len()
        );
        assert_eq!(
            snapshot.encode().unwrap(),
            raw,
            "decoded evidence re-encodes unchanged"
        );
        return;
    }
    let _root = TestRuntimeRootGuard::new();
    let (dir, path, history) = setup();
    let snapshot = v3_fixture(&path);
    let raw = snapshot.encode().unwrap();
    let fixture = dir.path().join("history-v3.json");
    std::fs::write(&fixture, &raw).unwrap();
    let report = child_report(
        "history_v2_snapshot_decode_peak_is_capped_and_reads_the_same_snapshot",
        CHILD,
        &fixture,
        "DECODE_PEAK ",
    );
    assert!(report.contains("counts=(80, 80, 7840)"), "{report}");
    let peak = reported(&report, "peak");
    assert!(
        peak <= raw.len() as u64 * CAP_PERCENT / 100,
        "decode peak {peak} over {CAP_PERCENT}% of {} raw bytes",
        raw.len()
    );
    // Field order, spacing, an unknown field, and a record from before `planned` read the same.
    let small = Snapshot {
        version: 3,
        live: snapshot.live[..2].to_vec().into(),
        planned: vec![].into(),
        passive: snapshot.passive[..2].to_vec().into(),
    };
    let canonical = small.encode().unwrap();
    let mut reordered: serde_json::Map<String, Value> = serde_json::from_str(&canonical).unwrap();
    reordered.remove("planned");
    let reordered = json!({"passive": reordered["passive"], "future": {"x": [1]},
        "live": reordered["live"], "version": 3});
    let pretty = serde_json::to_string_pretty(&reordered).unwrap();
    let migration::Decoded::V2(read) = migration::decode(&pretty).unwrap() else {
        panic!("reordered V3")
    };
    assert_eq!(read.encode().unwrap(), canonical);
    let migration::Decoded::Legacy(store) = migration::decode(" { \"entries\" : [] } ").unwrap()
    else {
        panic!("V1 store")
    };
    assert!(store.entries.is_empty());
    let duplicate_version = r#"{"version":2,"version":3,"live":[],"passive":[]}"#;
    let migration::Decoded::V2(snapshot) = migration::decode(duplicate_version).unwrap() else {
        panic!("V3 snapshot with a repeated version")
    };
    assert_eq!(snapshot.version, 3);
    let duplicate_entries = r#"{"entries":[],"entries":[]}"#;
    let migration::Decoded::Legacy(store) = migration::decode(duplicate_entries).unwrap() else {
        panic!("V1 store with repeated entries")
    };
    assert!(store.entries.is_empty());
    // Refused envelopes leave the file exactly as found.
    std::fs::create_dir_all(history.path.parent().unwrap()).unwrap();
    for refused in [
        r#"{"version":3,"entries":[],"live":[],"passive":[]}"#,
        r#"{"version":null,"live":[],"passive":[]}"#,
        r#"{"version":4,"live":[],"passive":[]}"#,
        r#"{"version":2.0,"live":[],"passive":[]}"#,
    ] {
        assert!(migration::decode(refused).is_err(), "{refused}");
        std::fs::write(&history.path, refused).unwrap();
        let input = input(&key(9_000, &path, false), "refused frame");
        assert!(
            history.prepare("history-test", &input).is_err(),
            "{refused}"
        );
        assert_eq!(std::fs::read_to_string(&history.path).unwrap(), refused);
    }
}
/// Decode peak cap, as a percentage of the raw text: the value-tree decode measured 1036%, the typed
/// decode 625% (debug, glibc, WSL).
const CAP_PERCENT: u64 = 800;

#[cfg(target_os = "linux")]
#[test]
fn history_v2_round_trip_holds_one_snapshot_and_keeps_the_file_format() {
    const CHILD: &str = "ADK_HISTORY_ROUND_TRIP_CHILD";
    let bump = |state: &mut Snapshot| {
        state.live.item_mut(0).entry.offset += 1;
        Ok(())
    };
    if let Some(fixture) = std::env::var_os(CHILD) {
        let history = Registry::at(fixture.into());
        let before = peak_start();
        history.transaction(bump).unwrap();
        let round = resident("VmHWM:").saturating_sub(before);
        let held = peak_start();
        history.transaction(bump).unwrap();
        let write = resident("VmHWM:").saturating_sub(held);
        println!("ROUND_TRIP round={round} write={write} ");
        return;
    }
    let root = TestRuntimeRootGuard::new();
    let (_dir, path, _history) = setup();
    let raw = v3_fixture(&path).encode().unwrap();
    let fixture = root.path().join("runtime/history-v3.json");
    std::fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    std::fs::write(&fixture, &raw).unwrap();
    let report = child_report(
        "history_v2_round_trip_holds_one_snapshot_and_keeps_the_file_format",
        CHILD,
        &fixture,
        "ROUND_TRIP ",
    );
    let raw_len = raw.len() as u64;
    let (round, write) = (reported(&report, "round"), reported(&report, "write"));
    assert!(
        round <= raw_len * ROUND_CAP_PERCENT / 100,
        "read and write peak {round} over {ROUND_CAP_PERCENT}% of {raw_len} raw bytes"
    );
    assert!(
        write <= raw_len * WRITE_CAP_PERCENT / 100,
        "write peak {write} over {WRITE_CAP_PERCENT}% of {raw_len} raw bytes"
    );
    let written = std::fs::read_to_string(&fixture).unwrap();
    assert!(written.starts_with(journal::PREFIX));
    assert!(written.len() < raw.len() / 100);
    let read = Registry::at(fixture).json().unwrap();
    assert_eq!(read["version"], 3);
    assert_eq!(read["live"][0]["offset"], 2);
    let rollback = super::super::compat::inspect(&serde_json::to_vec(&read).unwrap()).unwrap();
    let super::super::compat::HistoryRead::ReadOnlyV2(rollback) = rollback else {
        panic!("the rollback reader refused the logical V3 export")
    };
    assert_eq!((rollback.live.len(), rollback.passive.len()), (80, 7840));
}
const ROUND_CAP_PERCENT: u64 = 975;
const WRITE_CAP_PERCENT: u64 = 25;

#[test]
fn history_v2_open_native_settlement_outlives_its_deleted_transcript() {
    let root = TestRuntimeRootGuard::new();
    let path = root.path().join("runtime/frames.json");
    let f = super::native_support::Fixture::at(path.clone(), 8471, true);
    f.history
        .project(&json!({"namespace":"native-fixture","head_injection":null,
            "retained_inputs":[{"input":f.input}],"terminal_identities":[]}))
        .unwrap();
    std::fs::remove_file(path.with_extension("jsonl")).unwrap();
    let (_dir, kept, _) = setup();
    let later = key(703, &kept, false);
    f.history
        .prepare("history-test", &input(&later, "later frame"))
        .unwrap();
    let disk = Registry::at(path.clone()).json().unwrap();
    assert_eq!(disk["live"][0]["registration"]["key"], later, "{disk}");
    assert_eq!(
        disk["passive"][0]["registration"]["key"],
        f.ticket.key.to_value(),
        "{disk}"
    );
    assert_eq!(native::boot_records(&path, "claude").unwrap().len(), 1);
}

#[test]
fn history_v2_next_write_preserves_evidence_of_a_deleted_transcript() {
    let _root = TestRuntimeRootGuard::new();
    let (dir, kept, history) = setup();
    let gone = dir.path().join("deleted.jsonl");
    std::fs::write(&gone, "").unwrap();
    let (a, b) = (key(700, &gone, false), key(701, &kept, false));
    let (settled, abandoned) = (key(704, &gone, false), key(705, &gone, false));
    let (ia, ib) = (input(&a, "deleted frame"), input(&b, "kept frame"));
    let settled_input = input(&settled, "settled frame");
    let abandoned_input = input(&abandoned, "abandoned frame");
    for submission in [&ia, &ib, &settled_input, &abandoned_input] {
        history.prepare("history-test", submission).unwrap();
    }
    let mut view = projection(None, &[ia, ib], std::slice::from_ref(&settled));
    view["refused_inputs"] = json!([{"input": abandoned_input}]);
    history.project(&view).unwrap();
    let read = || Registry::at(history.path.clone()).json().unwrap();
    let passive_states = |snapshot: &Value| {
        snapshot["passive"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["registration"]["key"]["attempt"]["nonce"].clone(),
                    entry["state"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let retained = [
        (json!("nonce700"), json!("retained")),
        (json!("nonce701"), json!("retained")),
        (json!("nonce704"), json!("settled")),
        (json!("nonce705"), json!("abandoned")),
    ];
    assert_eq!(passive_states(&read()), retained);

    std::fs::remove_file(&gone).unwrap();
    let c = key(702, &kept, false);
    history
        .prepare("history-test", &input(&c, "next frame"))
        .unwrap();
    let disk = read();
    assert_eq!(passive_states(&disk), retained, "{disk}");
    assert_eq!(disk["live"][0]["registration"]["key"], c);
}

#[path = "v2/s4_tests.rs"]
mod s4;

#[test]
fn history_v2_state_copy_preserves_passive_reads() -> Result<(), Box<dyn std::error::Error>> {
    let root = TestRuntimeRootGuard::new();
    let (stage, transcript, history) = setup();
    let runtime = stage.path().join("runtime");
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(root.path().join("runtime"))?;
    std::fs::create_dir(&runtime)?;
    let raw = runtime.join("injected_frames.json");
    let mut passive = Slots::default();
    for id in 1..=6816 {
        let planned = id % 4 == 0;
        let mut k = key(id, &transcript, planned);
        let provider = if id % 3 == 0 { "codex" } else { "claude" };
        let session = format!("private-session-{}", id % 5);
        k["attempt"]["provider"] = json!(provider);
        k["attempt"]["target"]["owner"] = json!(session);
        let mut src = source(&k, &transcript);
        src.provider = provider.into();
        let frame = Frame::new("private-author", &format!("private prompt {id}"));
        let k = Key::from(k);
        let mut entry = frame.bind(&k, &src);
        if id % 2 == 1 {
            entry.events.push(Event {
                key: format!("event-{id}"),
                row: Some(format!("row-{id}")),
                kind: "receipt".into(),
            });
        }
        if id % 3 == 0 {
            let receipt = (id%2==1).then(||json!({"row":format!("row-{id}"),"start":1,"prompt_hash":"hash","turn":"private-turn"}));
            entry.append = Some(serde_json::from_value(
                json!({"frame_bytes":423,"separator":false,
                "target_turn":"private-turn","message_id":id,"incarnation":{"nonce":"private-execution"},
                "admission":"admitted","receipt":receipt,"decision":null}),
            )?);
        }
        let registration = Registration {
            namespace: "private-space".into(),
            key: k,
            frame,
            source: (!planned).then_some(src),
            native_settlement: None,
        };
        passive.push(
            Passive {
                entry: (!planned).then_some(entry),
                registration: (id % 7 != 0 || planned).then_some(registration),
                state: if id % 11 == 0 { "settled" } else { "retained" }.into(),
                retired_at: None,
            }
            .into(),
        );
    }
    let snapshot = Snapshot {
        version: 2,
        passive,
        ..Default::default()
    };
    std::fs::write(&raw, snapshot.encode()?)?;
    let import = std::process::Command::new("python3")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(["-c","from tests.dev_instance_keeper_real import install_history_fixture; install_history_fixture()"])
        .arg(root.path()).arg(stage.path()).output()?;
    assert!(
        import.status.success(),
        "{}",
        String::from_utf8_lossy(&import.stderr)
    );
    let alias: Value = serde_json::from_slice(&import.stdout)?;
    let path = &history.path;
    let shape = |file: &Path| -> Result<_, String> {
        let store = reader::append_store(file)?.unwrap_or_default();
        let count = reader::unscoped_store(file)?
            .unwrap_or_default()
            .entries
            .len();
        let appends = store.entries.iter().filter_map(|e| e.append.as_ref());
        Ok((
            count,
            store.entries.len(),
            appends.clone().count(),
            appends.filter(|a| a.receipt_start().is_some()).count(),
            store.entries.iter().map(|e| e.events.len()).sum::<usize>(),
        ))
    };
    let notices = |file: &Path, session: &str| -> Result<_, String> {
        reader::notice_rows(file, session)?.ok_or_else(|| "no notices".into())
    };
    eprintln!(
        "source={:?} copy={:?} notices={}/{}",
        shape(&raw)?,
        shape(path)?,
        notices(&raw, "private-session-0")?.len(),
        notices(path, alias["sessions"][0].as_str().ok_or("session")?)?.len()
    );
    let expected = shape(&raw)?;
    assert_eq!(expected, (6816, 6816, 1704, 1136, 3408));
    assert_eq!(shape(path)?, expected);
    for i in 0..5 {
        let session = alias["sessions"][i].as_str().ok_or("session")?;
        assert_ne!(session, format!("private-session-{i}"));
        assert_eq!(
            notices(path, session)?,
            notices(&raw, &format!("private-session-{i}"))?
        );
    }
    let bytes = std::fs::read_to_string(path)?;
    assert!(!bytes.contains("private-") && !bytes.contains(&*transcript.to_string_lossy()));
    let copy: Snapshot = serde_json::from_str(&bytes)?;
    assert_eq!(copy.passive.len(), 6816);
    for (original, p) in snapshot.passive.iter().zip(copy.passive.iter()) {
        assert_eq!(p.state, original.state);
        assert_eq!(p.registration.is_some(), original.registration.is_some());
        assert_eq!(p.entry.is_some(), original.entry.is_some());
        if let (Some(old), Some(e)) = (&original.entry, &p.entry) {
            assert!(e.path.as_os_str().is_empty() && e.file == [0, 0]);
            assert_eq!(old.provider, e.provider);
            assert_eq!(
                old.events.iter().map(|v| &v.kind).collect::<Vec<_>>(),
                e.events.iter().map(|v| &v.kind).collect::<Vec<_>>()
            );
            assert_eq!(
                old.append.as_ref().map(|a| a.receipt_start().is_some()),
                e.append.as_ref().map(|a| a.receipt_start().is_some())
            );
        }
        if let Some(r) = &p.registration {
            assert!(r.native_settlement.is_none());
            assert_eq!(
                r.source.is_some(),
                original
                    .registration
                    .as_ref()
                    .is_some_and(|r| r.source.is_some())
            );
            if let Some(source) = &r.source {
                assert!(source.transcript.as_os_str().is_empty() && source.file == [0, 0]);
                assert_eq!(r.key.to_value()["attempt"]["source"]["transcript"], "");
                assert!(source.validate(&r.key).is_err());
            }
            if let Some(e) = &p.entry {
                assert_eq!(r.key.nonce(), Some(e.id.as_str()));
                assert_eq!(r.key.owner(), Some(e.session.as_str()));
            }
        }
    }
    for i in [0, 3, 6815] {
        let class = |p: &Passive| {
            p.entry
                .as_ref()
                .map(|e| e.class_hash.clone())
                .or_else(|| p.registration.as_ref().map(|r| r.frame.class_hash.clone()))
                .ok_or("missing frame")
        };
        let hash = class(&snapshot.passive[i])?;
        assert_eq!(reader::known(&raw, std::slice::from_ref(&hash)), Some(true));
        assert_eq!(reader::known(path, &[hash]), Some(true));
    }
    let e = copy.passive[2].entry.as_ref().ok_or("missing append")?;
    assert!(append::projection(&e.provider, &e.session, &e.id).is_none());
    assert_eq!(append::replay_start(&e.session, &e.path), None);
    for provider in ["codex", "claude"] {
        assert!(native::boot_records(path, provider)?.is_empty());
    }
    Ok(())
}

struct Fixture {
    _guard: TestRuntimeRootGuard,
    _root: tempfile::TempDir,
    transcript: PathBuf,
    registry: Registry,
    frame: String,
}

impl Fixture {
    fn new() -> Self {
        let guard = TestRuntimeRootGuard::new();
        let root = tempfile::tempdir().unwrap();
        let transcript = root.path().join("native.jsonl");
        std::fs::write(&transcript, "").unwrap();
        Self {
            _guard: guard,
            _root: root,
            transcript,
            registry: Registry::runtime().unwrap(),
            frame: crate::services::tui_input::human_frame::idle("ann", "7", "same body"),
        }
    }

    fn register(&self, primary: u64) -> Value {
        let key = json!({"identity":{"primary":primary,"queued_generation":1,
            "sources":[{"message_id":primary,"queued_generation":1}]},
            "attempt":{"nonce":format!("attempt-{primary}"),"provider":"claude",
                "target":{"host":"tmux","owner":"carried-pane","root":"/tmp","execution_nonce":"execution"},
                "source":{"kind":"existing","session_id":"native","transcript":self.transcript,
                    "file":file_id(&std::fs::metadata(&self.transcript).unwrap()),"offset":self.len()}}});
        self.registry
            .prepare(
                "channel",
                &json!({"identity":key["identity"],
            "attempt":key["attempt"],"original":{"author_id":7},"payload":{"frame":self.frame}}),
            )
            .unwrap();
        key
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.transcript).unwrap().len()
    }

    fn user(&self, uuid: &str) -> Value {
        json!({"type":"user","uuid":uuid,"sessionId":"native",
            "message":{"role":"user","content":self.frame}})
    }

    fn append(&self, record: &Value) -> (u64, u64) {
        let start = self.len();
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&self.transcript)
                .unwrap(),
            "{record}"
        )
        .unwrap();
        (start, self.len())
    }

    fn edit(&self, apply: impl FnOnce(&mut Value)) {
        let mut value = self.registry.json().unwrap();
        apply(&mut value);
        let snapshot: Snapshot = serde_json::from_value(value).unwrap();
        std::fs::write(path().unwrap(), serde_json::to_string(&snapshot).unwrap()).unwrap();
    }

    fn renumber(&self) {
        self.edit(|s| {
            let entry = &mut s["live"][0];
            let dev = entry["file"][0].as_u64().unwrap() ^ 1;
            entry["file"][0] = json!(dev);
            entry["registration"]["source"]["file"][0] = json!(dev);
            entry["registration"]["key"]["attempt"]["source"]["file"][0] = json!(dev);
        });
    }
}

#[test]
fn same_frame_rows_keep_their_owners_across_a_device_renumber() {
    use super::super::{RowOwner, discord_owner_attempt, row_owner};
    let f = Fixture::new();
    f.register(100);
    f.append(&f.user("actual-a"));
    f.renumber();
    f.register(200);
    f.append(&f.user("actual-b"));
    for (row, nonce) in [("actual-a", "attempt-100"), ("actual-b", "attempt-200")] {
        let owner = row_owner(
            "claude",
            "carried-pane",
            std::slice::from_ref(&f.frame),
            row,
        );
        assert_eq!(owner, RowOwner::User(nonce.into()));
        let ours = discord_owner_attempt("carried-pane", "native", &f.transcript, nonce);
        assert_eq!(ours, Ok(true), "{nonce}");
    }
}

fn journal_runtime() -> (TestRuntimeRootGuard, PathBuf) {
    let root = TestRuntimeRootGuard::new();
    let runtime = root.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    (root, runtime)
}

fn legacy_journal_entry(path: &Path, id: u64, session: &str) -> Entry {
    let key = key(id, path, false);
    let mut entry = Frame::new("7", "migrated receipt").bind(&Key::from(&key), &source(&key, path));
    entry.session = session.into();
    entry.events.push(Event {
        key: format!("codex:row-{id}"),
        row: Some(format!("row-{id}")),
        kind: "codex".into(),
    });
    entry
}

fn journal_extent(history: &Registry, shard: u8) -> (PathBuf, Value) {
    let manifest: Value = serde_json::from_slice(&std::fs::read(&history.path).unwrap()).unwrap();
    assert_eq!(manifest["version"], 4);
    let extent = manifest["partitions"][shard.to_string().as_str()].clone();
    let generation = uuid::Uuid::parse_str(extent["generation"].as_str().unwrap()).unwrap();
    let filename = format!("{shard:02x}-{}.jsonl", generation.simple());
    (history.path.with_extension("").join(filename), extent)
}

#[test]
fn first_successful_write_migrates_legacy_history_without_losing_any_receipt_bytes() {
    let (_root, dir) = journal_runtime();
    let transcript = dir.join("source.jsonl");
    std::fs::write(&transcript, "user\n").unwrap();
    let history = Registry::at(dir.join("injected_frames.json"));
    let original = vec![
        legacy_journal_entry(&transcript, 1006, "native-a"),
        legacy_journal_entry(&transcript, 1007, "native-b"),
    ];
    let expected: Vec<_> = original.iter().map(|entry| json!(entry)).collect();
    let raw = serde_json::to_vec(&Store { entries: original }).unwrap();
    std::fs::write(&history.path, &raw).unwrap();
    let first = reader::unscoped_store(&history.path).unwrap().unwrap();
    assert_eq!(
        first
            .entries
            .iter()
            .map(|entry| json!(entry))
            .collect::<Vec<_>>(),
        expected
    );
    let migrated = history.json().unwrap();
    assert_eq!(migrated["version"], 2);
    let rows = migrated["passive"].as_array().unwrap();
    assert_eq!(rows.len(), expected.len());
    for (row, expected) in rows.iter().zip(&expected) {
        assert_eq!(row["state"], "settled");
        assert_eq!(&row["entry"], expected);
    }
    assert_eq!(std::fs::read(&history.path).unwrap(), raw);
    assert!(!history.path.with_extension("lock").exists());
    assert!(!history.path.with_extension("").exists());
    assert_eq!(
        history
            .transaction::<()>(|state| {
                state.version = 3;
                Err("fixture write refused".into())
            })
            .unwrap_err(),
        "fixture write refused"
    );
    let lock_path = history.path.with_extension("lock");
    let writer = std::fs::File::options()
        .write(true)
        .open(&lock_path)
        .unwrap();
    let permissions = writer.metadata().unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    writer.set_permissions(readonly).unwrap();
    assert_eq!(history.json().unwrap(), migrated);
    history
        .inspect_cache(|_| {
            let reader = std::fs::File::open(&lock_path).unwrap();
            reader.try_lock_shared().unwrap();
            drop(reader);
            assert!(matches!(
                writer.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            Ok(())
        })
        .unwrap();
    writer.set_permissions(permissions).unwrap();
    drop(writer);
    assert_eq!(std::fs::read(&history.path).unwrap(), raw);
    assert!(!history.path.with_extension("").exists());
    history.transaction(|_| Ok(())).unwrap();
    let head = std::fs::read(&history.path).unwrap();
    assert!(head.starts_with(journal::PREFIX.as_bytes()));
    assert_eq!(
        serde_json::from_slice::<Value>(&head).unwrap()["sequence"],
        1
    );
    let restarted = Registry::at(history.path.clone());
    assert_eq!(restarted.json().unwrap(), migrated);
    assert_eq!(std::fs::read(&history.path).unwrap(), head);
}

#[test]
fn steady_frame_commit_appends_one_record_and_leaves_the_other_partition_untouched() {
    let (_root, dir) = journal_runtime();
    let transcript = dir.join("source.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let history = Registry::at(dir.join("injected_frames.json"));
    let target = legacy_journal_entry(&transcript, 1010, "native");
    let target_shard = journal::entry_shard(&target);
    let peer = (0..256)
        .map(|id| legacy_journal_entry(&transcript, 1011, &format!("peer-{id}")))
        .find(|entry| journal::entry_shard(entry) != target_shard)
        .unwrap();
    let peer_shard = journal::entry_shard(&peer);
    std::fs::write(
        &history.path,
        serde_json::to_vec(&Store {
            entries: vec![target, peer],
        })
        .unwrap(),
    )
    .unwrap();
    history.transaction(|_| Ok(())).unwrap();
    let (target, target_extent) = journal_extent(&history, target_shard);
    let (peer, peer_extent) = journal_extent(&history, peer_shard);
    let peer_file = std::fs::File::options().write(true).open(&peer).unwrap();
    peer_file
        .set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000),
        )
        .unwrap();
    let peer_time = peer.metadata().unwrap().modified().unwrap();
    let peer_bytes = std::fs::read(&peer).unwrap();
    let target_bytes = std::fs::read(&target).unwrap();

    let submission = key(1012, &transcript, false);
    history
        .prepare("history-test", &input(&submission, "new input"))
        .unwrap();

    let (target_after, after_extent) = journal_extent(&history, target_shard);
    assert_eq!(target, target_after);
    let after = std::fs::read(&target_after).unwrap();
    let line = after.strip_prefix(target_bytes.as_slice()).unwrap();
    assert!(!line.is_empty() && line.ends_with(b"\n"));
    assert_eq!(line.iter().filter(|&&byte| byte == b'\n').count(), 1);
    assert_eq!(after.len() as u64, after_extent["bytes"].as_u64().unwrap());
    assert_eq!(
        target_extent["records"].as_u64().unwrap() + 1,
        after_extent["records"].as_u64().unwrap()
    );
    assert_eq!(
        journal_extent(&history, peer_shard),
        (peer.clone(), peer_extent)
    );
    assert_eq!(std::fs::read(&peer).unwrap(), peer_bytes);
    assert_eq!(peer.metadata().unwrap().modified().unwrap(), peer_time);
    assert!(Registry::at(history.path.clone()).registered(
        "history-test",
        &Key::from(&submission),
        &transcript,
        "new input"
    ));
}

#[test]
fn restart_ignores_truncated_uncommitted_tail_and_preserves_committed_frame_receipts() {
    let (_root, dir) = journal_runtime();
    let transcript = dir.join("source.jsonl");
    std::fs::write(&transcript, "").unwrap();
    let history = Registry::at(dir.join("injected_frames.json"));
    let legacy = legacy_journal_entry(&transcript, 1020, "native");
    let shard = journal::entry_shard(&legacy);
    std::fs::write(
        &history.path,
        serde_json::to_vec(&Store {
            entries: vec![legacy],
        })
        .unwrap(),
    )
    .unwrap();
    history.transaction(|_| Ok(())).unwrap();
    let received = history.json().unwrap();
    let (part, before) = journal_extent(&history, shard);
    let prefix = std::fs::read(&part).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&part)
        .unwrap();
    file.write_all(b"[\"truncated").unwrap();
    file.sync_all().unwrap();
    drop(file);

    let restarted = Registry::at(history.path.clone());
    assert_eq!(restarted.json().unwrap(), received);
    assert_eq!(journal_extent(&restarted, shard).1, before);
    restarted
        .prepare(
            "history-test",
            &input(&key(1021, &transcript, false), "after crash"),
        )
        .unwrap();
    let (part, after) = journal_extent(&restarted, shard);
    let new_bytes = std::fs::read(&part).unwrap();
    assert!(
        !new_bytes
            .windows(b"truncated".len())
            .any(|bytes| bytes == b"truncated")
    );
    assert!(new_bytes.starts_with(&prefix));
    assert_eq!(new_bytes.len() as u64, after["bytes"].as_u64().unwrap());
    assert_eq!(
        Registry::at(history.path.clone()).json().unwrap()["passive"],
        received["passive"]
    );
    let dir = part.parent().unwrap();
    let orphan = dir.join(format!(
        "{shard:02x}-{}.jsonl.staged",
        uuid::Uuid::new_v4().simple()
    ));
    let outside = dir.join("do-not-delete.jsonl");
    std::fs::write(&orphan, "incomplete candidate").unwrap();
    std::fs::write(&outside, "not a journal generation").unwrap();
    Registry::at(history.path.clone())
        .transaction(|_| Ok(()))
        .unwrap();
    assert!(!orphan.try_exists().unwrap());
    assert!(outside.is_file() && part.is_file());

    let file = std::fs::File::options().write(true).open(&part).unwrap();
    file.set_len(new_bytes.len() as u64 - 1).unwrap();
    assert!(
        Registry::at(history.path.clone())
            .json()
            .unwrap_err()
            .contains("committed prefix")
    );
}

#[test]
fn compaction_removes_only_proven_expired_rows_and_keeps_live_and_unknown_receipts() {
    use std::time::{Duration, SystemTime};

    let (_root, dir) = journal_runtime();
    let history = Registry::at(dir.join("injected_frames.json"));
    let paths = ["expired", "recent", "missing", "active"].map(|name| {
        let path = dir.join(name);
        std::fs::write(&path, name).unwrap();
        path
    });
    let entries: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(id, path)| legacy_journal_entry(path, 1030 + id as u64, "native"))
        .collect();
    let shard = journal::entry_shard(&entries[0]);
    std::fs::write(
        &history.path,
        serde_json::to_vec(&Store { entries }).unwrap(),
    )
    .unwrap();
    let original = history.json().unwrap();
    history
        .prepare(
            "history-test",
            &input(&key(1040, &paths[3], false), "live input"),
        )
        .unwrap();
    let (retired, before) = journal_extent(&history, shard);
    let now = SystemTime::now();
    for (at, days) in [(0, 8), (1, 6), (3, 8)] {
        std::fs::File::options()
            .write(true)
            .open(&paths[at])
            .unwrap()
            .set_modified(now - Duration::from_secs(days * 86400))
            .unwrap();
    }
    std::fs::remove_file(&paths[2]).unwrap();
    history
        .transaction(|state| {
            assert_eq!(state.prune_retired(now), 1);
            Ok(())
        })
        .unwrap();
    let (current, after) = journal_extent(&history, shard);
    assert_ne!(current, retired);
    assert_ne!(after["generation"], before["generation"]);
    assert!(!retired.try_exists().unwrap());
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "expired");
    let reopened = Registry::at(history.path.clone());
    let restarted = reopened.json().unwrap();
    assert_eq!(restarted["live"].as_array().unwrap().len(), 1);
    let mut expected = original["passive"].as_array().unwrap()[1..].to_vec();
    expected[1]["retired_at"] = json!(
        now.duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );
    assert_eq!(restarted["passive"], json!(expected));
    reopened
        .transaction(|state| {
            let cutoff = now + retention::RETENTION;
            state.prune_retired(cutoff);
            assert_eq!(json!(state.passive), json!(&expected[1..]));
            state.prune_retired(cutoff + Duration::from_secs(1));
            Ok(())
        })
        .unwrap();
    let after = Registry::at(history.path).json().unwrap();
    assert_eq!(after["passive"], json!(&expected[2..]));
    assert_eq!(after["live"], restarted["live"]);
}
