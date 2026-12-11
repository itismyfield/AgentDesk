use super::*;
use crate::config::TestRuntimeRootGuard;
use std::io::Write;

impl Snapshot {
    fn encode(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| e.to_string())
    }
}

fn key(id: u64, source: &Path, pre: bool) -> Value {
    json!({"identity":{"primary":id,"queued_generation":5,"sources":[{"message_id":id,"queued_generation":5}]},
        "attempt":{"nonce":format!("nonce{id}"),"provider":"codex", "target":{"host":"tmux","owner":"history-pane","root":"/tmp","execution_nonce":"spawn"},
            "source":if pre { json!({"kind":"pre_source","expected_session_id":"native","expected_transcript":source,"binding_watermark":"watermark"}) }
            else { json!({"kind":"existing","session_id":"native","transcript":source,"file":file_id(&std::fs::metadata(source).unwrap()),"offset":0}) }}})
}
fn input(key: &Value, frame: &str) -> Value {
    json!({"identity":key["identity"],"attempt":key["attempt"],"original":{"author_id":7},"payload":{"frame":frame}})
}
fn source(key: &Value, path: &Path) -> Source {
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
fn history_reads_passive_state_copy_at_runtime_root() {
    let root = TestRuntimeRootGuard::new();
    let runtime = root.path().join("runtime");
    let files = root.path().join("staging");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::create_dir_all(files.join("runtime")).unwrap();
    let frame = super::super::super::idle("ann", "7", "copied passive input");
    let mut passive = vec![json!({"state": "retained", "entry": {"class_hash": "other"}}); 6816];
    passive.last_mut().unwrap()["entry"]["class_hash"] = json!(super::super::hash(frame.trim()));
    std::fs::write(
        files.join("runtime/injected_frames.json"),
        json!({"version": 2, "passive": passive}).to_string(),
    )
    .unwrap();
    assert!(!super::super::known(&frame));
    let status = std::process::Command::new("python3")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "-c",
            "from pathlib import Path\nimport sys\nfrom scripts.dev_instance.state_copy import _install_runtime\nwith _install_runtime(*map(Path, sys.argv[1:])): pass",
        ])
        .arg(root.path())
        .arg(files)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(super::super::known(&frame));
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
    let rollback_reader::HistoryRead::ReadOnlyV2(old) = rollback_reader::inspect(&before).unwrap()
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
    let mut golden = serde_json::from_slice::<Value>(&before).unwrap();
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
    let disk: Value = serde_json::from_slice(&std::fs::read(&history.path).unwrap()).unwrap();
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
        println!(
            "DECODE_PEAK raw={} peak={peak} counts={counts:?}",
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
        live: snapshot.live[..2].to_vec(),
        planned: vec![],
        passive: snapshot.passive[..2].to_vec(),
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
        state.live[0].entry.offset += 1;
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
    let migration::Decoded::V2(read) = migration::decode(&written).unwrap() else {
        panic!("V3 snapshot")
    };
    assert_eq!(read.live[0].entry.offset, 2);
    let rows: Vec<String> = (read.passive.iter())
        .map(|p| serde_json::to_string(p).unwrap())
        .collect();
    let format = format!(
        "{{\"version\":{},\"live\":{},\"planned\":{},\"passive\":[{}]}}",
        read.version,
        serde_json::to_string(&read.live).unwrap(),
        serde_json::to_string(&read.planned).unwrap(),
        rows.join(",")
    );
    assert!(
        format == written,
        "the streamed file changed the byte format"
    );
    let rollback = super::super::compat::inspect(written.as_bytes()).unwrap();
    let super::super::compat::HistoryRead::ReadOnlyV2(rollback) = rollback else {
        panic!("the rollback reader refused the streamed file")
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
    let disk: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(disk["live"][0]["registration"]["key"], later, "{disk}");
    assert_eq!(
        disk["passive"][0]["registration"]["key"], f.ticket.key,
        "{disk}"
    );
    assert_eq!(native::boot_records(&path, "claude").unwrap().len(), 1);
}

#[test]
fn history_v2_next_write_drops_evidence_of_a_deleted_transcript() {
    let _root = TestRuntimeRootGuard::new();
    let (dir, kept, history) = setup();
    let gone = dir.path().join("deleted.jsonl");
    std::fs::write(&gone, "").unwrap();
    let (a, b) = (key(700, &gone, false), key(701, &kept, false));
    let (ia, ib) = (input(&a, "deleted frame"), input(&b, "kept frame"));
    history.prepare("history-test", &ia).unwrap();
    history.prepare("history-test", &ib).unwrap();
    history.project(&projection(None, &[ia, ib], &[])).unwrap();
    std::fs::remove_file(&gone).unwrap();
    let c = key(702, &kept, false);
    history
        .prepare("history-test", &input(&c, "next frame"))
        .unwrap();
    let disk: Value =
        serde_json::from_str(&std::fs::read_to_string(&history.path).unwrap()).unwrap();
    let nonces: Vec<_> = (disk["passive"].as_array().unwrap().iter())
        .map(|p| p["registration"]["key"]["attempt"]["nonce"].clone())
        .collect();
    assert_eq!(nonces, [json!("nonce701")], "{disk}");
    assert_eq!(disk["live"][0]["registration"]["key"], c);
}

#[path = "v2/s4_tests.rs"]
mod s4;
