use super::*;
use serde_json::json;

fn ticket(id: u64, pre_source: bool) -> Value {
    let source = if pre_source {
        json!({"kind":"pre_source","expected_session_id":null,
            "expected_transcript":format!("/fixture/{id}.jsonl"),"binding_watermark":null})
    } else {
        json!({"kind":"existing","session_id":format!("session-{id}"),
            "transcript":format!("/fixture/{id}.jsonl"),"file":[1, id],"offset":id})
    };
    let target = json!({"host":"herdr","owner":"pane","root":"/fixture",
        "execution_nonce":format!("run-{id}")});
    json!({"key":{"identity":{"primary":id,"queued_generation":3,
            "sources":[{"message_id":id,"queued_generation":3}]},
            "attempt":{"nonce":format!("attempt-{id}"),"provider":"claude",
                "target":target,"source":source}},
        "channel_id":7,"source":null,"owning_episode":{"user_message_id":id,
            "turn_nonce":"turn","generation":3,"execution":{"started_at":"now","ratio":0.1}},
        "future":{"nested":[1, null, 0.30000000000000004]},"any_key":true})
}

#[test]
fn stored_tickets_reencode_byte_for_byte_with_unknown_fields_and_shapes() {
    let typed = ticket(42, false);
    let mut unknown_field = typed.clone();
    unknown_field["key"]["attempt"]["target"]["future"] = json!("kept");
    let mut unknown_kind = typed.clone();
    unknown_kind["key"]["attempt"]["source"]["kind"] = json!("future_kind");
    let mut absent_generation = typed.clone();
    let identity = absent_generation["key"]["identity"].as_object_mut();
    identity.unwrap().remove("queued_generation");
    let mut null_target = typed.clone();
    null_target["key"]["attempt"]["target"] = Value::Null;
    for raw in [
        typed,
        ticket(43, true),
        unknown_field,
        unknown_kind,
        absent_generation,
        null_target,
    ] {
        let read: Ticket = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), raw);
        assert_eq!(
            serde_json::to_string(&read.key).unwrap(),
            raw["key"].to_string()
        );
        let key = &raw["key"];
        let target = &key["attempt"]["target"];
        assert_eq!(read.key.nonce(), key["attempt"]["nonce"].as_str());
        assert_eq!(read.key.provider(), key["attempt"]["provider"].as_str());
        assert_eq!(read.key.primary(), key["identity"]["primary"].as_u64());
        assert_eq!(read.key.owner(), target["owner"].as_str());
        assert!(read.key.targets(target));
        assert!(!read.key.targets(&json!({"host":"herdr"})));
        assert!(read.extra.is_true("any_key"));
        assert_eq!(read.extra.get("future").as_ref(), Some(&raw["future"]));
    }
}
