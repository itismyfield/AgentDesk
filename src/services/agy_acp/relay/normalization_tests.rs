use serde_json::{Value, json};
use uuid::Uuid;

use super::output::{Activity, RenderedActivity, SessionOutput, StopReason, TurnOutput};
use super::{Action, Direction, Header, Prefix, Record, Relay};
use crate::services::agy_acp::{rpc, wire};
use crate::services::tui_o::writer::agy_delivery::hash;
use crate::services::turn_summary_line::Outcome;

pub(super) static READ_BYTES: std::sync::Mutex<std::collections::BTreeMap<Uuid, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

impl Drop for super::journal::Scan {
    fn drop(&mut self) {
        if let Some(bytes) = READ_BYTES.lock().unwrap().get_mut(&self.0.log_id) {
            *bytes += self.0.end;
        }
    }
}

impl TurnOutput {
    fn render_activity(&self, finished: bool) -> Vec<RenderedActivity> {
        self.render_with_speech(
            finished,
            &Default::default(),
            |_, _| true,
            |_, _, _| Vec::new(),
        )
    }
}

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
        let header = Header::new(41, Uuid::new_v4(), "test".into());
        let base = tmp.path().join("ar").join(header.log_id.to_string());
        std::fs::create_dir_all(&base).unwrap();
        let dir = base.join("relay");
        let relay = Relay::create(&dir, header.clone()).unwrap();
        let epoch = relay
            .state
            .0
            .lock()
            .unwrap()
            .attach(header.clone(), true)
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
        self.append_as(messages, "foreground")
    }

    fn append_as(&mut self, messages: &[Value], class: &str) -> &TurnOutput {
        let mut state = self.relay.state.0.lock().unwrap();
        let epoch = self.epoch;
        for message in messages {
            let mut raw = serde_json::to_vec(message).unwrap();
            raw.push(b'\n');
            if message.get("method").is_some() && message.get("id").is_some() {
                let id = &message["id"];
                let key = if message["method"] == "session/prompt" {
                    format!("{class}-prompt:{id}")
                } else {
                    id.to_string()
                };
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
                        unsent: false,
                    })
                    .unwrap();
            } else {
                state
                    .append(Record::Inbound {
                        tool_images: Value::Null,
                        raw,
                        terminal_at: None,
                    })
                    .unwrap();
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

fn read(id: &str, path: &std::path::Path) -> [Value; 2] {
    [
        update(json!({"sessionUpdate":"tool_call","toolCallId":id,
            "kind":"read","status":"in_progress"})),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":id,
            "kind":"read","status":"completed","locations":[{"path":path}]})),
    ]
}

pub(crate) fn repeated_image_reads(png: &[u8]) -> TurnOutput {
    let mut log = Recording::new();
    let path = log._tmp.path().join("read.png");
    std::fs::write(&path, png).unwrap();
    log.append(&[prompt(1)]);
    let text = log._tmp.path().join("notes.txt");
    std::fs::write(&text, "notes").unwrap();
    log.append(&read("notes", &text));
    for id in ["first", "second"] {
        log.append(&read(id, &path));
    }
    log.append(&[done(1)]);
    log.output.turn
}

#[test]
fn agy_completed_read_retains_only_valid_images_after_journal_reopen() {
    use crate::services::discord::outbound::image_format::MAX_IMAGE_BYTES;
    use crate::services::tui_o::writer::tool_images::{ImageBody, recorded};

    let mut log = Recording::new();
    let root = log._tmp.path();
    let image = root.join("picture.bin");
    let text = root.join("text.png");
    let large = root.join("large.png");
    let missing = root.join("missing.png");
    let png = b"\x89PNG\r\n\x1a\ncompletion";
    std::fs::write(&image, png).unwrap();
    std::fs::write(&text, b"plain text").unwrap();
    std::fs::write(&large, png).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(MAX_IMAGE_BYTES as u64 + 1)
        .unwrap();
    log.append(&[prompt(1)]);
    for (id, path) in [
        ("picture", &image),
        ("text", &text),
        ("large", &large),
        ("missing", &missing),
    ] {
        log.append(&read(id, path));
    }
    std::fs::remove_file(image).unwrap();
    let turn = log.append(&[chunk("agent_message_chunk", "continued"), done(1)]);
    assert_eq!(turn.body, "continued");
    let cards = turn.render_activity(true);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].payload.matches('✓').count(), 4);

    let mut journal = Prefix::open(&log.relay.dir, &log.relay.header).unwrap();
    let end = journal.durable_end().unwrap();
    let mut images = Vec::new();
    while let Some(entry) = journal.next_until(end).unwrap() {
        if let Record::Inbound { tool_images, .. } = entry.record {
            images.extend(recorded(&tool_images));
        }
    }
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].call_id, "picture");
    assert!(
        matches!(&images[0].body, ImageBody::Inline { media_type, bytes, .. }
        if media_type == "image/png" && bytes.as_slice() == png)
    );
}

#[test]
fn agy_reading_a_user_upload_keeps_no_image_to_repost() {
    let mut log = Recording::new();
    let root = log._tmp.path().to_path_buf();
    let runtime = root.join("runtime");
    let uploads = runtime.join("discord_uploads/41");
    let bundle = runtime.join("portable_attachments/bundle-fixture");
    let project = root.join("project/runtime/discord_uploads/41");
    for dir in [&uploads, &bundle, &project] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let linked = root.join("linked");
    std::os::unix::fs::symlink(&uploads, &linked).unwrap();
    log.append(&[prompt(1)]);
    for (id, path) in [
        ("retained", uploads.join("shot.png")),
        ("linked", linked.join("shot.png")),
        ("portable", bundle.join("41-0-fixture.png")),
        ("made", uploads.join("../../made.png")),
        ("project", project.join("generated.png")),
    ] {
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nphoto").unwrap();
        log.append(&read(id, &path));
    }
    let tools = log.output.turn.tools.iter();
    let kept = tools.filter(|(_, tool)| !tool.images.is_empty());
    let kept: Vec<_> = kept.map(|(id, _)| id.as_str()).collect();
    assert_eq!(kept, ["made", "project"]);
}

