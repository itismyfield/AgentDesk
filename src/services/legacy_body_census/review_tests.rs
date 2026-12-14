use super::*;
use crate::test_support::wait::{WAIT_CAP, await_within, recv_within};
use std::path::Path;

// ACK confirms durability; the collector also needs the writer to release its file lock.
async fn collector_gate(root: &Path) -> std::fs::File {
    let path = root.join("legacy_body_census/writer.lock");
    await_within(
        tokio::task::spawn_blocking(move || {
            let gate = std::fs::File::open(path).unwrap();
            gate.lock_shared().unwrap();
            gate
        }),
        WAIT_CAP,
    )
    .await
    .unwrap()
}

fn records(root: &Path, boot: &Boot) -> Vec<Value> {
    std::fs::read_to_string(
        root.join("legacy_body_census")
            .join(format!("{}.jsonl", boot.id)),
    )
    .unwrap()
    .lines()
    .map(|line| serde_json::from_str(line).unwrap())
    .collect()
}

fn head(root: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(root.join("legacy_body_census/HEAD")).unwrap()).unwrap()
}

#[test]
fn directory_sync_failure_returns_the_existing_file() {
    let root = tempfile::tempdir().unwrap();
    let boot = boot();
    let state = Arc::new(Mutex::new(State::new_for_test(
        &boot,
        Some("test-node".into()),
    )));
    let result =
        prepare_with_sync_for_test(root.path(), &boot, Some("doctor".into()), &state, |_| {
            Err(std::io::Error::other("fixture directory sync failed"))
        });
    assert!(
        result.is_ok(),
        "a created journal must retain its file handle after sync failure"
    );
}

#[tokio::test]
async fn historical_invalid_is_not_republished_across_three_boots() {
    let root = tempfile::tempdir().unwrap();
    let a = boot();
    let first = open(root.path(), &a).await;
    assert!(
        first
            .append(json!({"kind":"observation_invalid","reasons":["WRITE_TIMEOUT"]}))
            .await
    );
    let b = boot();
    let second = open(root.path(), &b).await;
    assert_eq!(second.snapshot()["journal_invalid"], false);
    assert!(header(root.path(), &b)["history_problems"].as_array().unwrap().iter()
        .any(|problem| problem["boot_id"] == a.id && problem["reason"] == "HISTORY_INVALIDATED"));
    assert!(
        !records(root.path(), &b)
            .iter()
            .any(|record| record["kind"] == "observation_invalid")
    );
    let c = boot();
    let _third = open(root.path(), &c).await;
    assert!(
        !header(root.path(), &c)["history_problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["boot_id"] == b.id)
    );
}

#[test]
fn a_missing_verified_manifest_row_cannot_certify_coverage() {
    let mut data: Value =
        serde_json::from_str(include_str!("../../../scripts/tui_o_body_probes.json")).unwrap();
    for row in data["probes"].as_array_mut().unwrap() {
        row["status"] = json!("VERIFIED");
    }
    for row in data["claim_probes"].as_array_mut().unwrap() {
        row["status"] = json!("VERIFIED");
    }
    assert_eq!(inspect_for_test(&data.to_string())["coverage"], false);
    assert_eq!(
        inspect_for_test(&data.to_string())["instrumentation_complete"],
        true
    );
    data["probes"].as_array_mut().unwrap().pop();
    let inspected = inspect_for_test(&data.to_string());
    assert_eq!(inspected["coverage"], false);
    assert_eq!(inspected["error"], "manifest_invalid");
}

#[test]
fn transport_manifest_requires_complete_verified_rows() {
    let mut data: Value =
        serde_json::from_str(include_str!("../../../scripts/tui_o_body_probes.json")).unwrap();
    for row in data["probes"].as_array_mut().unwrap() {
        row["status"] = json!("VERIFIED");
    }
    for row in data["claim_probes"].as_array_mut().unwrap() {
        row["status"] = json!("VERIFIED");
    }
    for case in ["pending", "verified", "missing", "incomplete"] {
        let mut current = data.clone();
        for row in current["transport_probes"].as_array_mut().unwrap() {
            row["status"] = json!(if case == "pending" {
                "PENDING_0a3"
            } else {
                "VERIFIED"
            });
        }
        if case == "missing" {
            current.as_object_mut().unwrap().remove("transport_probes");
        }
        if case == "incomplete" {
            current["transport_probes"].as_array_mut().unwrap().pop();
        }
        let observed = inspect_for_test(&current.to_string());
        assert_eq!(observed["coverage"], false, "{case}");
        assert_eq!(
            observed["instrumentation_complete"],
            case == "verified",
            "{case}"
        );
        assert_eq!(
            observed["error"].is_string(),
            matches!(case, "missing" | "incomplete"),
            "{case}"
        );
        if case == "pending" {
            assert_eq!(
                observed["pending"],
                data["transport_probes"].as_array().unwrap().len()
            );
        }
    }
}

#[tokio::test]
async fn head_is_the_only_predecessor_authority_even_when_wall_time_moves_backwards() {
    let root = tempfile::tempdir().unwrap();
    let a = boot();
    let _first = open(root.path(), &a).await;
    assert_eq!(head(root.path())["boot_id"], a.id);
    let orphan = boot();
    let mut unwitnessed = header(root.path(), &a);
    unwitnessed["boot_id"] = json!(orphan.id);
    unwitnessed["started_at_ms"] = json!(a.started_at_ms + 10_000);
    let orphan_path = root
        .path()
        .join("legacy_body_census")
        .join(format!("{}.jsonl", orphan.id));
    std::fs::write(&orphan_path, format!("{unwitnessed}\n")).unwrap();
    std::fs::write(
        root.path().join("legacy_body_census/unrelated.jsonl"),
        "damaged",
    )
    .unwrap();
    let mut c = boot();
    c.started_at_ms = a.started_at_ms - 10;
    let current = open(root.path(), &c).await;
    assert_eq!(header(root.path(), &c)["predecessor_boot_id"], a.id);
    assert_eq!(current.snapshot()["journal_invalid"], false);
    assert_eq!(head(root.path())["boot_id"], c.id);
    assert!(orphan_path.exists());
}

#[tokio::test]
async fn a_missing_or_damaged_head_never_creates_a_normal_root() {
    for malformed in [
        None,
        Some("{"),
        Some("{\"boot_id\":\"../../outside\",\"header_digest\":\"wrong\"}"),
    ] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("legacy_body_census")).unwrap();
        if let Some(raw) = malformed {
            std::fs::write(root.path().join("legacy_body_census/HEAD"), raw).unwrap();
        }
        let id = boot();
        let current = open(root.path(), &id).await;
        let written = header(root.path(), &id);
        assert_eq!(current.snapshot()["status"], "INCONCLUSIVE");
        assert!(
            current.snapshot()["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("PREDECESSOR_UNKNOWN"))
        );
        assert_eq!(written["root_reason"], "PREDECESSOR_UNKNOWN");
        assert_eq!(
            written["coverage_start"],
            json!({"boot_id":id.id,"started_at_ms":id.started_at_ms})
        );
        assert!(written["predecessor_boot_id"].is_null());
    }
}

