use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::coord::{Namespace, NativeCheckpoint, Offset, Pane, WrapperCheckpoint};
use super::fold::{LivePane, fold};
use super::judge::Verdict;
use super::plan::{Reads, Refusal, VerifiedCodexInit, verify};
use super::{Evidence, Load, Retirement};
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvidence, BindingRecord, BindingTarget,
};

const CHANNEL: u64 = 77;

fn turn(id: &str, tool: bool) -> Vec<Value> {
    let mut lines = vec![
        json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": id}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "typed in the TUI"}]}}),
    ];
    if tool {
        lines.push(
            json!({"type": "response_item", "payload": {"type": "function_call",
            "id": format!("fc-{id}"), "call_id": format!("c-{id}"), "name": "shell",
            "arguments": "{}"}}),
        );
        lines.push(
            json!({"type": "response_item", "payload": {"type": "function_call_output",
            "call_id": format!("c-{id}"), "output": "ok"}}),
        );
    }
    lines.extend([
        json!({"type": "event_msg", "payload": {"type": "item_completed",
            "item": {"type": "AgentMessage", "id": format!("m-{id}")}}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
            "id": format!("m-{id}"), "content": [{"type": "output_text", "text": "same body"}]}}),
        json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}}),
        json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": id,
            "last_agent_message": "same body"}}),
    ]);
    lines
}

fn quiet() -> Value {
    json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}})
}

fn append(path: &Path, lines: &[Value]) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

fn source(dir: &Path, session: &str, turns: usize) -> SourceId {
    let path = dir.join(format!("{session}.jsonl"));
    append(
        &path,
        &[json!({"type": "session_meta", "payload": {"id": session, "cwd": "/tmp"}})],
    );
    for index in 0..turns {
        append(&path, &turn(&format!("{session}-t{index}"), index % 3 == 0));
    }
    let (dev, ino) = file_identity(&std::fs::metadata(&path).unwrap());
    SourceId {
        session_id: session.into(),
        path,
        dev,
        ino,
    }
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

fn event(seq: u64, pane: (&str, &str), record: BindingRecord) -> BindingEvent {
    BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: ShadowProvider::Codex,
        tmux_session: pane.0.into(),
        execution_nonce: pane.1.into(),
        record,
        committed_at: Utc::now(),
    }
}

fn bind(old: Option<&SourceId>, new: BindingTarget, cause: BindingCause) -> BindingRecord {
    let evidence = BindingEvidence {
        hook_event: "SessionStart".into(),
        received_at: Utc::now(),
        reclaims: false,
    };
    BindingRecord::Bound {
        old: old.cloned(),
        new,
        cause,
        parent_hint: None,
        evidence,
    }
}

/// `S0 Startup` under an ended execution, then `S1 Startup → S2 Clear (Pending) → Resolved S2`
/// on the live one, with an empty named-only source; 33+ turns with tools and repeated bodies.
struct Fixture {
    _dir: tempfile::TempDir,
    sources: [SourceId; 3],
    named: SourceId,
    wrapper: PathBuf,
    events: Vec<BindingEvent>,
    live: Vec<LivePane>,
    checkpoints: Vec<NativeCheckpoint>,
    wrappers: Vec<WrapperCheckpoint>,
    facts: Value,
}

fn pane(tmux: &str, nonce: &str) -> Pane {
    Pane {
        tmux: tmux.into(),
        nonce: nonce.into(),
    }
}

