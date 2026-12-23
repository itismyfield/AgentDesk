use super::super::tests::{input, key, source};
use super::*;
use crate::config::TestRuntimeRootGuard;
use std::io::Write;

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

    /// Written by the production encoder: readers outside a scope know V2 by its leading bytes.
    fn edit(&self, apply: impl FnOnce(&mut Value)) {
        let mut value = self.registry.json().unwrap();
        apply(&mut value);
        let snapshot: Snapshot = serde_json::from_value(value).unwrap();
        std::fs::write(path().unwrap(), serde_json::to_string(&snapshot).unwrap()).unwrap();
    }

    /// The first live registration as stored before the volume got another device number.
    fn renumber(&self) {
        self.edit(|s| {
            let entry = &mut s["live"][0];
            let dev = entry["file"][0].as_u64().unwrap() ^ 1;
            entry["file"][0] = json!(dev);
            entry["registration"]["source"]["file"][0] = json!(dev);
            entry["registration"]["key"]["attempt"]["source"]["file"][0] = json!(dev);
        });
    }

    fn lookup(&self, primary: u64) -> Option<Consumed> {
        lookup(
            primary,
            "channel",
            "carried-pane",
            "native",
            &self.transcript,
            self.len(),
        )
    }

    fn assert_user(&self, primary: u64, uuid: &str, range: (u64, u64)) {
        let Some(Consumed::User { row }) = self.lookup(primary) else {
            panic!("registered actual user must be consumed");
        };
        assert_eq!(row.namespace, "channel");
        assert_eq!(row.key.primary(), Some(primary));
        assert_eq!(row.source.transcript, self.transcript);
        assert_eq!(row.source.target["execution_nonce"], "execution");
        assert_eq!(row.uuid, uuid);
        assert_eq!(row.range, range);
        assert_eq!(
            row.file,
            file_id(&std::fs::metadata(&self.transcript).unwrap())
        );
        let raw = std::fs::read(&self.transcript).unwrap();
        assert_eq!(
            row.row_digest,
            blake3::hash(&raw[range.0 as usize..range.1 as usize])
                .to_hex()
                .as_str()
        );
        assert_eq!(
            row.frame_digest,
            blake3::hash(self.frame.as_bytes()).to_hex().as_str()
        );
    }
}

#[test]
fn carried_wrapped_user_verifies_exact_frame_bytes() {
    let f = Fixture::new();
    f.register(100);
    let mut record = f.user("actual-a");
    record["message"]["content"] = json!(format!(
        "\n\n<pasted_content id=\"cafe\">\n{}\n</pasted_content id=\"cafe\">\n",
        f.frame
    ));
    let range = f.append(&record);
    f.assert_user(100, "actual-a", range);
}

#[test]
fn same_frame_rows_keep_their_owners_across_a_device_renumber() {
    use super::super::super::{RowOwner, discord_owner_attempt, row_owner};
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

#[test]
fn carried_human_command_has_separate_evidence() {
    let f = Fixture::new();
    f.register(100);
    let range = f.append(
        &json!({"type":"attachment","uuid":"command-a","sessionId":"native",
        "attachment":{"type":"queued_command","commandMode":"prompt","prompt":f.frame}}),
    );
    let Some(Consumed::Command { row }) = f.lookup(100) else {
        panic!("human queued command must have command evidence");
    };
    assert_eq!(row.range, range);
    assert_eq!(row.uuid, "command-a");
}

#[test]
fn carried_duplicate_primary_is_preserved_before_owner_filtering() {
    let f = Fixture::new();
    f.register(100);
    f.append(&f.user("actual-a"));
    f.edit(|s| {
        let mut duplicate = s["live"][0]["registration"].clone();
        duplicate["namespace"] = json!("foreign-channel");
        duplicate["key"]["attempt"]["nonce"] = json!("foreign-attempt");
        s["planned"].as_array_mut().unwrap().push(duplicate);
    });
    assert!(
        f.lookup(100).is_none(),
        "duplicate primary cannot be hidden by filtering"
    );
}

#[test]
fn carried_competitor_sidechain_cannot_give_actual_b_to_a() {
    let f = Fixture::new();
    f.register(200);
    f.append(&json!({"type":"progress"}));
    f.register(100);
    let mut sidechain = f.user("sidechain-b");
    sidechain["isSidechain"] = json!(true);
    f.append(&sidechain);
    f.append(&f.user("actual-b"));
    assert!(
        f.lookup(100).is_none(),
        "actual B cannot become A after a sidechain row"
    );
}

#[test]
fn carried_pairing_keeps_consumption_before_a_offset() {
    let f = Fixture::new();
    f.register(200);
    f.append(&f.user("actual-b"));
    f.register(100);
    let range = f.append(&f.user("actual-a"));
    f.assert_user(100, "actual-a", range);
}

#[test]
fn carried_cap_truncated_scan_discards_early_match() {
    let f = Fixture::new();
    f.register(100);
    f.append(&f.user("actual-a"));
    let filler = json!({"type":"progress","padding":"x".repeat(CAP as usize)});
    f.append(&filler);
    assert!(
        f.lookup(100).is_none(),
        "early match cannot bypass the full scan cap"
    );
}

#[test]
fn carried_invalid_source_owner_path_inode_and_frame_are_preserved() {
    for field in [
        "owner",
        "path",
        "inode",
        "hash",
        "execution",
        "provider",
        "offset",
    ] {
        let f = Fixture::new();
        f.register(100);
        f.append(&f.user("actual-a"));
        f.edit(|s| {
            let e = &mut s["live"][0];
            match field {
                "owner" => e["registration"]["source"]["target"]["owner"] = json!("other"),
                "path" => e["path"] = json!(f.transcript.with_extension("foreign")),
                "inode" => e["file"][1] = json!(0),
                "hash" => e["hash"] = json!("wrong"),
                "execution" => e["registration"]["source"]["target"]["execution_nonce"] = json!(""),
                "provider" => e["registration"]["key"]["attempt"]["provider"] = json!("codex"),
                "offset" => e["offset"] = json!(1),
                _ => unreachable!(),
            }
        });
        assert!(f.lookup(100).is_none(), "invalid {field}");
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