#[test]
fn recorded_stop_rejects_foreign_identity_and_never_retires_the_next_prompt() {
    use super::cancel::{PromptStop, PromptStopProgress};

    let mut log = Recording::new();
    log.append(&[prompt(1)]);
    log.append_as(&[prompt(3)], "steering");
    let mut first = PromptStop {
        header: log.relay.header.clone(),
        epoch: log.epoch,
        id: 1,
        key: "foreground-prompt:1".into(),
        force: false,
    };
    {
        let mut state = log.relay.state.0.lock().unwrap();
        let end = state.log.end();
        for bad in [
            PromptStop {
                epoch: first.epoch + 1,
                ..first.clone()
            },
            PromptStop {
                key: "different-turn".into(),
                ..first.clone()
            },
            PromptStop {
                header: Header {
                    execution_nonce: Uuid::new_v4(),
                    ..first.header.clone()
                },
                ..first.clone()
            },
        ] {
            assert!(matches!(
                state.stop_prompt(&bad).unwrap(),
                PromptStopProgress::Rejected
            ));
        }
        assert_eq!(state.log.end(), end);
        assert!(matches!(
            state.stop_prompt(&first).unwrap(),
            PromptStopProgress::Accepted
        ));
        let once = state.log.end();
        assert!(matches!(
            state.stop_prompt(&first).unwrap(),
            PromptStopProgress::Accepted
        ));
        assert_eq!(state.log.end(), once);
    }
    log.append(&[done(1), done(3), prompt(2)]);
    first.force = true;
    let mut state = log.relay.state.0.lock().unwrap();
    let end = state.log.end();
    assert!(matches!(
        state.stop_prompt(&first).unwrap(),
        PromptStopProgress::Rejected
    ));
    assert_eq!(state.finish_prompt_stop(&first, true), Some(false));
    assert!(!state.progress.borrow().retiring);
    assert_eq!(state.log.end(), end);

    let second = PromptStop {
        id: 2,
        key: "foreground-prompt:2".into(),
        ..first
    };
    assert!(matches!(
        state.stop_prompt(&second).unwrap(),
        PromptStopProgress::Writing(_)
    ));
    assert_eq!(state.finish_prompt_stop(&second, false), None);
    assert!(!state.progress.borrow().retiring);
    assert_eq!(state.finish_prompt_stop(&second, true), Some(true));
    assert!(state.progress.borrow().retiring);
}

#[test]
fn recorded_approval_replays_only_the_exact_written_prompt() {
    use super::output::{RecordedTerminal, prompt_action, prompt_intent, recorded_prompt};
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use std::num::NonZeroU64;

    let mut log = Recording::new();
    log.append(&[prompt(1), chunk("agent_message_chunk", "previous"), done(1)]);
    let key = TurnKey {
        destination: NonZeroU64::new(41).unwrap(),
        id: NonZeroU64::new(9).unwrap(),
        nonce: Uuid::new_v4(),
    };
    let session = Uuid::new_v4();
    let model = |id| json!([{"id":"model","type":"select","currentValue":id}]);
    log.append(&[
        rpc::request(10, "session/new", wire::new_session_params("/w", None)),
        rpc::response(
            &json!(10),
            json!({"sessionId":session,"configOptions":model("initial")}),
        ),
        rpc::request(11, "session/resume", json!({"sessionId":session})),
        rpc::response(&json!(11), json!({"configOptions":model("resumed")})),
        rpc::request(
            12,
            "session/set_config_option",
            json!({"sessionId":session,"configId":"model","value":"explicit"}),
        ),
        rpc::response(&json!(12), json!({"configOptions":model("explicit")})),
        rpc::notification(
            "session/update",
            json!({"sessionId":session,"update":{
                "sessionUpdate":"config_option_update","configOptions":model("latest")
            }}),
        ),
    ]);
    let header = log.relay.header.clone();
    let accepted = {
        let mut state = log.relay.state.0.lock().unwrap();
        let intent = state.intent(log.epoch, prompt_intent(key)).unwrap();
        let mut bytes = serde_json::to_vec(&rpc::request(
            2,
            "session/prompt",
            wire::prompt_params(&session.to_string(), "exact"),
        ))
        .unwrap();
        bytes.push(b'\n');
        state
            .accept(
                log.epoch,
                Action {
                    key: prompt_action(key),
                    cause: intent.start,
                    members: Vec::new(),
                    direction: Direction::Request,
                    rpc_id: Some(json!(2)),
                    raw: bytes,
                },
            )
            .unwrap()
    };
    log.append(&[
        done(99),
        chunk("agent_message_chunk","another conversation"),
        rpc::notification("session/update",json!({"sessionId":session,"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"proof"}}})),
        rpc::notification("session/update",json!({"sessionId":session,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"answer"}}})),
        done(2),
        rpc::notification("session/update",json!({"sessionId":session,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"late"}}})),
    ]);
    assert!(
        recorded_prompt(&log.relay.dir, &header, key)
            .unwrap()
            .is_none()
    );
    let files = [
        log.relay.dir.join(super::journal::LOG),
        log.relay.dir.join("durable-end"),
    ];
    let pending_bytes = files.each_ref().map(|path| std::fs::read(path).unwrap());
    log.relay
        .state
        .0
        .lock()
        .unwrap()
        .append(Record::WriteResult {
            accepted_start: accepted.start,
            complete: true,
            unsent: false,
        })
        .unwrap();
    let restored = recorded_prompt(&log.relay.dir, &header, key)
        .unwrap()
        .unwrap();
    assert_eq!(restored.conversation, session);
    assert_eq!(restored.start, accepted.start);
    assert_eq!(restored.output.body, "answer");
    assert_eq!(restored.output.model.as_ref().unwrap().id, "latest");
    assert_eq!(restored.output.render_activity(true).len(), 1);
    assert!(matches!(
        restored.terminal,
        Some((_, RecordedTerminal::Stop(StopReason::EndTurn)))
    ));
    let refresh = |previous| {
        super::output::PromptReader::read(previous, &log.relay.dir, &header, key, false).unwrap()
    };
    let reader = refresh(None);
    let completed_bytes = files.each_ref().map(|path| std::fs::read(path).unwrap());
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&files[0])
            .unwrap()
            .write_all(&[0; 4])
            .unwrap();
    }
    let reader = refresh(Some(reader));
    assert_eq!(reader.prompt().unwrap().output.body, "answer");
    for (path, bytes) in files.iter().zip(&pending_bytes) {
        std::fs::write(path, bytes).unwrap();
    }
    let reader = refresh(Some(reader));
    assert!(reader.prompt().is_none());
    for (path, bytes) in files.iter().zip(&completed_bytes) {
        std::fs::write(path, bytes).unwrap();
    }
    let reader = refresh(Some(reader));
    assert_eq!(reader.prompt().unwrap().output.body, "answer");
    let rotated = log.relay.dir.join("rotated");
    std::fs::copy(&files[0], &rotated).unwrap();
    std::fs::rename(&rotated, &files[0]).unwrap();
    let reader = refresh(Some(reader));
    assert_eq!(reader.prompt().unwrap().output.body, "answer");
    let foreign = TurnKey {
        nonce: Uuid::new_v4(),
        ..key
    };
    assert!(
        recorded_prompt(&log.relay.dir, &header, foreign)
            .unwrap()
            .is_none()
    );
    std::fs::copy(&files[0], &rotated).unwrap();
    let mut damaged = completed_bytes[0].clone();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(&rotated, damaged).unwrap();
    std::fs::rename(rotated, &files[0]).unwrap();
    assert!(matches!(
        super::output::PromptReader::read(Some(reader), &log.relay.dir, &header, key, false),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData
    ));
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