#[tokio::test]
async fn concurrent_boots_follow_head_publication_order_without_losing_a_boot() {
    let root = tempfile::tempdir().unwrap();
    let a = boot();
    let _first = open(root.path(), &a).await;
    let mut b = boot();
    b.started_at_ms = a.started_at_ms - 10;
    let mut c = boot();
    c.started_at_ms = a.started_at_ms + 10;
    let (_b, _c) = tokio::join!(open(root.path(), &b), open(root.path(), &c));
    let current = head(root.path());
    let (last, before) = if current["boot_id"] == b.id {
        (&b, &c)
    } else {
        assert_eq!(current["boot_id"], c.id);
        (&c, &b)
    };
    assert_eq!(header(root.path(), last)["predecessor_boot_id"], before.id);
    assert_eq!(header(root.path(), before)["predecessor_boot_id"], a.id);
    use sha2::{Digest, Sha256};
    let line = serde_json::to_vec(&header(root.path(), last)).unwrap();
    let mut encoded = line;
    encoded.push(b'\n');
    assert_eq!(
        current["header_digest"],
        hex::encode(Sha256::digest(&encoded))
    );
}

#[tokio::test]
async fn own_invalid_reasons_are_persisted_once_until_a_new_reason_arrives() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let current = open(root.path(), &id).await;
    invalidate_for_test(current.state_for_test(), "WRITE_TIMEOUT");
    assert!(current.append(json!({"kind":"checkpoint"})).await);
    assert!(current.append(json!({"kind":"checkpoint"})).await);
    assert_eq!(
        records(root.path(), &id)
            .iter()
            .filter(|r| r["kind"] == "observation_invalid")
            .count(),
        1
    );
    invalidate_for_test(current.state_for_test(), "WRITE_FAILED");
    assert!(current.append(json!({"kind":"checkpoint"})).await);
    assert_eq!(
        records(root.path(), &id)
            .iter()
            .filter(|r| r["kind"] == "observation_invalid")
            .count(),
        2
    );
}