fn native(source: &SourceId, at: u64) -> Offset {
    Offset {
        namespace: Namespace::Native {
            path: source.path.clone(),
            ino: source.ino,
        },
        at,
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let s0 = source(dir.path(), "s0", 4);
    let s1 = source(dir.path(), "s1", 34);
    let s2 = source(dir.path(), "s2", 34);
    append(&s2.path, &[quiet()]);
    let named = source(dir.path(), "named", 0);
    std::fs::write(&named.path, "").unwrap();
    let wrapper = dir.path().join("wrapper.jsonl");
    std::fs::write(&wrapper, vec![b'x'; 500]).unwrap();
    let pending = BindingTarget::Pending {
        payload_session_id: "s2".into(),
        payload_transcript_path: s2.path.clone(),
    };
    let mut clear = bind(Some(&s1), pending, BindingCause::Clear);
    if let BindingRecord::Bound { parent_hint, .. } = &mut clear {
        *parent_hint = Some(s0.clone());
    }
    let events = vec![
        event(
            1,
            ("a", "n0"),
            bind(
                None,
                BindingTarget::Source(s0.clone()),
                BindingCause::Startup,
            ),
        ),
        event(
            2,
            ("a", "n1"),
            bind(
                Some(&named),
                BindingTarget::Source(s1.clone()),
                BindingCause::Startup,
            ),
        ),
        event(3, ("a", "n1"), clear),
        event(
            4,
            ("a", "n1"),
            BindingRecord::Resolved {
                resolves_seq: 3,
                source: s2.clone(),
            },
        ),
    ];
    let live = vec![LivePane {
        pane: pane("a", "n1"),
        output_path: s2.path.clone(),
        relay_output_path: Some(wrapper.clone()),
    }];
    let checkpoints = vec![checkpoint(
        &s2,
        pane("a", "n1"),
        4,
        len(&s2.path) - quiet_len(),
    )];
    let wrappers = vec![wrapped(&wrapper, pane("a", "n1"), 500)];
    let clear: serde_json::Map<String, Value> = super::Obligation::ALL
        .iter()
        .map(|kind| (super::judge::snake(kind), json!("clear")))
        .collect();
    let facts = json!({
        "channel": CHANNEL, "provider": "codex", "runtime_kind": "codex_tui", "role": "gateway",
        "store": "fresh", "candidate": "pending", "discovery": "complete", "recovery": "complete",
        "obligations": clear, "anchor": {"status": "latest", "id": 900},
    });
    Fixture {
        _dir: dir,
        sources: [s0, s1, s2],
        named,
        wrapper,
        events,
        live,
        checkpoints,
        wrappers,
        facts,
    }
}

fn quiet_len() -> u64 {
    format!("{}\n", quiet()).len() as u64
}

fn checkpoint(source: &SourceId, pane: Pane, proof_seq: u64, at: u64) -> NativeCheckpoint {
    NativeCheckpoint {
        channel: CHANNEL,
        pane,
        proof_seq,
        session: source.session_id.clone(),
        path: source.path.clone(),
        ino: source.ino,
        cursor: native(source, at),
    }
}

fn wrapped(path: &Path, pane: Pane, floor: u64) -> WrapperCheckpoint {
    let ino = file_identity(&std::fs::metadata(path).unwrap()).1;
    let namespace = Namespace::Wrapper {
        path: path.into(),
        ino,
        generation: 3,
    };
    let at = |at| Offset {
        namespace: namespace.clone(),
        at,
    };
    WrapperCheckpoint {
        channel: CHANNEL,
        pane,
        namespace: namespace.clone(),
        eof: 500,
        cursor: at(500),
        floor: at(floor),
        backlog: Load::Clear,
    }
}

impl Fixture {
    fn verify(&self) -> Result<VerifiedCodexInit, Refusal> {
        let facts: Evidence = serde_json::from_value(self.facts.clone()).unwrap();
        let reads = Reads {
            events: &self.events,
            live: &self.live,
            checkpoints: &self.checkpoints,
            wrappers: &self.wrappers,
        };
        verify(facts, reads)
    }

    /// The codes the evaluator refused the plan with.
    fn refused(&self) -> Vec<String> {
        match self.verify() {
            Err(Refusal::Judged(judgment)) if judgment.boundary == Verdict::Refused => {
                judgment.refused.into_iter().collect()
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

fn hash(path: &Path) -> String {
    hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
}

#[test]
fn only_the_last_turns_own_completion_closes_the_current_source() {
    let start =
        |id: &str| json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": id}});
    let close = |kind: &str, id: Option<&str>| json!({"type": "event_msg", "payload": {"type": kind, "turn_id": id}});
    let announce = json!({"type": "event_msg", "payload": {"type": "item_completed",
        "item": {"type": "AgentMessage", "id": "unsealed"}}});
    let call = json!({"type": "response_item", "payload": {"type": "function_call",
        "id": "fc-open", "call_id": "c-open", "name": "shell", "arguments": "{}"}});
    let cases: Vec<(&str, Vec<Value>)> = vec![
        (
            "another turn's completion",
            vec![start("x"), close("task_complete", Some("y"))],
        ),
        (
            "an unnamed abort",
            vec![start("x"), close("turn_aborted", None)],
        ),
        (
            "an unsealed announcement",
            vec![start("x"), announce, close("task_complete", Some("x"))],
        ),
        (
            "an unanswered tool call",
            vec![start("x"), call, close("task_complete", Some("x"))],
        ),
        ("a new start", vec![start("x")]),
    ];
    for (case, records) in cases {
        let mut fixture = fixture();
        append(&fixture.sources[2].path, &records);
        fixture.checkpoints[0].cursor.at = len(&fixture.sources[2].path);
        assert!(
            fixture.refused().contains(&"current.turn_open".to_owned()),
            "{case}"
        );
    }
    let mut named_abort = fixture();
    let records = [start("x"), close("turn_aborted", Some("x"))];
    append(&named_abort.sources[2].path, &records);
    named_abort.checkpoints[0].cursor.at = len(&named_abort.sources[2].path);
    assert!(named_abort.verify().is_ok());
    let malformed = fixture();
    append(&malformed.sources[1].path, &[json!("not an object")]);
    assert!(
        malformed
            .refused()
            .contains(&"retired.prefix_malformed".to_owned())
    );
}
