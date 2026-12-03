use super::*;
use crate::services::tui_o::shadow::SourceId;
use serde_json::{Value, json};

const CHANNEL: u64 = 8063;

fn record(value: &Value) -> CapturedRecord {
    let line = serde_json::to_vec(value).unwrap();
    CapturedRecord {
        start: 0,
        end: line.len() as u64 + 1,
        line,
    }
}

fn question(id: &str) -> Value {
    json!({"type":"event_msg", "payload":{"type":"item_completed",
        "item":{"type":"AgentMessage", "id":id, "phase":"final_answer",
            "delivery":"async", "questions":[{"title":"Which scope?", "options":["One","Two"]}]}}})
}

fn announcement(id: &str) -> Value {
    json!({"type":"event_msg", "payload":{"type":"item_completed",
        "item":{"type":"AgentMessage", "id":id}}})
}

fn body(id: &str, text: &str) -> Value {
    json!({"type":"response_item", "payload":{"type":"message",
        "role":"assistant", "id":id, "content":[{"type":"output_text", "text":text}]}})
}

fn key(id: &str, kind: UnitKind) -> UnitKey {
    UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Codex,
        native_key: id.into(),
        kind,
    }
}

fn derive(deriver: &mut UnitDeriver, value: &Value, version: u32) -> Vec<Derived> {
    deriver.derive_with_version(&record(value), version)
}

#[test]
fn async_question_does_not_leave_an_unsealed_body_in_old_spool_versions() {
    for version in 2..=7 {
        for id in ["call_question", "native-question-without-call-prefix"] {
            let value = question(id);
            assert_eq!(
                classify_with_version(ShadowProvider::Codex, &value, version),
                [RecordFact::Announced(id.into(), UnitKind::Body)],
                "public classifier v{version}"
            );
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
            assert!(derive(&mut deriver, &value, version).is_empty());
            assert!(
                !deriver.has_unsealed(),
                "a completed async question has no later Body record: v{version} {id}"
            );
        }
    }
}