fn agent(name: &str) -> Recording {
    let mut log = Recording::new();
    let name = format!("@agentclientprotocol/{name}");
    log.append(&[
        rpc::request(90, "initialize", json!({})),
        rpc::response(&json!(90), json!({"agentInfo": {"name": name}})),
    ]);
    log
}

fn said(message: &str, text: &str) -> Value {
    update(
        json!({"sessionUpdate": "agent_message_chunk", "messageId": message,
        "content": {"type": "text", "text": text}}),
    )
}

fn payloads(turn: &TurnOutput) -> Vec<String> {
    let spoken = |ordinal, body_offset, text: &str| {
        vec![RenderedActivity {
            tool_end: None,
            ordinal,
            piece: 0,
            body_offset,
            payload: text.to_owned(),
        }]
    };
    let cards = turn
        .render_with_speech(true, &Default::default(), |_, _| true, spoken)
        .into_iter();
    cards.map(|card| card.payload).collect()
}

#[test]
fn text_segments_split_on_message_id_and_agy_is_unchanged() {
    let frames = [
        prompt(1),
        said("m1", "one "),
        said("m1", "more"),
        said("m2", "two "),
        update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "t", "kind": "execute",
            "title": "ls", "status": "completed", "rawInput": {"command": "ls"}}),
        ),
        said("m2", "three"),
        done(1),
    ];
    for name in ["claude-agent-acp", "codex-acp"] {
        let mut log = agent(name);
        let turn = log.append(&frames);
        assert_eq!(turn.body, "one moretwo three", "{name}");
        assert_eq!(payloads(turn), ["one more", "two ", "-# ▸ Bash  ls  ✓"]);
    }
    let mut log = Recording::new();
    let turn = log.append(&frames);
    assert_eq!(turn.body, "one moretwo three");
    assert_eq!(payloads(turn), ["one more\ntwo ", "-# ▸ Bash  ls  ✓"]);
    assert_eq!(turn.activity[0].0, "one moretwo ".len());
}

#[test]
fn agy_distinct_answer_ids_keep_one_boundary_across_chunks_and_replay() {
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        said("step-10", "QUEUE_10196_"),
        said("step-10", "A_OK"),
        said("empty", ""),
        said("step-12", "QUEUE_10196_B"),
        chunk("agent_message_chunk", "_"),
        said("", "OK"),
        said("step-12", "\n"),
        said("step-14", "셋"),
        said("step-16", "\r\n넷"),
        chunk("agent_thought_chunk", "끝"),
        done(1),
    ]);
    let expected = "QUEUE_10196_A_OK\nQUEUE_10196_B_OK\n셋\r\n넷";
    assert_eq!(payloads(turn)[0], expected);
    let mut replay = SessionOutput::new("s");
    let end = log.prefix.durable_end().unwrap();
    let mut prefix = Prefix::open(&log.relay.dir, &log.relay.header).unwrap();
    while let Some(entry) = prefix.next_until(end).unwrap() {
        replay.observe(&entry);
    }
    assert_eq!(payloads(&replay.turn)[0], expected);
    let next = log.append(&[
        prompt(2),
        said("next", "첫 답"),
        chunk("agent_thought_chunk", "끝"),
        done(2),
    ]);
    assert_eq!(payloads(next)[0], "첫 답");
}

#[test]
fn subagent_text_stays_out_of_the_body() {
    let child = |mut frame: Value| {
        frame["params"]["update"]["_meta"] = json!({"claudeCode": {"parentToolUseId": "task"}});
        frame
    };
    let mut log = agent("claude-agent-acp");
    let turn = log.append(&[
        prompt(1),
        said("m1", "mine"),
        child(said("m9", "not mine")),
        child(chunk("agent_thought_chunk", "nor this")),
        child(update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "t",
            "title": "ls", "status": "in_progress"}),
        )),
        said("m1", " too"),
        done(1),
    ]);
    assert_eq!(turn.body, "mine too");
    assert!(turn.tools.is_empty() && payloads(turn).is_empty());
}

