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
        prefix_hash: hex::encode(Sha256::digest(b"open\nbody\n")),
        open_after: 5,
        native_turn_id: Some("old-turn".into()),
    }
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