#[tokio::test]
async fn a_foreign_host_header_cannot_become_the_predecessor() {
    use sha2::{Digest, Sha256};
    let root = tempfile::tempdir().unwrap();
    let a = boot();
    let _first = open(root.path(), &a).await;
    let mut altered = records(root.path(), &a);
    altered[0]["host"] = json!("other-node");
    let raw = altered
        .iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    std::fs::write(
        root.path()
            .join("legacy_body_census")
            .join(format!("{}.jsonl", a.id)),
        raw,
    )
    .unwrap();
    let pointer = json!({"boot_id":a.id,"header_digest":hex::encode(Sha256::digest(format!("{}\n", altered[0]).as_bytes()))});
    std::fs::write(
        root.path().join("legacy_body_census/HEAD"),
        pointer.to_string(),
    )
    .unwrap();
    let b = boot();
    let current = open(root.path(), &b).await;
    assert!(header(root.path(), &b)["predecessor_boot_id"].is_null());
    assert!(
        current.snapshot()["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("HISTORY_HOST_OR_ROLE_MISMATCH"))
    );
    assert_eq!(
        header(root.path(), &b)["root_reason"],
        "PREDECESSOR_UNKNOWN"
    );
}

#[tokio::test]
async fn head_digest_mismatch_does_not_reset_coverage_to_a_fresh_root() {
    let root = tempfile::tempdir().unwrap();
    let a = boot();
    let _first = open(root.path(), &a).await;
    let mut pointer = head(root.path());
    pointer["header_digest"] = json!("0".repeat(64));
    std::fs::write(
        root.path().join("legacy_body_census/HEAD"),
        pointer.to_string(),
    )
    .unwrap();
    let b = boot();
    let current = open(root.path(), &b).await;
    assert_eq!(current.snapshot()["status"], "INCONCLUSIVE");
    assert!(
        current.snapshot()["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("HISTORY_HEADER_DIGEST_MISMATCH"))
    );
    assert_eq!(
        header(root.path(), &b)["root_reason"],
        "PREDECESSOR_UNKNOWN"
    );
    assert_eq!(
        header(root.path(), &b)["coverage_start"],
        json!({"boot_id":b.id,"started_at_ms":b.started_at_ms})
    );
}

#[tokio::test]
async fn a_failed_head_publish_keeps_the_boot_and_its_own_invalid_record() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("legacy_body_census/HEAD")).unwrap();
    let id = boot();
    let current = open(root.path(), &id).await;
    assert_eq!(current.snapshot()["journal_ready"], false);
    assert_eq!(current.snapshot()["journal_invalid"], true);
    assert!(records(root.path(), &id).iter().any(|row| {
        row["kind"] == "observation_invalid"
            && row["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("HEAD_WRITE_FAILED"))
    }));
}

#[tokio::test]
async fn a_directory_sync_failure_is_written_to_the_created_journal() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let current = Journal::spawn_for_test(
        Some(root.path().into()),
        id.clone(),
        Some("doctor".into()),
        Some("test-node".into()),
        Some(|_| Err(std::io::Error::other("fixture sync failed"))),
        None,
    );
    assert!(current.append(json!({"kind":"boot_ready"})).await);
    assert_eq!(current.snapshot()["journal_invalid"], true);
    assert!(records(root.path(), &id).iter().any(|row| {
        row["kind"] == "observation_invalid"
            && row["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("DIRECTORY_SYNC_FAILED"))
    }));
}

#[test]
fn a_record_is_encoded_before_one_write_all() {
    #[derive(Default)]
    struct Counting {
        bytes: Vec<u8>,
        writes: usize,
    }
    impl std::io::Write for Counting {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Counting::default();
    append_line_for_test(&mut output, &json!({"kind":"checkpoint","value":"a\nb"})).unwrap();
    assert_eq!(output.writes, 1);
    assert_eq!(output.bytes.last(), Some(&b'\n'));
    assert_eq!(
        serde_json::from_slice::<Value>(&output.bytes).unwrap()["value"],
        "a\nb"
    );
}

#[tokio::test]
async fn header_schema_and_manifest_error_are_explicit() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let _current = open(root.path(), &id).await;
    let written = header(root.path(), &id);
    assert_eq!(written["observation_policy_version"], 1);
    assert_eq!(written["host"], "test-node");
    assert_eq!(written["process_role"], "server");
    assert!(written.get("manifest_error").is_some());
    assert!(written["manifest_error"].is_null());
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_head_is_replaced_without_reading_its_target() {
    let root = tempfile::tempdir().unwrap();
    let external = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(external.path(), "not evidence").unwrap();
    std::fs::create_dir(root.path().join("legacy_body_census")).unwrap();
    std::os::unix::fs::symlink(external.path(), root.path().join("legacy_body_census/HEAD"))
        .unwrap();
    let id = boot();
    let current = open(root.path(), &id).await;
    assert_eq!(current.snapshot()["status"], "INCONCLUSIVE");
    assert_eq!(
        header(root.path(), &id)["root_reason"],
        "PREDECESSOR_UNKNOWN"
    );
    assert_eq!(
        std::fs::read_to_string(external.path()).unwrap(),
        "not evidence"
    );
    assert_eq!(head(root.path())["boot_id"], id.id);
}

struct SyncBlock {
    path: PathBuf,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<Barrier>,
}
static SYNC_BLOCK: Mutex<Option<SyncBlock>> = Mutex::new(None);

fn held_sync(path: &Path) -> std::io::Result<()> {
    let barrier = SYNC_BLOCK
        .lock()
        .unwrap()
        .as_ref()
        .filter(|block| block.path == path)
        .map(|block| (block.entered.clone(), block.release.clone()));
    if let Some((entered, release)) = barrier {
        entered.notify_one();
        release.wait();
    }
    crate::services::discord::runtime_store::fsync_parent_dir(path)
}

#[tokio::test]
async fn head_publication_holds_the_boot_lock() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(Barrier::new(2));
    *SYNC_BLOCK.lock().unwrap() = Some(SyncBlock {
        path: root
            .path()
            .join("legacy_body_census")
            .join(format!("{}.jsonl", id.id)),
        entered: entered.clone(),
        release: release.clone(),
    });
    let current = Journal::spawn_for_test(
        Some(root.path().into()),
        id,
        Some("doctor".into()),
        Some("test-node".into()),
        Some(held_sync),
        None,
    );
    current.try_append_for_test(json!({"kind":"boot_ready"}));
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("writer reached header sync");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.path().join("legacy_body_census/writer.lock"))
        .unwrap();
    let unavailable = lock.try_lock().is_err();
    drop(lock);
    release.wait();
    *SYNC_BLOCK.lock().unwrap() = None;
    assert!(current.append(json!({"kind":"boot_ready"})).await);
    assert!(
        unavailable,
        "HEAD publication ran without its cross-process boot lock"
    );
    assert_eq!(current.snapshot()["journal_ready"], true);
}