#[test]
fn codex_cards_and_plan_render() {
    let call = |id: &str, kind: &str, title: &str, extra: Value| {
        let mut data = json!({"sessionUpdate": "tool_call", "toolCallId": id, "kind": kind,
            "title": title, "status": "completed"});
        data.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        update(data)
    };
    let plan = |first: &str, second: &str| {
        update(json!({"sessionUpdate": "plan", "entries": [
            {"content": "read the code", "priority": "medium", "status": first},
            {"content": "fix it", "priority": "medium", "status": second}]}))
    };
    let mut log = agent("codex-acp");
    let turn = log.append(&[
        prompt(1),
        plan("in_progress", "pending"),
        call(
            "1",
            "execute",
            "cargo test",
            json!({"rawInput": {"command": "cargo test", "cwd": "/w"}}),
        ),
        call(
            "2",
            "edit",
            "Edit files",
            json!({"locations": [{"path": "/w/src/a.rs"}, {"path": "/w/src/b.rs"}]}),
        ),
        call(
            "3",
            "read",
            "Read file",
            json!({"locations": [{"path": "/w/src/a.rs", "line": 10}]}),
        ),
        call("4", "search", "Search for 'needle' in src", json!({})),
        call(
            "5",
            "other",
            "docs: lookup",
            json!({"rawInput": {"server": "docs", "tool": "lookup", "arguments": {"q": "x"}},
                "_meta": {"is_mcp_tool_call": true}}),
        ),
        plan("completed", "in_progress"),
        done(1),
    ]);
    assert_eq!(
        payloads(turn),
        [
            "-# 할 일 1/2\n-# ✓ read the code\n-# ▸ fix it",
            "-# ▸ Bash  cargo test  ✓",
            "-# ▸ Edit  …/src/a.rs 외 1개  ✓",
            "-# ▸ Read  …/src/a.rs · 10줄부터  ✓",
            "-# ▸ Grep  \"needle\"  ✓",
            "-# ▸ MCP  docs · lookup  ✓",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_relay_whose_group_survives_the_kill_ends_without_a_seal() {
    use std::os::unix::process::ExitStatusExt;

    let began = tokio::time::Instant::now();
    assert!(!super::vanished(|| Ok(true)).await.unwrap());
    assert!(began.elapsed() >= super::GROUP_EXIT);
    let mut alive = 3;
    let gone = super::vanished(|| {
        alive -= 1;
        Ok(alive > 0)
    });
    assert!(gone.await.unwrap());

    for (gone, seals) in [(false, 0), (true, 1)] {
        let mut log = Recording::new();
        let exit = std::process::ExitStatus::from_raw(0);
        let ended = super::record_exit(&log.relay.state, (exit, gone)).await;
        assert_eq!(ended.is_ok(), gone);
        let end = log.prefix.durable_end().unwrap();
        let mut counts = (0, 0);
        while let Some(entry) = log.prefix.next_until(end).unwrap() {
            counts.0 += usize::from(matches!(entry.record, Record::Exit { .. }));
            counts.1 += usize::from(matches!(entry.record, Record::Seal));
        }
        assert_eq!(counts, (1, seals));
    }
}

#[test]
fn acp_activity_preserves_order_and_updates_existing_card_identity() {
    let mut log = Recording::new();
    let live = log
        .append(&[
            prompt(1),
            chunk("agent_thought_chunk", "먼저 "),
            chunk("agent_thought_chunk", "검토"),
            update(json!({
                "sessionUpdate":"tool_call","toolCallId":"one","kind":"execute",
                "status":"in_progress","title":"do not show this title",
                "rawInput":{"CommandLine":"git status","other":"do not show this argument"}
            })),
            chunk("agent_message_chunk", "답"),
            chunk("agent_thought_chunk", "다시"),
        ])
        .render_activity(false);
    let turn = log.append(&[
        chunk("agent_thought_chunk", " 확인"),
        update(json!({
            "sessionUpdate":"tool_call_update","toolCallId":"one","status":"completed",
            "rawOutput":{"exitCode":1,"combinedOutput":"do not show this output"}
        })),
        chunk("agent_message_chunk", "변"),
        done(1),
    ]);
    let sealed = turn.render_activity(true);
    let positions = |activity: &[super::output::RenderedActivity]| {
        activity
            .iter()
            .map(|item| (item.ordinal, item.piece, item.body_offset))
            .collect::<Vec<_>>()
    };
    assert_eq!(positions(&live), [(0, 0, 0), (2, 0, 0)]);
    assert_eq!(
        positions(&sealed),
        [(0, 0, 0), (2, 0, 0), (3, 0, "답".len())]
    );
    assert_eq!(live[0], sealed[0]);
    assert_eq!(sealed[0].payload, "-# 💭 생각\n먼저 검토");
    assert_eq!(live[1].payload, "-# ▸ Bash  git status  ?");
    assert_eq!(sealed[1].payload, "-# ▸ Bash  git status  ✗");
    assert_eq!(sealed[2].payload, "-# 💭 생각\n다시 확인");
    assert_eq!(turn.body, "답변");
    let described = log.append(&[
        prompt(2),
        update(json!({
            "sessionUpdate":"tool_call","toolCallId":"two","kind":"execute","name":"run_command",
            "status":"in_progress","rawInput":{"CommandLine":"# 파일 목록 확인\nls"}
        })),
    ]);
    assert_eq!(
        described.render_activity(false)[0].payload,
        "-# ▸ Bash  파일 목록 확인  ?"
    );
}

fn named_tool(id: &str, name: &str, raw_input: Value) -> Value {
    update(
        json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,
        "title":"private display title","kind":"other","status":"in_progress","rawInput":raw_input}),
    )
}

#[test]
fn agy_tool_lines_append_immediately_in_groups_of_eight() {
    let mut log = Recording::new();
    let file = |n| {
        named_tool(
            &format!("r{n}"),
            "read_file",
            json!({"Path":format!("file{n}.rs")}),
        )
    };
    let first = log.append(&[prompt(1), file(1)]).render_activity(false);
    assert_eq!(first.len(), 1);
    assert!(first[0].payload.contains("file1.rs"));
    log.append(&[named_tool("plan", "update_steps", json!({"steps":[]}))]);
    for n in 2..=10 {
        log.append(&[file(n)]);
    }
    let cards = log
        .append(&[
            update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":"r1","status":"completed"}),
            ),
            chunk("agent_message_chunk", "진행"),
            file(11),
        ])
        .render_activity(false);
    assert_eq!(cards.len(), 3);
    assert_eq!(cards[0].ordinal, first[0].ordinal);
    assert!(cards[0].payload.lines().next().unwrap().ends_with('✓'));
    assert_eq!(cards[0].payload.lines().count(), 8);
    assert!(cards[0].payload.contains("file8.rs"));
    assert_eq!(cards[1].payload.lines().count(), 2);
    assert!(cards[1].payload.contains("file9.rs"));
    assert!(cards[2].payload.contains("file11.rs"));
}

#[test]
fn agy_tool_lines_use_safe_details_from_raw_input() {
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        named_tool("cmd","run_command",json!({"CommandLine":"pwd","toolSummary":"Inspect directory"})),
        named_tool("hash","run_command",json!({"CommandLine":"# 우선 설명\nls","toolSummary":"ignored"})),
        named_tool("read","read_file",json!({"AbsolutePath":"/work/src/lib.rs","StartLine":120,"EndLine":199})),
        named_tool("one","edit_file",json!({"Path":"a.rs","Target":"old","Replacement":"a\nb\nc"})),
        named_tool("many","edit_file",json!({"Path":"b.rs","Edits":[{"Target":"x\ny","Replacement":""},{"Target":"","Replacement":"z"}]})),
        named_tool("masked","run_command",json!({"CommandLine":"cargo test","toolSummary":"Check token usage"})),
        named_tool("large","edit_file",json!({"Path":"c.rs","Target":"x".repeat(300_000),"Replacement":"y"})),
        named_tool("web","search_web",json!({"query":"rust ownership"})),
        done(1),
    ]);
    let text = payloads(turn).join("\n");
    for detail in [
        "Inspect directory",
        "우선 설명",
        "120줄부터 최대 80줄",
        "a.rs (+3 −1)",
        "b.rs (+1 −2)",
        "cargo test",
        "c.rs (+1 −1)",
        "WebSearch  rust ownership",
    ] {
        assert!(text.contains(detail), "{text}");
    }
    assert!(!text.contains("ignored"));
}

