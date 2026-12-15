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

#[cfg(unix)]
#[test]
fn ended_body_replay_applies_the_previous_unterminated_cut_at_turn_start() {
    use crate::services::tui_o::shadow::{IDENTITY_VERSION, SourceBinding, capture::Fingerprint};
    use crate::services::tui_o::store::spool::Cursor;
    use crate::services::tui_o::writer::{
        binding::{BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget},
        restart_end::durable_for_binding,
        rotation::retained_capture::replay_ended_body,
    };
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let mut prior = witness(root.path(), "prior");
    let row = |id, text| {
        serde_json::to_vec(&serde_json::json!({
            "type":"assistant", "uuid":id, "sessionId":prior.source.session_id, "apiBlockIndex":0,
            "message":{"id":id, "role":"assistant", "content":[{"type":"text", "text":text}]}
        }))
        .unwrap()
    };
    let first = row("first", "already settled");
    let second = row("second", "only this response belongs to the new turn");
    fs::write(&prior.source.path, &first).unwrap();
    let start = first.len() as u64;
    prior.cutoff = start;
    prior.open_after = start;
    prior.prefix_hash = hex::encode(Sha256::digest(&first));
    prior.native_turn_id = Some("first".into());
    let before = Fingerprint::path(&prior.source).unwrap();
    assert_eq!(
        append_observed(root.path(), &prior, Some(&before)),
        Ok(Appended::Durable)
    );
    fs::OpenOptions::new()
        .append(true)
        .open(&prior.source.path)
        .unwrap()
        .write_all(&second)
        .unwrap();

    let stamp = Fingerprint::path(&prior.source).unwrap();
    let end = RestartEnd {
        end_id: "next".into(),
        cutoff: stamp.len,
        prefix_hash: hex::encode(Sha256::digest([first, second].concat())),
        open_after: stamp.len,
        native_turn_id: Some("second".into()),
        ..prior.clone()
    };
    assert_eq!(
        append_observed(root.path(), &end, Some(&stamp)),
        Ok(Appended::Durable)
    );
    let at = chrono::Utc::now();
    let event = BindingEvent {
        seq: prior.binding_seq,
        channel_id: prior.channel,
        provider: prior.provider,
        tmux_session: prior.tmux_session.clone(),
        execution_nonce: prior.execution_nonce.clone(),
        committed_at: at,
        record: BindingRecord::Bound {
            old: None,
            new: BindingTarget::Source(prior.source.clone()),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: "SessionStart".into(),
                received_at: at,
                reclaims: false,
            },
        },
    };
    let history = std::slice::from_ref(&event);
    let binding = SourceBinding {
        channel_id: prior.channel,
        provider: prior.provider,
        source: prior.source.clone(),
    };
    let ends = durable_for_binding(root.path(), history, &binding, event.seq).unwrap();
    let cursor = Cursor {
        source: prior.source,
        captured_through: start,
        prefix_hash: prior.prefix_hash,
        retired: false,
        transition_cleanup: None,
    };
    let replay = || {
        replay_ended_body(
            &event,
            history,
            &cursor,
            (start, &stamp),
            IDENTITY_VERSION,
            ends.clone(),
            tokio::time::Instant::now() + std::time::Duration::from_secs(1),
        )
    };
    let pieces = replay().unwrap();
    assert_eq!(pieces.len(), 1);
    assert_eq!(
        pieces[0].payload,
        "only this response belongs to the new turn"
    );

    let saved = cursor.source.path.with_extension("saved");
    fs::rename(&cursor.source.path, &saved).unwrap();
    fs::copy(&saved, &cursor.source.path).unwrap();
    assert!(replay().is_none());
}
