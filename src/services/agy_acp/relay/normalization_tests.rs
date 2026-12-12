use serde_json::{Value, json};
use uuid::Uuid;

use super::{Action, Direction, Header, Prefix, Record, Relay};
use crate::services::agy_acp::rpc::{self, Inbound};
use crate::services::agy_acp::wire::{self, StopReason, Update};
use crate::services::tui_o::writer::agy_delivery::hash;

fn record(messages: &[Value]) -> (tempfile::TempDir, Prefix) {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("relay");
    let header = Header::new(41, Uuid::new_v4(), "test".into());
    let relay = Relay::create(&dir, header.clone()).unwrap();
    let mut state = relay.state.0.lock().unwrap();
    let epoch = state.attach(header.clone()).unwrap().0.epoch;
    for message in messages {
        let mut raw = Vec::new();
        rpc::write_line(&mut raw, message).unwrap();
        if message.get("method").is_some() && message.get("id").is_some() {
            let key = message["id"].to_string();
            let cause = state.intent(epoch, json!({"input":key})).unwrap().start;
            let accepted = state
                .accept(
                    epoch,
                    Action {
                        cause,
                        members: vec![key.clone()],
                        key,
                        direction: Direction::Request,
                        rpc_id: Some(message["id"].clone()),
                        raw,
                    },
                )
                .unwrap();
            state
                .append(Record::WriteResult {
                    accepted_start: accepted.start,
                    complete: true,
                })
                .unwrap();
        } else {
            state.append(Record::Inbound { raw }).unwrap();
        }
    }
    (tmp, Prefix::open(&dir, &header).unwrap())
}

fn prompt(id: u64) -> Value {
    rpc::request(id, "session/prompt", wire::prompt_params("s", "question"))
}

fn update(data: Value) -> Value {
    rpc::notification("session/update", json!({"sessionId":"s","update":data}))
}

fn chunk(kind: &str, text: &str) -> Value {
    update(json!({"sessionUpdate":kind,"content":{"type":"text","text":text}}))
}

fn done(id: u64) -> Value {
    rpc::response(&json!(id), json!({"stopReason":"end_turn"}))
}

fn read(prefix: &mut Prefix) -> (String, Vec<Update>, StopReason) {
    let mut body = String::new();
    let mut updates = Vec::new();
    let mut executing = Default::default();
    let end = prefix.durable_end().unwrap();
    while let Some(entry) = prefix.next_until(end).unwrap() {
        let Record::Inbound { raw } = entry.record else {
            continue;
        };
        match rpc::parse(&raw).unwrap() {
            Inbound::Notification { method, params } if method == "session/update" => {
                match wire::parse_update(&params, "s", &mut executing) {
                    Some(Update::Text(text)) => body.push_str(&text),
                    None | Some(Update::Other) => {}
                    Some(event) => updates.push(event),
                }
            }
            Inbound::Response {
                outcome: Ok(result),
                ..
            } => {
                return (body, updates, wire::parse_stop_reason(&result));
            }
            _ => {}
        }
    }
    panic!("missing prompt response")
}

#[test]
fn acp_thought_text_survives_without_entering_reply_body() {
    let (_tmp, mut prefix) = record(&[
        prompt(1),
        chunk("agent_thought_chunk", "먼저 "),
        chunk("agent_message_chunk", "답"),
        chunk("agent_thought_chunk", "검토"),
        chunk("agent_message_chunk", "변"),
        done(1),
        prompt(2),
        chunk("agent_thought_chunk", "생각만"),
        done(2),
    ]);
    let (body, thoughts, _) = read(&mut prefix);
    assert_eq!(body, "답변");
    assert_eq!(hash(&body), hash("답변"));
    let (empty, _, _) = read(&mut prefix);
    assert!(empty.trim().is_empty());
    assert_ne!(
        thoughts[0], thoughts[1],
        "different thought texts collapsed"
    );
}

#[test]
fn acp_partial_tool_update_preserves_identity_and_metadata() {
    let (_tmp, mut prefix) = record(&[
        prompt(1),
        update(
            json!({"sessionUpdate":"tool_call","toolCallId":"a","title":"Run","kind":"execute",
            "status":"pending","rawInput":{"CommandLine":"cargo test","other":"omit-input"}}),
        ),
        update(
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"in_progress",
            "locations":[{"path":"src/lib.rs","line":7}]}),
        ),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"a",
            "rawOutput":{"exitCode":1,"combinedOutput":"omit-output"}})),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"})),
        update(
            json!({"sessionUpdate":"tool_call","toolCallId":"b","kind":"read","status":"in_progress"}),
        ),
        done(1),
    ]);
    let (_, tools, _) = read(&mut prefix);
    assert!(
        tools.iter().any(|tool| matches!(tool, Update::ToolResult {
        id: Some(id), is_error: true, ..
    } if id == "a")),
        "lost exit code from partial update"
    );
}

#[test]
fn acp_usage_is_scoped_to_current_turn_and_not_terminal() {
    let (_tmp, mut prefix) = record(&[
        prompt(1),
        update(json!({"sessionUpdate":"usage_update","used":1,"size":100})),
        chunk("agent_message_chunk", "after usage"),
        update(json!({"sessionUpdate":"usage_update","used":24,"size":100,
            "cost":{"amount":0.25,"currency":"USD"}})),
        rpc::response(
            &json!(1),
            json!({"stopReason":"end_turn",
            "usage":{"inputTokens":4,"outputTokens":5,"totalTokens":9,"thoughtTokens":2}}),
        ),
        prompt(2),
        chunk("agent_message_chunk", "next"),
        done(2),
    ]);
    let (body, first, stop) = read(&mut prefix);
    assert_eq!(body, "after usage");
    assert_eq!(stop, StopReason::EndTurn);
    let (body, second, _) = read(&mut prefix);
    assert_eq!(body, "next");
    assert!(second.is_empty());
    assert_ne!(first, second, "turn with usage collapsed into one without");
}