#[test]
fn agy_card_edit_file_shows_only_the_safe_target_path() {
    use crate::domain::tool_summary::safe_tool_summary;

    for (name, input) in [
        ("edit_file", r#"{"Path":"/work/src/lib.rs"}"#),
        ("edit_file", r#"{"file_path":"/work/src/lib.rs"}"#),
        ("read_file", r#"{"Path":"/work/src/lib.rs"}"#),
    ] {
        assert_eq!(
            safe_tool_summary(name, input, None).as_deref(),
            Some("…/src/lib.rs")
        );
    }
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        named_tool("source", "edit_file", json!({"Path":"/work/src/lib.rs","Target":"private before","Replacement":"private after"})),
        named_tool("private", "edit_file", json!({"Path":"/work/.ssh/id_rsa"})),
        done(1),
    ]);
    let cards = turn.render_activity(true);
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0].payload,
        "-# ▸ Edit  …/src/lib.rs (+1 −1)  ?\n-# ▸ Edit  [비공개 파일]  ?"
    );
}

#[test]
fn agy_normalized_step_updates_never_publish_cards() {
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        named_tool("plan", " functions.Update_Steps ", json!({})),
        update(json!({"sessionUpdate":"tool_call","toolCallId":"title","title":"functions.UPDATE_STEPS","kind":"other"})),
        named_tool("edit", "edit_file", json!({"Path":"next.rs"})),
    ]);
    for finished in [false, true] {
        let cards = turn.render_activity(finished);
        assert_eq!(
            cards
                .iter()
                .map(|card| card.payload.as_str())
                .collect::<Vec<_>>(),
            ["-# ▸ Edit  next.rs  ?"]
        );
    }
}

#[test]
fn agy_card_update_steps_stays_hidden_without_consuming_another_tool() {
    let mut log = Recording::new();
    let turn = log.append(&[
        prompt(1),
        named_tool("plan", "update_steps", json!({"steps":[{"title":"private","status":"pending"}]})),
        update(json!({"sessionUpdate":"tool_call","toolCallId":"late","kind":"other","status":"pending"})),
    ]);
    assert!(turn.has_open_tool());
    assert!(turn.render_activity(false).is_empty());
    let turn = log.append(&[
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"late","name":"update_steps","status":"in_progress"})),
        named_tool("visible", "edit_file", json!({"Path":"next.rs"})),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"plan","name":"","status":"completed"})),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"late","status":"failed"})),
        chunk("agent_message_chunk", "answer"),
    ]);
    let live = turn.render_activity(false);
    assert!(turn.has_open_tool());
    assert_eq!(live.len(), 1);
    assert_eq!(
        (live[0].ordinal, live[0].payload.as_str()),
        (2, "-# ▸ Edit  next.rs  ?")
    );
    let turn = log.append(&[
        update(
            json!({"sessionUpdate":"tool_call_update","toolCallId":"visible","status":"completed"}),
        ),
        done(1),
    ]);
    assert!(!turn.has_open_tool());
    assert_eq!(turn.body, "answer");
    let sealed = turn.render_activity(true);
    assert_eq!(sealed.len(), 1);
    assert_eq!(
        (sealed[0].ordinal, sealed[0].payload.as_str()),
        (2, "-# ▸ Edit  next.rs  ✓")
    );
}

#[test]
fn agy_card_only_known_titles_can_supply_a_missing_tool_name() {
    let mut log = Recording::new();
    let call = |id: &str, title: &str| {
        update(json!({
            "sessionUpdate":"tool_call","toolCallId":id,"title":title,"kind":"other","rawInput":{"Action":"status"}
        }))
    };
    let turn = log.append(&[
        prompt(1),
        call("plan", "update_steps"),
        call("task", "manage_task"),
        call("other", "private display title"),
        update(json!({"sessionUpdate":"tool_call","toolCallId":"delayed","title":"Updating","kind":"other","rawInput":{"steps":[]}})),
        update(json!({"sessionUpdate":"tool_call_update","toolCallId":"plan","title":"different title","status":"completed"})),
    ]);
    let cards = turn.render_activity(false);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].ordinal, 1);
    assert_eq!(
        cards[0].payload,
        "-# ▸ manage\\_task  status  ?\n-# ▸ Tool  ?"
    );
}

#[test]
fn agy_card_call_mcp_tool_merges_only_the_two_masked_identifiers() {
    let mut log = Recording::new();
    let secret = ["gh", "p_CardFixture"].concat();
    let turn = log.append(&[
        prompt(1),
        named_tool(
            "call",
            "call_mcp_tool",
            json!({"ServerName":"docs","Arguments":{"ToolName":"private nested tool"}}),
        ),
        update(
            json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed",
            "rawInput":{"ToolName":"list_files"},"rawOutput":{"text":"private output"}}),
        ),
        named_tool(
            "masked",
            "call_mcp_tool",
            json!({"ServerName":secret,"ToolName":"read","Arguments":{}}),
        ),
        named_tool(
            "malformed",
            "call_mcp_tool",
            json!({"ServerName":"docs","ToolName":["private value"]}),
        ),
        done(1),
    ]);
    let cards = turn.render_activity(true);
    assert_eq!(cards.len(), 1);
    let lines: Vec<_> = cards[0].payload.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], r"-# ▸ MCP  docs · list\_files  ✓");
    assert!(!lines[1].contains("CardFixture"));
    assert_eq!(lines[2], "-# ▸ MCP  ?");
}

#[test]
fn agy_card_manage_task_displays_the_action_not_the_task_or_its_input() {
    for (action, detail) in [
        ("list", "  list"),
        ("kill", "  kill"),
        ("status", "  status"),
        ("send_input", r"  send\_input"),
        ("unexpected private text", ""),
    ] {
        let mut log = Recording::new();
        let turn = log.append(&[
            prompt(1),
            named_tool(
                "task",
                "manage_task",
                json!({"Action":action,"TaskId":"private id","Input":"private stdin"}),
            ),
            done(1),
        ]);
        let cards = turn.render_activity(true);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].payload, format!(r"-# ▸ manage\_task{detail}  ?"));
    }
}

