#[test]
fn r6_rows_replay_without_violation_or_block() {
    use std::io::Write;

    use serde_json::{Value, json};

    let key = |native_key: &str, kind: &str| {
        json!({
            "channel_id": 7, "provider": "claude", "native_key": native_key, "kind": kind,
        })
    };
    let attempted = |unit_key: &Value| {
        json!({
            "type": "excluded", "unit_key": unit_key, "reason": "image_attempted",
        })
    };
    let prepared = |serial, unit_key: &Value, payload: &str, anchor_id| {
        json!({
            "type": "prepared", "serial": serial, "unit_key": unit_key,
            "piece_index": 0, "payload": payload, "anchor_id": anchor_id, "epoch": 1,
            "reply_to": null,
        })
    };
    let first = key("image:ab", "tool_image");
    let second = key("image:cd", "tool_image");
    let source = json!({"session_id": "s", "path": "/tmp/s.jsonl", "dev": 1, "ino": 2});
    let owed = key("img:u1:ef", "tool_image");
    let retired = |entry: Value| json!({"type": "tool_image", "entry": entry});
    let rows = [
        retired(json!({
            "kind": "image_turn_opened", "source": source, "opener_offset": 100, "turn": "u1",
        })),
        retired(json!({
            "kind": "image_turn_opened", "source": source, "opener_offset": 50, "turn": "u0",
        })),
        retired(json!({
            "kind": "image_obligation", "unit_key": owed, "turn": "u1", "call_id": "c1",
            "image_index": 0, "source": source, "record_start": 10, "record_end": 20,
            "sha256": "ef", "media_type": "image/png", "size": 4, "display_name": "a.png",
            "marker": "marker",
        })),
        retired(json!({
            "kind": "image_call", "source": source, "call_id": "c1", "turn": "u1",
        })),
        retired(json!({
            "kind": "image_turn_closed", "source": source, "turn": "u1", "end_offset": 300,
        })),
        retired(json!({
            "kind": "image_omitted", "unit_key": owed, "reason": "not_confirmed",
        })),
        attempted(&first),
        prepared(0, &first, "first image", 100),
        json!({
            "type": "posted", "serial": 0, "msg_id": 101,
            "confirmation": {
                "version": 1, "serial": 0, "unit_key": first, "piece_index": 0,
                "msg_id": 101, "bot_id": 9,
                "payload_sha256": "fb4516b50946085bd15d6807d1526c967afdfae509a6088b7817853bac9bed0c",
            },
        }),
        attempted(&second),
        prepared(1, &second, "second image", 101),
        json!({"type": "unresolved", "serial": 1, "reason": "image_refused:403"}),
        json!({
            "type": "output_origin", "serial": 2,
            "artifact": {
                "origin": {
                    "delivery": 1, "provider": "claude", "channel": "7", "executor": "owner",
                    "generation": 1, "receipt": 1, "nonce": "nonce", "incarnation": "incarnation",
                    "binding": {},
                },
                "payload_hash": "8720da121231c732bb1a0ccb52ff4a44e2b6294c7bec8232aa1afebe2bc0f76e",
            },
        }),
        prepared(2, &key("next", "body"), "next body", 101),
        json!({"type": "posted", "serial": 2, "msg_id": 102}),
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(super::super::LEDGER_FILE);
    let mut file = std::fs::File::create(&path).unwrap();
    for entry in rows {
        let line = json!({"at": "2026-12-03T00:00:00Z", "entry": entry});
        writeln!(file, "{line}").unwrap();
    }
    drop(file);

    let ledger = super::recover(&path, 100).unwrap();
    assert_eq!(ledger.violation(), None);
    assert_eq!(ledger.blocked(), None);
    assert!(ledger.unresolved().is_none());
    assert_eq!(ledger.anchor(), 102);
    assert!(matches!(
        ledger.piece(1).unwrap().outcome,
        Some(super::PieceOutcome::Unresolved(_))
    ));
}