#[test]
fn claim_manifest_requires_complete_verified_rows() {
    let mut data: Value =
        serde_json::from_str(include_str!("../../../scripts/tui_o_body_probes.json")).unwrap();
    for family in ["probes", "transport_probes"] {
        for row in data[family].as_array_mut().unwrap() {
            row["status"] = json!("VERIFIED");
        }
    }
    for case in [
        "pending",
        "verified",
        "missing",
        "incomplete",
        "duplicate",
        "unknown",
        "extra_gate_field",
        "extra_adoption_field",
        "extra_site_field",
    ] {
        let mut current = data.clone();
        for row in current["claim_probes"].as_array_mut().unwrap() {
            row["status"] = json!(if case == "pending" {
                "PENDING_0a2"
            } else {
                "VERIFIED"
            });
        }
        match case {
            "missing" => {
                current.as_object_mut().unwrap().remove("claim_probes");
            }
            "incomplete" => {
                current["claim_probes"].as_array_mut().unwrap().pop();
            }
            "duplicate" => {
                current["claim_probes"][1] = current["claim_probes"][0].clone();
            }
            "unknown" => {
                current["claim_probes"][0]["status"] = json!("UNRECOGNIZED");
            }
            "extra_gate_field" | "extra_adoption_field" | "extra_site_field" => {
                let index = match case {
                    "extra_gate_field" => 0,
                    "extra_adoption_field" => 1,
                    _ => 2,
                };
                current["claim_probes"][index]["unexpected"] = json!("unreviewed");
            }
            _ => {}
        }
        let result = inspect_for_test(&current.to_string());
        assert_eq!(result["coverage"], false, "{case}");
        assert_eq!(
            result["instrumentation_complete"],
            case == "verified",
            "{case}"
        );
        assert_eq!(
            result["error"].is_string(),
            !matches!(case, "pending" | "verified"),
            "{case}"
        );
        if case == "pending" {
            assert_eq!(result["pending"], 3);
        }
        if case.starts_with("extra_") {
            assert_eq!(result["error"], "manifest_invalid", "{case}");
        }
    }
}

#[tokio::test]
async fn a_durable_cut_requires_its_boot_and_a_live_owner_or_final_drain() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let current = open(root.path(), &id).await;
    assert!(current.append(json!({"kind":"checkpoint"})).await);
    let shared = current.state_for_test().clone();
    {
        let state = shared.lock().unwrap();
        for candidate in ["PASS", "FAIL"] {
            assert_eq!(
                state
                    .window_for_test()
                    .verdict_for_test(Some(&id.id), candidate),
                candidate
            );
            assert_eq!(
                state.window_for_test().verdict_for_test(None, candidate),
                "INCONCLUSIVE"
            );
            assert_eq!(
                state
                    .window_for_test()
                    .verdict_for_test(Some("other-boot"), candidate),
                "INCONCLUSIVE"
            );
        }
    }
    drop(current);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !shared.lock().unwrap().window_for_test().closed_for_test() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let rows = records(root.path(), &id);
    for case in [
        "valid",
        "foreign_boot",
        "wrong_cut",
        "later_record",
        "missing_drain",
    ] {
        let mut altered = rows.clone();
        match case {
            "foreign_boot" => {
                for row in altered.iter_mut().filter(|r| r["kind"] == "drain") {
                    row["boot_id"] = json!(uuid::Uuid::new_v4().to_string());
                }
            }
            "wrong_cut" => altered.last_mut().unwrap()["cut"] = json!(900),
            "later_record" => altered.push(json!({"kind":"checkpoint"})),
            "missing_drain" => altered.retain(|r| r["kind"] != "drain"),
            _ => {}
        }
        let mut window = crate::services::legacy_body_census::Window::new_for_test(id.id.clone());
        for row in altered.iter().skip(1) {
            window.observe_for_test(row);
        }
        for candidate in ["PASS", "FAIL"] {
            assert_eq!(
                window.verdict_for_test(None, candidate),
                if case == "valid" {
                    candidate
                } else {
                    "INCONCLUSIVE"
                },
                "{case}"
            );
        }
    }
    let next = open(root.path(), &boot()).await;
    assert_eq!(next.snapshot()["predecessor_window"]["status"], "COMPLETE");
    assert_eq!(next.snapshot()["predecessor_window"]["boot_id"], id.id);
}

