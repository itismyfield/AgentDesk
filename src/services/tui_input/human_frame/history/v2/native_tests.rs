use super::native::{Disposition, Episode};
use super::native_support::Fixture;
use super::*;

#[test]
fn native_8148_v3_reader_keeps_follower_results_through_projection_and_compaction() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    for disposition in [Disposition::Executed, Disposition::WithdrawnNotExecuted] {
        let dir = test_dir(&runtime);
        let f = Fixture::at(dir.path().join("frames.json"), 8148001, false);
        let outcome = Fixture::outcome(disposition.clone());
        assert!(
            f.history
                .record_native_outcome("native-fixture", &f.ticket, &outcome)
                .unwrap()
        );
        assert!(
            !f.history
                .record_native_outcome("native-fixture", &f.ticket, &outcome)
                .unwrap()
        );
        let withdrawn = disposition == Disposition::WithdrawnNotExecuted;
        assert_eq!(
            f.history
                .ack_native_withdrawal_notice("native-fixture", &f.ticket)
                .unwrap(),
            withdrawn
        );
        assert!(
            !f.history
                .ack_native_withdrawal_notice("native-fixture", &f.ticket)
                .unwrap()
        );
        let mut future = f.history.json().unwrap();
        future["live"][0]["registration"]["native_settlement"]["future_proof"] =
            json!({"native_id":"run-1"});
        future["live"][0]["registration"]["native_settlement"]["warned"] = json!(true);
        std::fs::write(dir.path().join("frames.json"), future.to_string()).unwrap();
        f.history
            .project(&json!({"namespace":"native-fixture","head_injection":null,
            "retained_inputs":[{"input":f.input}],"terminal_identities":[]}))
            .unwrap();
        f.history
            .project(&json!({"namespace":"native-fixture","head_injection":null,
            "retained_inputs":[],"terminal_identities":[{"identity":f.ticket.key.identity()}]}))
            .unwrap();
        let reopened = Registry::at(dir.path().join("frames.json"));
        let value = reopened.json().unwrap();
        assert_eq!(value["version"], 3);
        assert_eq!(value["passive"].as_array().unwrap().len(), 1);
        let settlement = &value["passive"][0]["registration"]["native_settlement"];
        assert_eq!(
            settlement["outcome"],
            serde_json::to_value(outcome).unwrap()
        );
        assert_eq!(settlement["withdrawal_notice"], withdrawn);
        assert_eq!(settlement["future_proof"], json!({"native_id":"run-1"}));
        assert_eq!(settlement["warned"], true);
        assert!(settlement["ticket"]["owning_episode"].is_null());
        assert!(super::super::compat::read_legacy(&dir.path().join("frames.json")).is_err());
    }
}

#[test]
fn native_8148_full_ticket_cas_rejects_foreign_episode_source_and_missing_registration() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let dir = test_dir(&runtime);
    let f = Fixture::at(dir.path().join("frames.json"), 8148002, false);
    let before = std::fs::read(dir.path().join("frames.json")).unwrap();
    for axis in 0..4 {
        let mut wrong = f.ticket.clone();
        match axis {
            0 => {
                wrong.owning_episode = Some(Episode {
                    user_message_id: 8148003,
                    turn_nonce: "foreign".into(),
                    generation: 2,
                    extra: Default::default(),
                })
            }
            1 => wrong.source.as_mut().unwrap().target["execution_nonce"] = json!("incarnation-2"),
            2 => {
                let mut key = wrong.key.to_value();
                key["attempt"]["nonce"] = json!("different-attempt");
                wrong.key = key.into();
            }
            _ => wrong.channel_id += 1,
        }
        assert!(
            f.history
                .record_native_outcome(
                    "native-fixture",
                    &wrong,
                    &Fixture::outcome(Disposition::Executed)
                )
                .is_err()
        );
        assert_eq!(
            std::fs::read(dir.path().join("frames.json")).unwrap(),
            before
        );
    }
    assert!(
        f.history
            .record_native_outcome(
                "other-namespace",
                &f.ticket,
                &Fixture::outcome(Disposition::Executed)
            )
            .is_err()
    );
}

fn test_dir(runtime: &crate::config::TestRuntimeRootGuard) -> tempfile::TempDir {
    let root = runtime.path().join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

#[test]
fn native_8148_activation_reader_exempts_only_decoded_historical_envelopes() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let dir = test_dir(&runtime);
    let path = dir.path().join("frames.json");
    for raw in [
        r#"{"entries":[]}"#,
        r#"{"version":2,"live":[],"passive":[]}"#,
    ] {
        std::fs::write(&path, raw).unwrap();
        let records = native::legacy_activation_records(&path, "claude").unwrap();
        assert!(records.is_empty());
    }
    for raw in [r#"{"version":2,"live":7,"passive":[]}"#, "{broken"] {
        std::fs::write(&path, raw).unwrap();
        assert!(native::legacy_activation_records(&path, "claude").is_err());
    }
    std::fs::remove_file(&path).unwrap();
    let fixture = Fixture::at(path.clone(), 8148500, true);
    let mut value = fixture.history.json().unwrap();
    value["version"] = json!(2);
    std::fs::write(&path, value.to_string()).unwrap();
    assert!(
        native::legacy_activation_records(&path, "claude").is_err(),
        "a native ticket cannot use the historical exception"
    );
}

