#![cfg(test)]

use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;

use crate::services::tui_o::store::agy_spool::AgyReservation;

use super::*;

const AGENT: &str = r#"#!/usr/bin/env python3
import json
import pathlib
import sqlite3
import sys

assert sys.argv[1:] == ['acp', '--dangerously-skip-permissions', '--app-data-dir', 'antigravity-acp']
session = '7c9e6679-7425-40de-944b-e07fc1f90ae7'
conversations = pathlib.Path.home() / '.gemini/antigravity-acp/conversations'

def send(**fields):
    print(json.dumps(dict(jsonrpc='2.0', **fields)), flush=True)

first = True
for line in sys.stdin:
    request = json.loads(line)
    method = request['method']
    if method == 'initialize':
        result = dict(protocolVersion=1, agentCapabilities={})
    elif method == 'session/new':
        conversations.mkdir(parents=True)
        db = sqlite3.connect(conversations / (session + '.db'))
        db.execute('CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)')
        result = dict(sessionId=session)
    else:
        assert method == 'session/prompt' and request['params']['sessionId'] == session
        assert request['params']['prompt'][0]['text'] == ('first' if first else 'next')
        content = 'provider error text' if first else 'normal reply'
        if first:
            with db:
                db.execute('INSERT INTO steps VALUES (0, 17, ?)', (b'UNAVAILABLE (code 503): Upstream unavailable.',))
        first = False
        send(method='session/update', params=dict(sessionId=session, update=dict(
            sessionUpdate='agent_message_chunk', content=dict(type='text', text=content))))
        result = dict(stopReason='end_turn')
    send(id=request['id'], result=result)
"#;

#[test]
fn only_the_current_acp_prompt_error_step_fails_its_turn() {
    let root = tempfile::tempdir().unwrap();
    let program = root.path().join("agy");
    std::fs::write(&program, AGENT).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let launch = Launch {
        program,
        resolution: None,
        args: [
            "acp",
            "--dangerously-skip-permissions",
            "--app-data-dir",
            "antigravity-acp",
        ]
        .map(str::to_owned)
        .to_vec(),
        cwd: root.path().into(),
        env: vec![("HOME".into(), root.path().to_str().unwrap().into())],
        unset_env: vec!["GEMINI_HOME".into(), "GEMINI_CLI_HOME".into()],
    };
    let handle = actor::spawn(None, QUICK_CANCEL);
    let submit = |id, prompt: &'static str| {
        let root = root.path().to_owned();
        let launch = launch.clone();
        let handle = handle.clone();
        join_within(
            std::thread::spawn(move || {
                let reservation = AgyReservation {
                    destination: 41,
                    logical_channel: 41,
                    message: id,
                    nonce: uuid::Uuid::new_v4(),
                    session_key: "discord:41",
                    writer_generation: NonZeroU64::MIN,
                    resume: None,
                };
                let mut spool = AgySpool::reserve(&root, reservation).unwrap();
                let (sender, stream) = channel();
                let request = TurnRequest {
                    turn: id,
                    launch,
                    text: prompt.into(),
                    model: None,
                    system: None,
                    uuid_session: true,
                    events: channel().0,
                };
                let outputs = turn::Outputs {
                    sender,
                    spool: Some(&mut spool),
                    shared_session: None,
                    cancel: None,
                    conversation: None,
                };
                assert_eq!(turn::drive(&handle, request, outputs), Ok(()));
                let rows = std::fs::read_to_string(
                    root.join(format!("o_store/41/agy/v1/{id}/0000.jsonl")),
                )
                .unwrap();
                let outcomes = rows.lines().filter_map(|line| {
                    let row: serde_json::Value = serde_json::from_str(line).unwrap();
                    let kind = row["kind"].as_str().unwrap();
                    matches!(kind, "failed" | "done").then(|| kind.to_owned())
                });
                (
                    stream.try_iter().collect::<Vec<_>>(),
                    outcomes.collect::<Vec<_>>(),
                )
            }),
            WAIT_CAP,
        )
    };

    let (first, failed) = submit(1, "first");
    assert!(
        matches!(
            first.as_slice(),
            [StreamMessage::Text { content }, StreamMessage::Error { message, .. }]
                if content == "provider error text" && message == "Upstream unavailable."
        ),
        "{first:?}"
    );
    assert_eq!(failed, ["failed"]);

    let (next, completed) = submit(2, "next");
    assert!(
        matches!(
            next.as_slice(),
            [StreamMessage::Text { content }, StreamMessage::Done { result, .. }]
                if content == "normal reply" && result == content
        ),
        "{next:?}"
    );
    assert_eq!(completed, ["done"]);
}
