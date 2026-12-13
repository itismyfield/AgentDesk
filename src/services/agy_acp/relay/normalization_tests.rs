use serde_json::{Value, json};
use uuid::Uuid;

use super::output::{Activity, SessionOutput, StopReason, TurnOutput};
use super::{Action, Direction, Header, Prefix, Record, Relay};
use crate::services::agy_acp::{rpc, wire};
use crate::services::tui_o::writer::agy_delivery::hash;

struct Recording {
    relay: Relay,
    epoch: u64,
    prefix: Prefix,
    output: SessionOutput<'static>,
    _tmp: tempfile::TempDir,
}

impl Recording {
    fn new() -> Self {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let dir = tmp.path().join("relay");
        let header = Header::new(41, Uuid::new_v4(), "test".into());
        let relay = Relay::create(&dir, header.clone()).unwrap();
        let epoch = relay
            .state
            .0
            .lock()
            .unwrap()
            .attach(header.clone())
            .unwrap()
            .0
            .epoch;
        Self {
            relay,
            epoch,
            prefix: Prefix::open(&dir, &header).unwrap(),
            output: SessionOutput::new("s"),
            _tmp: tmp,
        }
    }

    fn append(&mut self, messages: &[Value]) -> &TurnOutput {
        let mut state = self.relay.state.0.lock().unwrap();
        let epoch = self.epoch;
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
        drop(state);
        let end = self.prefix.durable_end().unwrap();
        while let Some(entry) = self.prefix.next_until(end).unwrap() {
            self.output.observe(&entry);
        }
        &self.output.turn
    }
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

#[test]
fn acp_thought_text_survives_without_entering_reply_body() {
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        chunk("agent_thought_chunk", "먼저 "),
        chunk("agent_message_chunk", "답"),
        chunk("agent_thought_chunk", "검토"),
        chunk("agent_message_chunk", "변"),
        done(1),
    ]);
    assert_eq!(turn.body, "답변");
    assert_eq!(hash(&turn.body), hash("답변"));
    assert_eq!(
        turn.activity,
        [
            (0, Activity::Thought("먼저 ".into())),
            ("답".len(), Activity::Thought("검토".into())),
        ]
    );
    let empty = log.append(&[prompt(2), chunk("agent_thought_chunk", "생각만"), done(2)]);
    assert!(empty.body.trim().is_empty());
    assert_eq!(empty.activity, [(0, Activity::Thought("생각만".into()))]);
}

#[test]
fn acp_partial_tool_update_preserves_identity_and_metadata() {
    let mut log = Recording::new();
    let first = log.append(&[
        prompt(1),
        update(
            json!({"sessionUpdate":"tool_call","toolCallId":"a","title":"Run","kind":"execute",
            "status":"pending","rawInput":{"CommandLine":"cargo test","other":"omit-input"}}),
        ),
    ]);
    assert_eq!(first.tools["a"].status.as_deref(), Some("pending"));
    let progress = log.append(&[update(json!({
        "sessionUpdate":"tool_call_update","toolCallId":"a","status":"in_progress",
        "locations":[{"path":"src/lib.rs","line":7}]
    }))]);
    assert_eq!(progress.tools["a"].status.as_deref(), Some("in_progress"));
    let turn = log.append(&[
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"a",
            "rawOutput":{"exitCode":1,"combinedOutput":"omit-output"}})),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"})),
        update(json!({"sessionUpdate":"tool_call","toolCallId":"b","kind":"read","status":"in_progress"})),
        done(1),
    ]);
    assert_eq!(
        turn.activity,
        [
            (0, Activity::Tool("a".into())),
            (0, Activity::Tool("b".into()))
        ]
    );
    let a = &turn.tools["a"];
    assert_eq!(a.title.as_deref(), Some("Run"));
    assert_eq!(a.kind.as_deref(), Some("execute"));
    assert_eq!(a.command.as_deref(), Some("cargo test"));
    assert_eq!(a.locations[0].path, "src/lib.rs");
    assert_eq!(a.locations[0].line, Some(7));
    assert_eq!(a.status.as_deref(), Some("failed"));
    assert_eq!(a.exit_code, Some(1));
    assert_eq!(turn.tools["b"].status.as_deref(), Some("in_progress"));
    assert!(!format!("{turn:?}").contains("omit-"));
    let next = log.append(&[
        prompt(2),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed"})),
        done(2),
    ]);
    assert!(next.tools.is_empty() && next.activity.is_empty());
}