#[test]
fn native_8148_boot_adopts_full_registration_without_reopening_a_live_slot() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let path = runtime.path().join("runtime/boot-custody.json");
    let fixture = Fixture::at_namespace(
        path.clone(),
        81489951,
        81489952,
        true,
        json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
        "claude/native-fixture",
    );
    let mut raw = serde_json::to_value(
        fixture
            .history
            .native_boot_record("claude/native-fixture", &fixture.ticket)
            .unwrap(),
    )
    .unwrap();
    raw["settlement"]["ticket"]["opaque_ticket"] = json!({"preserve": [1,2,3]});
    raw["settlement"]["opaque_settlement"] = json!({"preserve": "proof"});
    raw["settlement"]["warned"] = json!(true);
    raw["registration"]["native_settlement"] = raw["settlement"].clone();
    let custody = native::RestoredRecord::decode_for_activation(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&custody).unwrap(), raw);
    let before = std::fs::read(&path).unwrap();
    for mutation in ["namespace", "frame", "frame_author", "outcome", "extra"] {
        let mut bad = raw.clone();
        match mutation {
            "namespace" => bad["namespace"] = json!("another-namespace"),
            "frame" => bad["registration"]["frame"]["class_hash"] = json!("another-frame"),
            "frame_author" => bad["registration"]["frame"]["author"] = json!("forged-author"),
            "outcome" => {
                bad["settlement"]["cleanup_complete"] = json!(true);
                bad["registration"]["native_settlement"]["cleanup_complete"] = json!(true);
            }
            _ => bad["settlement"]["opaque_settlement"] = json!(false),
        }
        assert!(
            native::RestoredRecord::decode_for_activation(bad).is_err(),
            "{mutation}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{mutation}");
    }
}

#[test]
fn native_8148_p2_receipt_adoption_keeps_facts_and_rejects_foreign_owners() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let path = runtime.path().join("runtime/receipt-custody.json");
    let ns = "claude/native-fixture";
    let f = Fixture::at_namespace(
        path.clone(),
        81489995,
        81489996,
        true,
        json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
        ns,
    );
    let source = f.ticket.source.as_ref().unwrap();
    for row in ["receipt-a", "receipt-b"] {
        assert_eq!(
            f.history.receipt(
                ns,
                &f.ticket.key,
                (&source.transcript, 0, "user", Some(row), "한국어 원본 입력")
            ),
            Some(true)
        );
    }
    let raw = serde_json::to_value(f.history.native_boot_record(ns, &f.ticket).unwrap()).unwrap();
    let read = native::RestoredRecord::decode_for_activation(raw.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(&read).unwrap()["entry"]["events"],
        raw["entry"]["events"]
    );
    let before = std::fs::read(&path).unwrap();
    for field in ["id", "path", "file", "hash", "event"] {
        let mut bad = raw.clone();
        match field {
            "file" => bad["entry"][field] = json!([1, 2]),
            "event" => bad["entry"]["events"][0]["key"] = json!("user:forged"),
            _ => bad["entry"][field] = json!("foreign"),
        }
        assert!(
            native::RestoredRecord::decode_for_activation(bad).is_err(),
            "{field}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{field}");
    }
}

#[cfg(unix)]
#[test]
fn native_8148_classification_keeps_settled_follower_and_unresolved_source() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let dir = test_dir(&runtime);
    let f = Fixture::at(dir.path().join("frames.json"), 81480441, false);
    assert!(
        f.history
            .record_native_outcome(
                "native-fixture",
                &f.ticket,
                &Fixture::outcome(Disposition::Executed)
            )
            .unwrap()
    );
    assert!(
        f.history
            .native_evidence_registrations_for_test()
            .unwrap()
            .is_empty()
    );
    let classified = f.history.native_classification_registrations().unwrap();
    assert_eq!(classified.len(), 1);
    assert_eq!(classified[0].ticket, f.ticket);
    assert!(!classified[0].candidate);
    let mut cold = f.input.clone();
    cold["attempt"]["nonce"] = json!("unresolved");
    cold["attempt"]["source"] = json!({"kind":"cold"});
    let key = json!({"identity":cold["identity"],"attempt":cold["attempt"]});
    f.history.prepare("native-fixture", &cold).unwrap();
    f.history
        .prepare_native_intent(
            "native-fixture",
            &key,
            f.ticket.channel_id,
            &native::Intent::Follower,
        )
        .unwrap();
    let classified = f.history.native_classification_registrations().unwrap();
    assert_eq!(classified.len(), 2);
    assert!(
        classified
            .iter()
            .any(|r| r.ticket.source.is_none() && r.candidate)
    );
}

#[test]
fn a_keyed_open_record_settles_after_its_device_number_changes() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let dir = test_dir(&runtime);
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 85360005, true);
    let ns = "native-fixture";
    f.history.note_native_any_key(ns, &f.ticket).unwrap();
    let [dev, ino] = f.ticket.source.as_ref().unwrap().file;
    let file = [json!([dev, ino]), json!([dev + 1, ino])].map(|file| file.to_string());
    let raw = f.history.json().unwrap().to_string();
    std::fs::write(&path, raw.replace(&file[0], &file[1])).unwrap();
    let live = Registry::at(path).json().unwrap()["live"][0].clone();
    let record = native::RestoredRecord::decode(json!({
        "namespace": ns,
        "settlement": live["registration"]["native_settlement"],
        "registration": live["registration"],
        "entry": live,
    }))
    .unwrap();
    assert!(record.settlement.outcome.is_none(), "kept open by the boot");
    let ticket = record.settlement.ticket;
    let source = ticket.source.unwrap();
    assert_eq!(source.file, [dev + 1, ino]);
    assert!(
        source.validate(&ticket.key).is_ok(),
        "device renumbering preserves the same inode"
    );
    assert!(native::same_registered_file(
        [dev, ino],
        source.file,
        &[dev, dev + 1]
    ));
    assert!(!native::same_registered_file(
        [dev, ino + 1],
        source.file,
        &[dev, dev + 1]
    ));
}