#[test]
fn acp_activity_keeps_thinking_label_inside_utf16_limit() {
    let mut log = Recording::new();
    let text = "나💭".repeat(1_000);
    let activity = log
        .append(&[prompt(1), chunk("agent_thought_chunk", &text), done(1)])
        .render_activity(true);
    assert!(activity.len() > 1);
    assert!(activity[0].payload.starts_with("-# 💭 생각\n"));
    for (index, item) in activity.iter().enumerate() {
        assert_eq!((item.ordinal, item.piece, item.body_offset), (0, index, 0));
        assert!(item.payload.encode_utf16().count() <= 2_000);
    }
    let recovered: String = activity
        .iter()
        .map(|item| item.payload.trim_start_matches("-# 💭 생각\n"))
        .collect();
    assert_eq!(recovered, text);
}

#[test]
fn acp_every_split_thought_piece_keeps_its_label_inside_the_limit() {
    let label = "-# 💭 생각\n";
    let lines = "생각 한 줄 💭\n".repeat(600);
    for text in [
        "나💭".repeat(2_000),
        lines.clone(),
        format!("머리\n```{}\n{lines}```\n꼬리", "a".repeat(600)),
    ] {
        let activity = Recording::new()
            .append(&[prompt(1), chunk("agent_thought_chunk", &text), done(1)])
            .render_activity(true);
        assert!(activity.len() > 2);
        for item in &activity {
            let rest = item.payload.strip_prefix(label).expect("thinking label");
            assert!(!rest.trim().is_empty());
            assert!(item.payload.encode_utf16().count() <= 2_000);
        }
        let count = |text: &str| text.matches('💭').count();
        let shown: usize = activity.iter().map(|item| count(&item.payload) - 1).sum();
        assert_eq!(shown, count(&text));
    }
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
    let spans = serde_json::to_value(turn.recorded_tool_spans(None)).unwrap();
    assert!(spans[0]["exec_ms"].is_u64(), "{spans}");
    assert!(spans[1].get("exec_ms").is_none(), "{spans}");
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
    let steered = rpc::response(
        &json!(3),
        json!({"stopReason":"end_turn","usage":{
        "inputTokens":20,"outputTokens":7,"totalTokens":27,"cachedReadTokens":3,"cachedWriteTokens":2}}),
    );
    let turn = log.append(&[
        prompt(3),
        steered.clone(),
        steered,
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
    let stats = turn.token_usage().unwrap();
    assert_eq!((stats.input_tokens, stats.output_tokens), (19, 12));
    assert_eq!((stats.cache_read_tokens, stats.cache_create_tokens), (3, 2));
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
    assert_eq!(next.token_usage(), None);
    assert_eq!(next.model.as_ref().unwrap().id, "two");
}

#[test]
fn stream_usage_keeps_cached_tokens_apart_from_input() {
    let ended = json!({"stopReason": "end_turn", "usage": {"inputTokens": 5, "outputTokens": 7,
        "cachedReadTokens": 900, "cachedWriteTokens": 40, "totalTokens": 952}});
    for name in ["claude-agent-acp", "codex-acp"] {
        let mut log = agent(name);
        let turn = log.append(&[prompt(1), rpc::response(&json!(1), ended.clone())]);
        let stats = turn.token_usage().unwrap();
        assert_eq!((stats.input_tokens, stats.output_tokens), (5, 7), "{name}");
        let cached = (stats.cache_read_tokens, stats.cache_create_tokens);
        assert_eq!(cached, (900, 40), "{name}");
    }
}

#[test]
fn agy_completed_footer_matches_shared_tui_format() {
    use super::output::ContextUsage;
    use crate::services::turn_summary_line::{Footer, Model, render};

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
    assert_eq!(
        turn.summary_footer(Outcome::Completed, Some(2000), started, ended, None),
        expected,
    );

    let end = log.prefix.position();
    let first = std::mem::take(&mut log.output.turn);
    let second = log.append(&[
        prompt(2),
        usage(10, 0),
        rpc::response(
            &json!(2),
            json!({"stopReason":"end_turn",
            "usage":{"inputTokens":4,"outputTokens":5,"totalTokens":9}}),
        ),
    ]);
    assert!(second.responses[&2].1.is_some());
    let second = std::mem::take(&mut log.output.turn);

    let mut prefix = Prefix::open(&log.relay.dir, &log.relay.header).unwrap();
    let mut replay = SessionOutput::new("s");
    while let Some(entry) = prefix.next_until(end).unwrap() {
        replay.observe(&entry);
    }
    let unsafe_id = log.append(&[prompt(3), model("other\n-# injected"), done(3)]);
    let with_usage = |used, size| TurnOutput {
        usage: Some(ContextUsage {
            used,
            size,
            cost: None,
        }),
        ..TurnOutput::default()
    };
    let empty = TurnOutput::default();
    let timed = (Some(2000), started, ended);
    let untimed = (None, None, None);
    for (snapshot, (elapsed_ms, start, end), line) in [
        (&first, timed, expected.as_str()),
        (&replay.turn, timed, expected.as_str()),
        (&second, untimed, "-# ✅ · two"),
        (unsafe_id, untimed, "-# ✅ 완료"),
        (&with_usage(1, 0), untimed, "-# ✅ 완료"),
        (&with_usage(0, 10), untimed, "-# ✅ · 📦 0%"),
        (
            &with_usage(u64::MAX - 1, u64::MAX),
            untimed,
            "-# ✅ · 📦 99%",
        ),
        (&with_usage(u64::MAX, 1), untimed, "-# ✅ · 📦 100%"),
        (&empty, untimed, "-# ✅ 완료"),
        (&empty, (None, None, ended), "-# ✅ 완료 (00:00)"),
        (&empty, (Some(2000), None, None), "-# ⏱️ 2초"),
    ] {
        assert_eq!(
            snapshot.summary_footer(Outcome::Completed, elapsed_ms, start, end, None),
            line
        );
    }
}

#[test]
fn agy_completed_footer_shows_the_effort_the_turn_ran_with() {
    let options = |current: &str, level: Option<&str>| {
        let mut options = vec![json!({
            "id":"model","type":"select","currentValue":current,
            "options":[
                {"value":"gemini-4-neon","name":"Gemini Neon"},
                {"value":"gemini-4-neon-lite","name":"Gemini Neon Lite"}
            ]
        })];
        options.extend(level.map(
            |level| json!({"id":"thought_level","type":"select","currentValue":level,"options":[]}),
        ));
        json!({"configOptions":options})
    };
    for (requested, current, level, footer) in [
        ("-high", "-high", None, " (high)"),
        ("-high", "", None, " (high)"),
        ("-high", "", Some("low"), " (low)"),
        ("-high", "-lite", None, " Lite"),
        ("", "", None, ""),
    ] {
        let [requested, current] = [requested, current].map(|id| format!("gemini-4-neon{id}"));
        let mut log = Recording::new();
        let turn = log.append(&[
            rpc::request(
                1,
                "session/set_config_option",
                json!({"sessionId":"s","configId":"model","value":requested}),
            ),
            rpc::response(&json!(1), options(&current, level)),
            prompt(2),
            done(2),
        ]);
        assert_eq!(
            turn.summary_footer(Outcome::Completed, None, None, None, None),
            format!("-# ✅ · Gemini Neon{footer}"),
            "{requested} / {current} / {level:?}"
        );
    }
}

#[test]
fn isolated_relay_addresses_resolve_to_the_same_owned_endpoint() {
    use super::journal::instance_socket_address;
    use std::path::Path;

    let root = Path::new("/fixture/agentdesk/dev/instances/00000000-0000-4000-8000-000000000001");
    let relative = Path::new("ar/00000000000040008000000000000001/relay");
    let dir = root.join(relative);
    assert!(dir.join("control.sock").as_os_str().len() > 108);
    assert_eq!(
        instance_socket_address(&dir, root, root).unwrap(),
        relative.join("control.sock")
    );
    assert_eq!(
        instance_socket_address(&dir, root, &root.join("workspaces/antigravity")).unwrap(),
        Path::new("../..").join(relative).join("control.sock")
    );
    assert!(instance_socket_address(&dir, root, Path::new("/outside")).is_err());
    assert!(instance_socket_address(&root.join("ar/foreign/relay"), root, root).is_err());
}

fn launch_lifecycle_fixture(
    dir: &std::path::Path,
    header: &Header,
    script: &str,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    use crate::services::process::reaping::CommandReapExt;
    use std::process::{Command, Stdio};
    let relay = Relay::create(dir, header.clone()).unwrap();
    let mut command = Command::new("/bin/sh");
    crate::services::process::configure_child_process_group(&mut command);
    let child = command
        .args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn_reaping()
        .unwrap();
    tokio::spawn(relay.run_reaping(child))
}

#[tokio::test]
async fn exited_relay_without_descendants_does_not_wait_for_group_grace() {
    use super::{RelayChild, UnreapedChild, await_exit, reap};
    use crate::services::process::reaping::CommandReapExt;
    use crate::services::process::{
        ProcessGroupProbe, configure_child_process_group, process_group_probe,
    };
    use tokio::signal::unix::{SignalKind, signal};

    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let header = Header::new(41, Uuid::new_v4(), "test".into());
    let relay = Relay::create(&tmp.path().join("relay"), header).unwrap();
    let mut command = std::process::Command::new("/bin/sh");
    configure_child_process_group(&mut command);
    let mut child = RelayChild::Std(command.args(["-c", "exit 7"]).spawn_reaping().unwrap());
    let pid = child.pid().unwrap();
    let mut sigchld = signal(SignalKind::child()).unwrap();
    crate::test_support::wait::await_within(
        await_exit(&UnreapedChild::new(pid, true), &mut sigchld),
        crate::test_support::wait::WAIT_CAP,
    )
    .await
    .unwrap();
    let (keep_open, eof) = tokio::sync::oneshot::channel();
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let (status, gone) = reap(&mut child, eof, &relay.state, relay.progress)
        .await
        .unwrap();
    assert_eq!((status.code(), gone), (Some(7), true));
    assert!(start.elapsed() < std::time::Duration::from_millis(200));
    assert_eq!(process_group_probe(pid), ProcessGroupProbe::Gone);
    drop(keep_open);
}

#[tokio::test]
async fn relay_reaps_the_direct_child_after_setpgid_and_seals_once() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("relay");
    let header = Header::new(41, Uuid::new_v4(), "test".into());
    let server = launch_lifecycle_fixture(
        &dir,
        &header,
        r#"exec python3 -c 'import os, time
os.setpgid(0, os.getpgid(os.getppid()))
assert os.getpgrp() != os.getpid()
print("moved", flush=True)
os.close(1)
time.sleep(5)'"#,
    );
    tokio::time::timeout(std::time::Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut prefix = Prefix::open(&dir, &header).unwrap();
    let end = prefix.durable_end().unwrap();
    let mut records = Vec::new();
    while let Some(entry) = prefix.next_until(end).unwrap() {
        records.push(entry.record);
    }
    assert!(matches!(
        records.as_slice(),
        [Record::Inbound { raw, .. }, Record::Exit { code: None, signal: Some(libc::SIGKILL) }, Record::Seal]
            if raw.as_slice() == b"moved\n"
    ));
}

#[tokio::test]
async fn range_end_is_measured_after_the_process_group_is_gone() {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::time::Duration;

    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("relay");
    let header = Header::new(41, Uuid::new_v4(), "test".into());
    let transcript = tmp.path().join("transcript");
    let file = transcript.display();
    let script = format!(
        "(trap '' TERM HUP; while :; do printf x >> {file}; sleep 0.005; done) &
while read -r frame; do :; done"
    );
    let server = launch_lifecycle_fixture(&dir, &header, &script);
    let length = || std::fs::metadata(&transcript).map_or(0, |file| file.len());
    await_within(
        async {
            while length() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let end = Prefix::open(&dir, &header).unwrap().durable_end().unwrap();
            assert!(
                super::retire_quiet(&dir, header.clone(), end)
                    .await
                    .unwrap()
            );
            server.await.unwrap().unwrap();
            let measured = length();
            let mut prefix = Prefix::open(&dir, &header).unwrap();
            let end = prefix.durable_end().unwrap();
            let last = std::iter::from_fn(|| prefix.next_until(end).unwrap()).last();
            assert!(matches!(last.unwrap().record, Record::Seal));
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(length(), measured);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn leader_exit_and_stdout_eof_each_close_the_owned_relay() {
    for script in [
        "printf 'prefix\\n'; sleep 5 & exit 7",
        "printf 'prefix\\n'; exec 1>&-; exec sleep 5",
    ] {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let dir = tmp.path().join("relay");
        let header = Header::new(41, Uuid::new_v4(), "test".into());
        let server = launch_lifecycle_fixture(&dir, &header, script);
        tokio::time::timeout(std::time::Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut prefix = Prefix::open(&dir, &header).unwrap();
        let end = prefix.durable_end().unwrap();
        let mut output = Vec::new();
        let mut exits = 0;
        let mut seals = 0;
        while let Some(entry) = prefix.next_until(end).unwrap() {
            match entry.record {
                Record::Inbound { raw, .. } => output.extend(raw),
                Record::Exit { .. } => exits += 1,
                Record::Seal => seals += 1,
                _ => {}
            }
        }
        assert_eq!(output, b"prefix\n");
        assert_eq!((exits, seals), (1, 1));
    }
}

#[tokio::test]
async fn ignored_soft_cancel_reaps_at_its_first_deadline_after_reattach() {
    use super::Controller;
    use std::time::Duration;
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("relay");
    let header = Header::new(41, Uuid::new_v4(), "test".into());
    let server = launch_lifecycle_fixture(
        &dir,
        &header,
        "read first; printf 'prompt-read\\n'; exec sleep 10",
    );
    let mut first = Controller::attach(&dir, &header).await.unwrap();
    let key = "foreground-prompt:test";
    let intent = first.intent(json!("foreground")).await.unwrap();
    first.accept(Action {
        key: key.into(), cause: intent.start, members: Vec::new(),
        direction: Direction::Request, rpc_id: Some(json!(1)),
        raw: b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"s\",\"prompt\":[]}}\n".to_vec(),
    }).await.unwrap();
    let mut watch = Prefix::open(&dir, &header).unwrap();
    tokio::time::timeout(crate::test_support::wait::WAIT_CAP, async {
        loop {
            let end = watch.durable_end().unwrap();
            if let Some(entry) = watch.next_until(end).unwrap() {
                if matches!(entry.record, Record::Inbound { raw, .. } if raw == b"prompt-read\n") {
                    break;
                }
            } else {
                first.after(end).await.unwrap();
            }
        }
    })
    .await
    .unwrap();
    let blocked = first.intent(json!("blocked pipe")).await.unwrap();
    let mut raw = serde_json::to_vec(&rpc::request(
        2,
        "session/set_config_option",
        json!({"sessionId":"s","value":"x".repeat(256 * 1024)}),
    ))
    .unwrap();
    raw.push(b'\n');
    first
        .accept(Action {
            key: "blocked-write".into(),
            cause: blocked.start,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(json!(2)),
            raw,
        })
        .await
        .unwrap();
    tokio::time::pause();
    let (release_clock, hold_clock) = std::sync::mpsc::channel::<()>();
    let clock = tokio::task::spawn_blocking(move || {
        hold_clock.recv_timeout(crate::test_support::wait::WAIT_CAP)
    });
    assert!(
        first
            .prompt_control(&header, 1, key.into())
            .stop(&dir, false)
            .await
            .unwrap()
    );
    tokio::time::advance(Duration::from_secs(8)).await;
    let second = Controller::attach(&dir, &header).await.unwrap();
    assert!(
        second
            .prompt_control(&header, 1, key.into())
            .stop(&dir, false)
            .await
            .unwrap()
    );
    tokio::time::advance(Duration::from_secs(6)).await;
    assert!(!server.is_finished());
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    release_clock.send(()).unwrap();
    clock.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let end = watch.durable_end().unwrap();
    let mut cancels = 0;
    let mut sealed = false;
    while let Some(entry) = watch.next_until(end).unwrap() {
        cancels += usize::from(matches!(&entry.record, Record::Accepted { action, .. }
            if action.key == format!("cancel:{key}")));
        sealed = matches!(entry.record, Record::Seal);
    }
    assert_eq!(cancels, 1);
    assert!(sealed);
}

#[tokio::test]
async fn soft_cancel_after_broken_stdin_arms_one_retirement_deadline() {
    use super::Controller;
    use crate::test_support::wait::WAIT_CAP;
    use std::time::Duration;

    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path().join("relay");
    let header = Header::new(41, Uuid::new_v4(), "test".into());
    let server = launch_lifecycle_fixture(
        &dir,
        &header,
        "IFS= read -r first; exec /bin/sh -c 'echo stdin closed; exec sleep 10' 0<&-",
    );
    let mut controller = Controller::attach(&dir, &header).await.unwrap();
    let key = "foreground-prompt:broken-stdin";
    let intent = controller.intent(json!("prompt")).await.unwrap();
    controller.accept(Action {
        key: key.into(),
        cause: intent.start,
        members: Vec::new(),
        direction: Direction::Request,
        rpc_id: Some(json!(1)),
        raw: b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"s\",\"prompt\":[]}}\n".to_vec(),
    }).await.unwrap();
    let mut prefix = Prefix::open(&dir, &header).unwrap();
    tokio::time::timeout(WAIT_CAP, async {
        loop {
            let end = prefix.durable_end().unwrap();
            if let Some(entry) = prefix.next_until(end).unwrap() {
                if matches!(entry.record, Record::Inbound { raw, .. } if raw == b"stdin closed\n") {
                    break;
                }
            } else {
                controller.after(end).await.unwrap();
            }
        }
    })
    .await
    .unwrap();

    let cause = controller
        .intent(json!("write after stdin close"))
        .await
        .unwrap()
        .start;
    let failed = controller
        .accept(Action {
            key: "configure".into(),
            cause,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(json!(2)),
            raw: b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/set_config_option\"}\n"
                .to_vec(),
        })
        .await
        .unwrap();
    tokio::time::timeout(WAIT_CAP, async {
        loop {
            let end = prefix.durable_end().unwrap();
            if let Some(entry) = prefix.next_until(end).unwrap() {
                if let Record::WriteResult {
                    accepted_start,
                    complete,
                    ..
                } = entry.record
                    && accepted_start == failed.start
                {
                    assert!(!complete);
                    break;
                }
            } else {
                controller.after(end).await.unwrap();
            }
        }
    })
    .await
    .unwrap();

    let control = controller.prompt_control(&header, 1, key.into());
    tokio::time::pause();
    let (release_clock, hold_clock) = std::sync::mpsc::channel::<()>();
    let clock = tokio::task::spawn_blocking(move || hold_clock.recv_timeout(WAIT_CAP));
    assert!(control.stop(&dir, false).await.unwrap());
    tokio::time::advance(Duration::from_secs(14)).await;
    assert!(!server.is_finished());
    assert!(control.stop(&dir, false).await.unwrap());
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    release_clock.send(()).unwrap();
    clock.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(3), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let end = prefix.durable_end().unwrap();
    let mut exit = false;
    let mut sealed = false;
    while let Some(entry) = prefix.next_until(end).unwrap() {
        assert!(
            !matches!(&entry.record, Record::Accepted { action, .. } if action.key == format!("cancel:{key}"))
        );
        exit |= matches!(entry.record, Record::Exit { .. });
        sealed = matches!(entry.record, Record::Seal);
    }
    assert!(exit && sealed);
}