#[test]
fn acp_usage_is_scoped_to_current_turn_and_not_terminal() {
    let options = |id: &str| {
        json!([{"id":"model","type":"select","currentValue":id,
        "options":[{"group":"family","options":[{"value":"one","name":"First"}]}]}])
    };
    let mut log = Recording::new();
    let open = log.append(&[
        rpc::request(10, "session/new", wire::new_session_params("/w", None)),
        rpc::response(
            &json!(10),
            json!({"sessionId":"s","configOptions":options("one")}),
        ),
        prompt(1),
        update(json!({"sessionUpdate":"usage_update","used":1,"size":100})),
    ]);
    assert!(open.responses.is_empty());
    assert_eq!(open.usage.as_ref().unwrap().used, 1);
    assert_eq!(open.model.as_ref().unwrap().name.as_deref(), Some("First"));
    let turn = log.append(&[
        prompt(3),
        done(3),
        chunk("agent_message_chunk", "after usage"),
        update(json!({"sessionUpdate":"config_option_update","configOptions":options("two")})),
        update(json!({"sessionUpdate":"usage_update","used":24,"size":100,
            "cost":{"amount":0.25,"currency":"USD"}})),
        update(json!({"sessionUpdate":"usage_update","used":99,"size":0})),
        rpc::notification(
            "session/update",
            json!({"sessionId":"other",
            "update":{"sessionUpdate":"usage_update","used":99,"size":100}}),
        ),
        rpc::response(
            &json!(1),
            json!({"stopReason":"end_turn",
            "usage":{"inputTokens":4,"outputTokens":5,"totalTokens":9,"thoughtTokens":2}}),
        ),
        update(json!({"sessionUpdate":"usage_update","used":77,"size":100})),
    ]);
    assert_eq!(turn.body, "after usage");
    assert_eq!(turn.responses.len(), 2);
    assert_eq!(turn.model.as_ref().unwrap().id, "two");
    let context = turn.usage.as_ref().unwrap();
    assert_eq!((context.used, context.size), (24, 100));
    let cost = context.cost.as_ref().unwrap();
    assert_eq!((cost.amount, cost.currency.as_str()), (0.25, "USD"));
    let (stop, usage) = &turn.responses[&1];
    assert_eq!(stop, &StopReason::EndTurn);
    let usage = usage.as_ref().unwrap();
    assert_eq!((usage.total_tokens, usage.thought_tokens), (9, Some(2)));
    let next = log.append(&[prompt(2), chunk("agent_message_chunk", "next"), done(2)]);
    assert_eq!(next.body, "next");
    assert!(next.usage.is_none());
    assert_eq!(next.responses.len(), 1);
    assert!(next.responses[&2].1.is_none());
    assert_eq!(next.model.as_ref().unwrap().id, "two");
}

#[test]
fn agy_completed_footer_matches_shared_tui_format() {
    use crate::services::tui_o::store::agy_delivery::{Seal, Terminal, TurnKey};
    use crate::services::tui_o::writer::agy_delivery::Plan;
    use crate::services::turn_summary_line::{Footer, Model, Outcome, render};
    use std::num::NonZeroU64;

    let model = |id: &str| {
        update(
            json!({"sessionUpdate":"config_option_update","configOptions":[{
                "id":"model","type":"select","currentValue":id,
                "options":[{"value":"one","name":"First"}]
            }]}),
        )
    };
    let usage = |used: u64, size: u64| {
        update(json!({"sessionUpdate":"usage_update","used":used,"size":size}))
    };
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        model("one"),
        chunk("agent_message_chunk", "answer"),
        usage(1, 100),
        usage(2, 3),
        usage(90, 0),
        update(json!({"sessionUpdate":"usage_update","used":-1,"size":100})),
        rpc::notification(
            "session/update",
            json!({"sessionId":"other",
            "update":{"sessionUpdate":"usage_update","used":99,"size":100}}),
        ),
        done(1),
        model("two"),
        usage(77, 100),
    ]);
    let started = Some("2026-12-31T14:59:59Z".parse().unwrap());
    let ended = Some("2026-12-31T15:00:01Z".parse().unwrap());
    let expected = render(
        Outcome::Completed,
        Footer {
            elapsed_ms: Some(2000),
            started,
            ended,
            model: Model {
                name: Some("First"),
                ..Model::default()
            },
            context_pct: Some(66),
            ..Footer::default()
        },
    );
    assert_eq!(expected, "-# ⏱️ 2초 (01/01 00:00) · First · 📦 66%");
    assert_eq!(turn.model.as_ref().unwrap().id, "one");
    let context = turn.usage.as_ref().unwrap();
    assert_eq!((context.used, context.size), (2, 3));
    let plan = Plan::derive(
        Seal {
            key: TurnKey {
                destination: NonZeroU64::new(41).unwrap(),
                id: NonZeroU64::new(1).unwrap(),
                nonce: Uuid::new_v4(),
            },
            last_seq: 1,
            terminal: Terminal::Done {
                conversation: Uuid::new_v4(),
                body: turn.body.clone(),
                sha256: hash(&turn.body),
                split_version: 1,
            },
        },
        None,
    )
    .unwrap();
    assert_eq!(plan.footer.payload, expected);
}
