use super::*;
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::store::fault::{self, Step};

fn witness(root: &Path, id: &str) -> RestartEnd {
    let source_path = root.join(format!("native-{id}.jsonl"));
    fs::write(&source_path, b"open\nbody\n").unwrap();
    let metadata = fs::metadata(&source_path).unwrap();
    let (dev, ino) = file_identity(&metadata);
    RestartEnd {
        end_id: id.into(),
        channel: 81092,
        provider: ShadowProvider::Claude,
        tmux_session: "fixture-pane".into(),
        execution_nonce: "a".repeat(32),
        binding_seq: 1,
        source: SourceId {
            session_id: "native-session".into(),
            path: source_path,
            dev,
            ino,
        },
        cutoff: metadata.len(),
        tail_start: None,
        prefix_hash: hex::encode(Sha256::digest(b"open\nbody\n")),
        open_after: 5,
        native_turn_id: Some("old-turn".into()),
    }
}

#[test]
fn immutable_retry_and_boot_preserve_one_end_after_source_grows() {
    let root = tempfile::tempdir().unwrap();
    let witness = witness(root.path(), "end");
    let version = subscribe(witness.channel);
    let before = *version.borrow();
    assert_eq!(append(root.path(), &witness), Ok(Appended::Durable));
    assert!(*version.borrow() > before);
    fs::write(&witness.source.path, b"open\nbody\nnew-open\n").unwrap();
    assert_eq!(append(root.path(), &witness), Ok(Appended::Durable));
    let restored = read_durable(root.path(), witness.channel).unwrap();
    assert_eq!(restored.as_slice(), std::slice::from_ref(&witness));
    assert_eq!(read(root.path(), witness.channel).unwrap(), restored);
    fs::remove_file(&witness.source.path).unwrap();
    assert_eq!(
        read_durable(root.path(), witness.channel).unwrap(),
        restored
    );
}

#[test]
fn a_torn_eof_is_not_a_physical_turn_boundary() {
    let root = tempfile::tempdir().unwrap();
    let mut witness = witness(root.path(), "end");
    fs::write(&witness.source.path, b"open\nbody").unwrap();
    witness.cutoff = 9;
    witness.tail_start = Some(5);
    witness.prefix_hash = hex::encode(Sha256::digest(b"open\nbody"));
    assert!(append(root.path(), &witness).is_err());
    assert!(read(root.path(), witness.channel).unwrap().is_empty());
}

#[test]
fn historical_witnesses_are_not_evicted_at_sixteen_records() {
    let root = tempfile::tempdir().unwrap();
    let mut originals = Vec::new();
    for seq in 1..=20 {
        let mut witness = witness(root.path(), &format!("end-{seq}"));
        witness.binding_seq = seq;
        append(root.path(), &witness).unwrap();
        originals.push(witness);
    }
    assert_eq!(read_durable(root.path(), 81092).unwrap(), originals);
}

#[test]
fn old_schema_unknown_fields_and_corruption_are_not_rewritten() {
    let root = tempfile::tempdir().unwrap();
    let witness = witness(root.path(), "end");
    append(root.path(), &witness).unwrap();
    let target = path(root.path(), &witness);
    let original = fs::read(&target).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let mut invalid = vec![b"{broken".to_vec(), vec![b' '; MAX_BYTES as usize + 1]];
    for change in [
        "schema",
        "channel",
        "unknown",
        "unknown_source",
        "empty_nonce",
    ] {
        let mut raw = value.clone();
        match change {
            "schema" => raw["schema"] = 2.into(),
            "channel" => raw["witness"]["channel"] = 1.into(),
            "unknown" => raw["witness"]["future"] = true.into(),
            "unknown_source" => raw["witness"]["source"]["future"] = true.into(),
            "empty_nonce" => raw["witness"]["execution_nonce"] = "".into(),
            _ => unreachable!(),
        }
        invalid.push(serde_json::to_vec(&raw).unwrap());
    }
    for bytes in invalid {
        fs::write(&target, &bytes).unwrap();
        assert!(read_one(&target, witness.channel).is_err());
        assert!(read(root.path(), witness.channel).unwrap().is_empty());
        assert!(append(root.path(), &witness).is_err());
        assert_eq!(fs::read(&target).unwrap(), bytes);
    }
}

#[test]
fn consumers_retry_directory_durability_before_using_an_end() {
    let root = tempfile::tempdir().unwrap();
    let witness = witness(root.path(), "end");
    append(root.path(), &witness).unwrap();
    let target = path(root.path(), &witness);
    let failure = fault::plant(
        &target,
        Step::ReplaceDirSync,
        io::ErrorKind::StorageFull,
        None,
    );
    assert_eq!(
        read(root.path(), witness.channel).unwrap().as_slice(),
        std::slice::from_ref(&witness)
    );
    assert!(read_durable(root.path(), witness.channel).is_err());
    assert!(append(root.path(), &witness).is_err());
    drop(failure);
    assert_eq!(
        read_durable(root.path(), witness.channel)
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&witness)
    );
    assert_eq!(append(root.path(), &witness), Ok(Appended::Durable));
}

#[test]
fn a_corrupt_record_does_not_hide_a_valid_end() {
    let root = tempfile::tempdir().unwrap();
    let good = witness(root.path(), "good");
    append(root.path(), &good).unwrap();
    let corrupt = dir(root.path(), good.channel).join(".DS_Store");
    let bytes = b"not a restart end";
    fs::write(&corrupt, bytes).unwrap();

    assert_eq!(
        read(root.path(), good.channel).unwrap().as_slice(),
        std::slice::from_ref(&good)
    );
    assert_eq!(read_durable(root.path(), good.channel).unwrap(), [good]);
    assert_eq!(fs::read(corrupt).unwrap(), bytes);
}

#[test]
fn failed_first_write_can_be_retried_without_an_end_or_duplicate() {
    let root = tempfile::tempdir().unwrap();
    let witness = witness(root.path(), "end");
    let failure = fault::plant(root.path(), Step::Write, io::ErrorKind::StorageFull, None);
    assert!(append(root.path(), &witness).is_err());
    assert!(read(root.path(), witness.channel).unwrap().is_empty());
    drop(failure);
    assert_eq!(append(root.path(), &witness), Ok(Appended::Durable));
    assert_eq!(
        read_durable(root.path(), witness.channel).unwrap(),
        [witness]
    );
}
