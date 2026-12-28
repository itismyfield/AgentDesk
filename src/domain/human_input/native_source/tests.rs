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
    let target = json!({"host":"herdr_core","owner":"pane","root":"/fixture",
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
    let mut typed = ticket(42, false);
    typed["source"] = json!({
        "target":typed["key"]["attempt"]["target"], "provider":"claude",
        "session_id":"session-42","transcript":"/fixture/42.jsonl",
        "file":[1,42],"offset":42,"binding_watermark":null
    });
    let mut unknown_field = typed.clone();
    unknown_field["key"]["attempt"]["target"]["future"] = json!("kept");
    unknown_field["source"]["target"]["future"] = json!({"kept":[1,null]});
    unknown_field["key"]["future"] = json!(true);
    unknown_field["key"]["identity"]["sources"][0]["added"] = json!({"numbers": [1, 0.1]});
    let mut unknown_kind = typed.clone();
    unknown_kind["key"]["attempt"]["source"]["kind"] = json!("future_kind");
    let mut object_kind = typed.clone();
    object_kind["key"]["attempt"]["source"]["kind"] = json!({"existing": null});
    let mut absent_generation = typed.clone();
    let identity = absent_generation["key"]["identity"].as_object_mut();
    identity.unwrap().remove("queued_generation");
    let mut null_generation = typed.clone();
    null_generation["key"]["identity"]["queued_generation"] = Value::Null;
    let mut missing_watermark = ticket(44, true);
    missing_watermark["key"]["attempt"]["source"]
        .as_object_mut()
        .unwrap()
        .remove("binding_watermark");
    let mut null_target = typed.clone();
    null_target["key"]["attempt"]["target"] = Value::Null;
    null_target["source"]["target"] = Value::Null;
    for raw in [
        typed,
        ticket(43, true),
        unknown_field,
        unknown_kind,
        object_kind,
        absent_generation,
        null_target,
        null_generation,
        missing_watermark,
    ] {
        let read: Ticket = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), raw);
        assert_eq!(
            serde_json::to_string(&read.key).unwrap(),
            raw["key"].to_string()
        );
        let key = &raw["key"];
        let target = &key["attempt"]["target"];
        let (before, after) = read.key.json_node_counts();
        println!(
            "KEY_NODES kind={} before={before} after={after}",
            key["attempt"]["source"]["kind"]
        );
        assert_eq!(read.key, Key::from(key));
        assert_eq!(read.key.target(), *target);
        assert_eq!(read.key.identity(), key["identity"]);
        assert_eq!(read.key.nonce(), key["attempt"]["nonce"].as_str());
        assert_eq!(read.key.provider(), key["attempt"]["provider"].as_str());
        assert_eq!(read.key.primary(), key["identity"]["primary"].as_u64());
        assert_eq!(read.key.owner(), target["owner"].as_str());
        assert!(read.key.targets(target));
        assert!(!read.key.targets(&json!({"host":"herdr_core"})));
        assert!(read.extra.is_true("any_key"));
        assert_eq!(read.extra.get("future").as_ref(), Some(&raw["future"]));
    }
}
