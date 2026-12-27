use super::native_support::Fixture;
use super::*;

#[test]
fn native_8148_boot_adopts_full_registration_without_reopening_a_live_slot() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let path = runtime.path().join("runtime/boot-custody.json");
    let fixture = Fixture::at_namespace(
        path,
        81489951,
        81489952,
        true,
        json!({"host":"herdr_core","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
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
    }
}

#[test]
fn native_8148_p2_receipt_adoption_keeps_facts_and_rejects_foreign_owners() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let path = runtime.path().join("runtime/receipt-custody.json");
    let ns = "claude/native-fixture";
    let f = Fixture::at_namespace(
        path,
        81489995,
        81489996,
        true,
        json!({"host":"herdr_core","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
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
    }
}

#[test]
fn a_keyed_open_record_settles_after_its_device_number_changes() {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let ns = "claude/native-fixture";
    let f = Fixture::at_namespace(
        runtime.path().join("runtime/renumbered-custody.json"),
        85360005,
        85360006,
        true,
        json!({"host":"herdr_core","owner":"fixture-pane","execution_nonce":"incarnation-1"}),
        ns,
    );
    f.history.note_native_any_key(ns, &f.ticket).unwrap();
    let [dev, ino] = f.ticket.source.as_ref().unwrap().file;
    let file = [json!([dev, ino]), json!([dev + 1, ino])].map(|file| file.to_string());
    let raw = serde_json::to_string(&f.history.native_boot_record(ns, &f.ticket).unwrap()).unwrap();
    let renumbered = serde_json::from_str(&raw.replace(&file[0], &file[1])).unwrap();
    let record = native::RestoredRecord::decode_for_activation(renumbered).unwrap();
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