#[tokio::test]
async fn a_new_enqueue_cannot_reuse_the_previous_drain() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let armed = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let current = Journal::spawn_for_test(
        Some(root.path().into()),
        id.clone(),
        Some("doctor-123-456".into()),
        Some("test-node".into()),
        None,
        Some({
            let armed = armed.clone();
            let release_rx = Mutex::new(release_rx);
            Arc::new(move || {
                if armed.swap(false, Ordering::SeqCst) {
                    entered_tx.send(()).unwrap();
                    recv_within(&release_rx.lock().unwrap(), WAIT_CAP);
                }
            })
        }),
    );
    assert!(current.append(json!({"kind":"boot_ready"})).await);
    let initial_gate = collector_gate(root.path()).await;
    let mut collector = Collector::default();
    let before = collector.collect_for_test(
        root.path(),
        &id.id,
        chrono::Utc::now().timestamp_millis(),
        Some(current.state_for_test()),
    );
    assert!(
        !before["local_evaluation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("LIVE_CUT_UNVERIFIED"))
    );
    drop(initial_gate);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.path().join("legacy_body_census/writer.lock"))
        .unwrap();
    lock.lock().unwrap();
    current.try_append_for_test(json!({"kind":"checkpoint"}));
    {
        let state = current.state_for_test().lock().unwrap();
        assert_eq!(
            state
                .window_for_test()
                .verdict_for_test(Some(&id.id), "PASS"),
            "INCONCLUSIVE"
        );
        assert_ne!(
            Some(state.window_for_test().cut_for_test()),
            state.window_for_test().drained_for_test()
        );
    }
    let queued = collector.collect_for_test(
        root.path(),
        &id.id,
        chrono::Utc::now().timestamp_millis(),
        Some(current.state_for_test()),
    );
    assert!(
        queued["live_journal"]["enqueued_cut"].as_u64().unwrap()
            > before["live_journal"]["enqueued_cut"].as_u64().unwrap()
    );
    assert!(
        queued["local_evaluation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("LIVE_CUT_UNVERIFIED"))
    );
    drop(lock);
    armed.store(true, Ordering::SeqCst);
    assert!(current.append(json!({"kind":"checkpoint"})).await);
    recv_within(&entered_rx, WAIT_CAP);
    {
        let state = current.state_for_test().lock().unwrap();
        assert_eq!(
            state
                .window_for_test()
                .verdict_for_test(Some(&id.id), "PASS"),
            "PASS"
        );
    }
    let locked = collector.collect_for_test(
        root.path(),
        &id.id,
        chrono::Utc::now().timestamp_millis(),
        Some(current.state_for_test()),
    );
    let durable = records(root.path(), &id).pop().unwrap();
    release_tx.send(()).unwrap();
    assert_eq!(durable["kind"], "drain");
    assert_eq!(durable["cut"], current.snapshot()["window"]["cut"]);
    assert!(
        locked["errors"]
            .as_array()
            .unwrap()
            .contains(&json!("JOURNAL_INVENTORY_UNAVAILABLE"))
    );
    assert!(
        locked["local_evaluation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("LIVE_CUT_UNVERIFIED"))
    );
    let _drained_gate = collector_gate(root.path()).await;
    let drained = collector.collect_for_test(
        root.path(),
        &id.id,
        chrono::Utc::now().timestamp_millis(),
        Some(current.state_for_test()),
    );
    assert!(
        !drained["local_evaluation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("LIVE_CUT_UNVERIFIED"))
    );
    current
        .state_for_test()
        .lock()
        .unwrap()
        .mark_for_test("WRITE_QUEUE_UNAVAILABLE");
    let invalid = collector.collect_for_test(
        root.path(),
        &id.id,
        chrono::Utc::now().timestamp_millis(),
        Some(current.state_for_test()),
    );
    assert_eq!(invalid["live_journal"]["invalid"], true);
    assert!(
        invalid["local_evaluation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("LIVE_CUT_UNVERIFIED"))
    );
}

fn write_start_marker(root: &Path, id: &str, at: i64) {
    let dir = root.join("runtime/doctor/startup");
    std::fs::create_dir_all(&dir).unwrap();
    let at = chrono::DateTime::from_timestamp_millis(at)
        .unwrap()
        .to_rfc3339();
    std::fs::write(
        dir.join(format!("{id}.boot")),
        json!({
            "schema_version":1,"kind":"boot_start","boot_id":id,"started_at":at
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn census_start_is_independent_of_a_completed_diagnostic() {
    use crate::runtime_layout::boot_id::{current_boot_id_at, record_owned_start};

    let root = tempfile::tempdir().unwrap();
    let runtime = root.path().join("runtime");
    let dir = runtime.join("doctor/startup");
    std::fs::create_dir(&runtime).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let pid_file = runtime.join("dcserver.pid");
    record_owned_start(root.path(), now).unwrap();
    assert!(!dir.exists());
    std::fs::write(&pid_file, "0").unwrap();
    record_owned_start(root.path(), now).unwrap();
    assert!(!dir.exists());
    std::fs::write(&pid_file, std::process::id().to_string()).unwrap();
    let boot_id = current_boot_id_at(root.path()).unwrap();
    let pid_ms = boot_id.split_once('-').unwrap().1.parse::<i64>().unwrap() * 1000;
    record_owned_start(root.path(), pid_ms + 1000).unwrap();
    assert!(!dir.exists());
    record_owned_start(root.path(), now).unwrap();
    let stamp = dir.join(format!("{boot_id}.boot"));
    let bytes = std::fs::read(&stamp).unwrap();
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(data["boot_id"], boot_id);
    assert_eq!(data["kind"], "boot_start");
    assert!(chrono::DateTime::parse_from_rfc3339(data["started_at"].as_str().unwrap()).is_ok());
    assert!(!dir.join(format!("{boot_id}.json")).exists());
    assert!(record_owned_start(root.path(), now).is_err());
    assert_eq!(std::fs::read(stamp).unwrap(), bytes);
}

#[test]
fn startup_inventory_recovers_without_a_completed_doctor_but_not_without_a_boot() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let state = Arc::new(Mutex::new(State::new_for_test(
        &id,
        Some("test-node".into()),
    )));
    let mut file =
        prepare_with_sync_for_test(root.path(), &id, Some("7-1".into()), &state, |_| Ok(()))
            .unwrap();
    append_line_for_test(
        &mut file,
        &json!({"kind":"drain","boot_id":id.id,"cut":0,"closed":false,"invalid":false}),
    )
    .unwrap();
    let mut reader = Collector::default();
    let before = reader.fixture(root.path(), &id.id, id.started_at_ms + 2);
    assert_eq!(before["read_error"], true);
    assert!(
        before["errors"]
            .as_array()
            .unwrap()
            .contains(&json!("START_INVENTORY_UNAVAILABLE"))
    );

    let dir = root.path().join("runtime/doctor/startup");
    std::fs::create_dir_all(&dir).unwrap();
    let started = chrono::DateTime::from_timestamp_millis(id.started_at_ms + 1)
        .unwrap()
        .to_rfc3339();
    std::fs::write(dir.join("7-1.lock"), format!("started_at={started}\n")).unwrap();
    let from_lock = reader.fixture(root.path(), &id.id, id.started_at_ms + 3);
    assert_eq!(from_lock["read_error"], false);
    assert_eq!(from_lock["doctor_starts"][0]["doctor_boot_id"], "7-1");

    write_start_marker(root.path(), "7-1", id.started_at_ms + 1);
    std::fs::write(dir.join("7-1.lock"), "doctor running").unwrap();
    let after = reader.fixture(root.path(), &id.id, id.started_at_ms + 3);
    assert_eq!(after["read_error"], false);
    assert_eq!(after["inventory_source"]["available"], true);
    assert_eq!(after["doctor_starts"][0]["doctor_boot_id"], "7-1");
    assert_eq!(after["local_evaluation"]["status"], "INCONCLUSIVE");

    let other_id = format!("8-{}", id.started_at_ms / 1000);
    std::fs::write(dir.join(format!("{other_id}.lock")), "unmatched boot").unwrap();
    let missing = reader.fixture(root.path(), &id.id, id.started_at_ms + 4);
    assert_eq!(missing["read_error"], true);
    assert_eq!(missing["inventory_source"]["available"], false);
    assert!(
        missing["errors"]
            .as_array()
            .unwrap()
            .contains(&json!("START_INVENTORY_UNAVAILABLE"))
    );

    write_start_marker(root.path(), &other_id, id.started_at_ms + 1);
    let unjournaled = reader.fixture(root.path(), &id.id, id.started_at_ms + 5);
    assert_eq!(unjournaled["read_error"], false);
    assert_eq!(unjournaled["local_evaluation"]["status"], "INCONCLUSIVE");
    assert!(
        unjournaled["local_evaluation"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("MISSING_BOOT"))
    );
}

#[test]
fn old_torn_journals_open_a_fresh_window_without_certifying_the_old_one() {
    use std::{fs, io::Write, time::SystemTime};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("legacy_body_census");
    fs::create_dir(&dir).unwrap();
    let mut prior = boot();
    prior.started_at_ms = 60_000;
    let state = Arc::new(Mutex::new(State::new_for_test(
        &prior,
        Some("test-node".into()),
    )));
    let mut old_file =
        prepare_with_sync_for_test(root.path(), &prior, Some("5-60".into()), &state, |_| Ok(()))
            .unwrap();
    let violation = json!({"kind":"target","phase":"begin","op":"POST","at_ms":65_000,
        "census":{"site":"W11","output_class":"LegacyBody","binding_mode":"TUI","body_owner":"Legacy",
        "actual_runtime":"codex_tui","source_incarnation":{"file":1,"generation":1}}});
    let mut non_tui = violation.clone();
    non_tui["census"]["binding_mode"] = json!("NON_TUI");
    append_line_for_test(&mut old_file, &non_tui).unwrap();
    append_line_for_test(&mut old_file, &violation).unwrap();
    let mut later_violation = violation.clone();
    later_violation["at_ms"] = json!(66_000);
    append_line_for_test(&mut old_file, &later_violation).unwrap();
    old_file.write_all(b"{").unwrap();
    let old_path = dir.join(format!("{}.jsonl", prior.id));
    let empty_id = uuid::Uuid::new_v4();
    let empty_path = dir.join(format!("{empty_id}.jsonl"));
    let empty_file = fs::File::create(&empty_path).unwrap();
    for file in [&old_file, &empty_file] {
        file.set_times(
            fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(70)),
        )
        .unwrap();
    }
    let raw = fs::read(&old_path).unwrap();
    write_start_marker(root.path(), "5-60", 60_001);
    let before = Collector::default().fixture(root.path(), &prior.id, 90_000);
    assert_eq!(before["read_error"], true);
    assert_eq!(before["local_evaluation"]["status"], "FAIL");
    for error in ["JOURNAL_TRUNCATED", "JOURNAL_HEADER_INVALID"] {
        assert!(before["errors"].as_array().unwrap().contains(&json!(error)));
    }

    let mut fresh = boot();
    fresh.started_at_ms = 120_000;
    let state = Arc::new(Mutex::new(State::new_for_test(
        &fresh,
        Some("test-node".into()),
    )));
    let mut fresh_file = prepare_with_sync_for_test(
        root.path(),
        &fresh,
        Some("6-120".into()),
        &state,
        |_| Ok(()),
    )
    .unwrap();
    let fresh_header = header(root.path(), &fresh);
    assert_eq!(fresh_header["root_reason"], "HISTORY_RECOVERY_EPOCH");
    assert_eq!(fresh_header["coverage_start"]["boot_id"], fresh.id);
    assert_eq!(
        fresh_header["recovered_history"].as_object().unwrap().len(),
        2
    );
    append_line_for_test(
        &mut fresh_file,
        &json!({"kind":"drain","boot_id":fresh.id,"cut":0,"closed":false,"invalid":false}),
    )
    .unwrap();
    write_start_marker(root.path(), "6-120", 120_001);
    let after = Collector::default().fixture(root.path(), &fresh.id, 150_000);
    assert_eq!(after["read_error"], false);
    assert_eq!(after["local_evaluation"]["status"], "INCONCLUSIVE");
    assert_eq!(
        after["historical_journal_damage"].as_array().unwrap().len(),
        2
    );
    assert!(
        after["historical_journal_damage"]
            .as_array()
            .unwrap()
            .iter()
            .any(|journal| {
                journal["boot_id"] == prior.id
                    && journal["prior_status"] == "FAIL"
                    && journal["known_violation"] == violation
            })
    );
    assert_eq!(fs::read(&old_path).unwrap(), raw);
    assert_eq!(fs::metadata(&empty_path).unwrap().len(), 0);

    let mut next = boot();
    next.started_at_ms = 180_000;
    let state = Arc::new(Mutex::new(State::new_for_test(
        &next,
        Some("test-node".into()),
    )));
    let next_file =
        prepare_with_sync_for_test(root.path(), &next, Some("7-180".into()), &state, |_| Ok(()))
            .unwrap();
    drop(next_file);
    drop(fresh_file);
    write_start_marker(root.path(), "7-180", 180_001);
    seal_recovered_test_epoch(root.path(), &fresh, &next);
    let complete = Collector::default().fixture(root.path(), &next.id, 240_000);
    assert_eq!(complete["read_error"], false);
    assert_eq!(complete["probe_coverage"], true);
    assert_eq!(complete["local_evaluation"]["restarts"], 1);
    assert_eq!(complete["local_evaluation"]["status"], "PASS", "{complete}");

    fs::write(&empty_path, b"still torn, but different").unwrap();
    let changed = Collector::default().fixture(root.path(), &next.id, 240_001);
    assert_eq!(changed["read_error"], true);
    assert!(
        changed["errors"]
            .as_array()
            .unwrap()
            .contains(&json!("JOURNAL_RECOVERY_UNVERIFIED"))
    );
    fs::remove_file(&empty_path).unwrap();
    let missing = Collector::default().fixture(root.path(), &next.id, 240_002);
    assert_eq!(missing["read_error"], true);
    assert!(
        missing["errors"]
            .as_array()
            .unwrap()
            .contains(&json!("JOURNAL_RECOVERY_UNVERIFIED"))
    );
}

fn seal_recovered_test_epoch(root: &Path, fresh: &Boot, next: &Boot) {
    let dir = root.join("legacy_body_census");
    let selection = json!({"kind":"selection","installed":true,"tui_bindings":[1],
        "effective":[1],"dormant":[]});
    for (id, closed) in [(fresh, true), (next, false)] {
        let mut header = header(root, id);
        header["build_sha"] = json!("a".repeat(40));
        header["census_hash"] = json!("b".repeat(64));
        header["probe_coverage"] = json!(true);
        header["pending_probes"] = json!(0);
        header["static_instrumentation"] = json!({"schema_version":1,"complete":true,
            "manifest_error":null,"pending":0,"census_hash":header["census_hash"]});
        let final_record = if closed {
            json!({"kind":"end","outputs_drained":true,"ended_at_ms":next.started_at_ms-1})
        } else {
            json!({"kind":"denominator","bucket_start_ms":next.started_at_ms,"bucket_end_ms":next.started_at_ms+60_000,
                "complete":true,"tui_turns":10,"o_ack":1,"opportunities":{"W11":1}})
        };
        let path = dir.join(format!("{}.jsonl", id.id));
        let mut file = std::fs::File::create(path).unwrap();
        for record in [
            header,
            selection.clone(),
            final_record,
            json!({"kind":"drain","boot_id":id.id,"cut":2,"closed":closed,"invalid":false}),
        ] {
            append_line_for_test(&mut file, &record).unwrap();
        }
    }
}

fn target_in_recovered_test_journal() -> Value {
    json!({"kind":"target","phase":"begin","op":"POST","at_ms":65_000,
        "census":{"site":"W11","output_class":"LegacyBody","binding_mode":"NON_TUI","body_owner":"Legacy",
        "actual_runtime":"codex_tui","source_incarnation":{"file":1,"generation":1}}})
}

fn collect_over_cap_torn_journal(tail: &Value) -> (Value, String) {
    use std::{fs::FileTimes, io::Write, time::SystemTime};
    let root = tempfile::tempdir().unwrap();
    let open_boot = |boot: &Boot, doctor: &str| {
        let state = Arc::new(Mutex::new(State::new_for_test(
            boot,
            Some("test-node".into()),
        )));
        let file =
            prepare_with_sync_for_test(root.path(), boot, Some(doctor.into()), &state, |_| Ok(()))
                .unwrap();
        write_start_marker(root.path(), doctor, boot.started_at_ms + 1);
        file
    };
    let mut prior = boot();
    prior.started_at_ms = 60_000;
    let mut old_file = open_boot(&prior, "5-60");
    let non_tui = target_in_recovered_test_journal();
    for _ in 0..2048 {
        append_line_for_test(&mut old_file, &non_tui).unwrap();
    }
    append_line_for_test(&mut old_file, tail).unwrap();
    append_line_for_test(&mut old_file, &non_tui).unwrap();
    old_file.write_all(b"{").unwrap();
    old_file
        .set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(70)))
        .unwrap();
    drop(old_file);

    let mut fresh = boot();
    fresh.started_at_ms = 120_000;
    drop(open_boot(&fresh, "6-120"));
    let fresh_header = header(root.path(), &fresh);
    assert_eq!(fresh_header["root_reason"], "HISTORY_RECOVERY_EPOCH");
    assert_eq!(fresh_header["coverage_start"]["boot_id"], fresh.id);
    assert!(fresh_header["recovered_history"][prior.id.as_str()].is_object());

    let mut next = boot();
    next.started_at_ms = 180_000;
    drop(open_boot(&next, "7-180"));
    seal_recovered_test_epoch(root.path(), &fresh, &next);
    let complete = Collector::default().fixture(root.path(), &next.id, 240_000);
    (complete, prior.id)
}

#[test]
fn recovered_over_cap_journal_keeps_tail_violation_without_truncating_new_epoch() {
    let mut violation = target_in_recovered_test_journal();
    violation["census"]["binding_mode"] = json!("TUI");
    let (complete, prior) = collect_over_cap_torn_journal(&violation);
    assert_eq!(complete["read_error"], false);
    assert_eq!(complete["evidence_truncated"], false);
    assert_eq!(complete["local_evaluation"]["status"], "PASS", "{complete}");
    assert_eq!(
        complete["historical_journal_damage"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let damage = &complete["historical_journal_damage"][0];
    assert_eq!(damage["boot_id"], prior);
    assert_eq!(damage["prior_status"], "FAIL");
    assert_eq!(damage["known_violation"], violation);
}

#[test]
fn recovered_over_cap_journal_rejects_tail_at_or_after_epoch_or_without_time() {
    for at in [Some(120_000), Some(120_001), None] {
        let mut target = target_in_recovered_test_journal();
        if let Some(at) = at {
            target["at_ms"] = json!(at);
        } else {
            target.as_object_mut().unwrap().remove("at_ms");
        }
        let (complete, prior) = collect_over_cap_torn_journal(&target);
        assert_eq!(complete["read_error"], true, "{at:?}");
        assert_eq!(complete["evidence_truncated"], true, "{at:?}");
        assert!(
            complete["historical_journal_damage"]
                .as_array()
                .unwrap()
                .is_empty(),
            "{at:?}"
        );
        assert!(
            complete["errors"]
                .as_array()
                .unwrap()
                .contains(&json!("JOURNAL_RECOVERY_UNVERIFIED")),
            "{at:?}"
        );
        assert!(
            complete["boot_files"]
                .as_array()
                .unwrap()
                .iter()
                .any(|file| {
                    file["header"]["boot_id"] == prior
                        && file["targets"].as_array().unwrap().len() == 2048
                }),
            "{at:?}"
        );
        assert_ne!(complete["local_evaluation"]["status"], "PASS", "{at:?}");
    }
}

#[test]
fn an_existing_final_journal_is_never_replaced_by_a_header_retry() {
    let root = tempfile::tempdir().unwrap();
    let id = boot();
    let state = Arc::new(Mutex::new(State::new_for_test(
        &id,
        Some("test-node".into()),
    )));
    let result =
        prepare_with_sync_for_test(root.path(), &id, Some("doctor".into()), &state, |_| Ok(()));
    assert!(result.is_ok());
    drop(result);
    let raw = records(root.path(), &id);
    let pointer = head(root.path());
    assert!(matches!(
        prepare_with_sync_for_test(root.path(), &id, Some("doctor".into()), &state, |_| Ok(())),
        Err("JOURNAL_CREATE_FAILED")
    ));
    assert_eq!(records(root.path(), &id), raw);
    assert_eq!(head(root.path()), pointer);
}
