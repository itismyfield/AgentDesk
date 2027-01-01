use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(test)]
use super::output::{RenderedActivity, StopReason};
use super::output::{SessionOutput, TurnOutput};
use super::{Action, Direction, Header, Prefix, Record, Relay};
#[cfg(test)]
use crate::services::agy_acp::dialect::Dialect;
use crate::services::agy_acp::{rpc, wire};
#[cfg(test)]
use crate::services::tui_o::store::tool_card_switch::Level;

#[cfg(test)]
impl TurnOutput {
    fn render_activity(&self, finished: bool) -> Vec<RenderedActivity> {
        self.render_with_speech(
            (finished, 0),
            &Default::default(),
            |_| (Level::Detail, false),
            |_, _, fits| fits,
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
        self.append_at(messages, class, None)
    }

    fn append_at(&mut self, messages: &[Value], class: &str, at: Option<i64>) -> &TurnOutput {
        let mut state = self.relay.state.0.lock().unwrap();
        let epoch = self.epoch;
        for message in messages {
            let mut raw = serde_json::to_vec(message).unwrap();
            raw.push(b'\n');
            if message.get("method").is_some() && message.get("id").is_some() {
                let id = &message["id"];
                let key = if message["method"] == "session/prompt" {
                    format!("{class}-prompt:{id}")
                } else if class == "setup" {
                    format!("setup:{id}")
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
        while let Some(mut entry) = self.prefix.next_until(end).unwrap() {
            if entry.observed_ms.is_some() && at.is_some() {
                entry.observed_ms = at;
            }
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

#[cfg(test)]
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

fn inline_read(id: &str, path: &std::path::Path, photo: &[u8]) -> [Value; 2] {
    use base64::{Engine, engine::general_purpose::STANDARD};
    [
        update(
            json!({"sessionUpdate":"tool_call","toolCallId":id,"kind":"read",
            "status":"pending","locations":[{"path":path}]}),
        ),
        update(
            json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed",
            "content":[{"type":"content","content":{"type":"image","mimeType":"image/png",
                "data":STANDARD.encode(photo)}}]}),
        ),
    ]
}

pub fn repeated_image_reads(png: &[u8]) -> TurnOutput {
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
    use crate::services::image_format::MAX_IMAGE_BYTES;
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
        let photo = b"\x89PNG\r\n\x1a\nphoto";
        std::fs::write(&path, photo).unwrap();
        log.append(&read(id, &path));
        log.append(&inline_read(&format!("inline-{id}"), &path, photo));
    }
    let tools = log.output.turn.tools.iter();
    let kept = tools.filter(|(_, tool)| !tool.images.is_empty());
    let kept: Vec<_> = kept.map(|(id, _)| id.as_str()).collect();
    assert_eq!(kept, ["inline-made", "inline-project", "made", "project"]);
}

#[test]
fn private_image_reads_do_not_reappear_after_reopening_the_journal() {
    use crate::services::tui_o::writer::tool_images::recorded;

    let mut log = Recording::new();
    let private = crate::runtime_layout::private_images_dir(log._tmp.path());
    let public = private.with_file_name("private_images2");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::create_dir_all(&public).unwrap();
    let (hidden, shown) = (private.join("shot.png"), public.join("shot.png"));
    let png = b"\x89PNG\r\n\x1a\nfixture";
    std::fs::write(&hidden, png).unwrap();
    std::fs::copy(&hidden, &shown).unwrap();
    log.append(&[prompt(1)]);
    let [start, finish] = inline_read("private", &hidden, png);
    log.append(&[start]);
    std::fs::remove_file(&hidden).unwrap();
    log.append(&[finish]);
    log.append(&read("private-file", &hidden));
    let [mut mixed, mut mixed_end] = inline_read("mixed", &hidden, png);
    mixed["params"]["update"]["locations"] = json!([{"path":&hidden},{"path":&shown}]);
    mixed_end["params"]["update"]["locations"] = json!([{"path":&shown}]);
    log.append(&[mixed, mixed_end]);
    log.append(&inline_read("public", &shown, png));
    log.relay.state.0.lock().unwrap().workspace = public.clone();
    let relative = std::path::Path::new("shot.png");
    log.append(&inline_read("relative", relative, png));
    log.append(&[done(1)]);
    let mut journal = Prefix::open(&log.relay.dir, &log.relay.header).unwrap();
    let end = journal.durable_end().unwrap();
    let mut kept = Vec::new();
    while let Some(entry) = journal.next_until(end).unwrap() {
        if let Record::Inbound { tool_images, .. } = entry.record {
            kept.extend(
                recorded(&tool_images)
                    .into_iter()
                    .map(|image| image.call_id),
            );
        }
    }
    assert_eq!(kept, ["public", "relative"]);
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
        explicit: false,
        clear: false,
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
        rpc::request(
            10,
            "session/new",
            wire::open_params(Dialect::Agy, "/w", None, None),
        ),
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

#[cfg(test)]
fn agent(name: &str) -> Recording {
    let mut log = Recording::new();
    let name = format!("@agentclientprotocol/{name}");
    log.append(&[
        rpc::request(90, "initialize", json!({})),
        rpc::response(&json!(90), json!({"agentInfo": {"name": name}})),
    ]);
    log
}

#[test]
fn official_cancellation_reports_only_live_delegations() {
    use crate::services::turn_summary_line::Outcome;
    let footer =
        |turn: &TurnOutput| turn.summary_footer(Outcome::Cancelled, None, None, None, None);
    for adapter in ["claude-agent-acp", "codex-acp"] {
        let mut log = agent(adapter);
        let claude = adapter == "claude-agent-acp";
        let start = if claude {
            json!({"sessionUpdate":"tool_call","toolCallId":"worker","status":"in_progress",
                "_meta":{"claudeCode":{"toolName":"Agent"}}})
        } else {
            json!({"sessionUpdate":"subagent_update","sessionId":"worker","state":{"state":"running"}})
        };
        let end = if claude {
            json!({"sessionUpdate":"tool_call_update","toolCallId":"worker","status":"completed"})
        } else {
            json!({"sessionUpdate":"subagent_update","sessionId":"worker",
                "state":{"state":"idle","stopReason":"end_turn"}})
        };
        let turn = log.append(&[
            prompt(1),
            update(json!({"sessionUpdate":"tool_call",
            "toolCallId":"shell","title":"Bash","status":"in_progress"})),
        ]);
        assert!(!footer(turn).contains("맡긴 일"));
        let turn = log.append(&[update(start)]);
        assert!(
            footer(turn).contains("맡긴 일도 함께 멈췄어요."),
            "{adapter}"
        );
        assert!(
            !turn
                .summary_footer(Outcome::Completed, None, None, None, None)
                .contains("맡긴 일")
        );
        assert!(!footer(log.append(&[update(end)])).contains("맡긴 일"));
        if claude {
            let turn = log.append(&[
                update(json!({"sessionUpdate":"tool_call","toolCallId":"later",
                    "status":"pending","_meta":{"claudeCode":{"toolName":"Agent"}}})),
                update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"later",
                    "_meta":{"claudeCode":{"toolResponse":{"status":"async_launched"}}}}),
                ),
                update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"later",
                    "status":"completed"}),
                ),
            ]);
            assert!(footer(turn).contains("맡긴 일도 함께 멈췄어요."));
            let turn = log.append(&[update(json!({"sessionUpdate":"tool_call",
                "toolCallId":"report","_meta":{"claudeCode":{
                    "toolName":"SubagentHandback","parentToolUseId":"later"}}}))]);
            assert!(!footer(turn).contains("맡긴 일"));
            let turn = log.append(&[
                update(json!({"sessionUpdate":"tool_call","toolCallId":"halted",
                    "status":"pending","_meta":{"claudeCode":{"toolName":"Agent",
                        "toolResponse":{"status":"async_launched"}}}})),
                update(json!({"sessionUpdate":"tool_call_update","toolCallId":"halted",
                    "status":"completed","content":[{"type":"content","content":{"type":"text",
                        "text":"Async agent launched successfully.\nagentId: a09c (internal ID)"}}]})),
            ]);
            assert!(footer(turn).contains("맡긴 일도 함께 멈췄어요."));
            let turn = log.append(&[
                update(
                    json!({"sessionUpdate":"tool_call","toolCallId":"stop","status":"pending",
                    "rawInput":{"task_id":"a09c"},"_meta":{"claudeCode":{"toolName":"TaskStop"}}}),
                ),
                update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"stop",
                    "status":"completed"}),
                ),
            ]);
            assert!(!footer(turn).contains("맡긴 일"));
        }
    }
}

#[test]
fn footer_reads_the_advertised_effort_for_its_own_provider() {
    use crate::services::turn_summary_line::Outcome;
    let config = |model: &str, key: &str, current: &str| {
        json!([
            {"id":"model","type":"select","currentValue":model,
             "options":[{"value":model,"name":"Fixture"}]},
            {"id":key,"type":"select","currentValue":current,
             "options":[{"value":"low"},{"value":"high"}]}
        ])
    };
    let footer =
        |turn: &TurnOutput| turn.summary_footer(Outcome::Completed, Some(1000), None, None, None);
    for (adapter, key, foreign) in [
        ("claude-agent-acp", "effort", "thought_level"),
        ("codex-acp", "reasoning_effort", "thought_level"),
        ("", "thought_level", "reasoning_effort"),
    ] {
        let agy = adapter.is_empty();
        let mut log = if agy {
            Recording::new()
        } else {
            agent(adapter)
        };
        let turn = log.append(&[
            rpc::request(
                10,
                "session/new",
                wire::open_params(Dialect::Agy, "/w", None, None),
            ),
            rpc::response(
                &json!(10),
                json!({"sessionId":"s","configOptions":config("fixture", key, "low")}),
            ),
            prompt(1),
            done(1),
        ]);
        let label = if adapter == "codex-acp" {
            "fixture (low)"
        } else {
            "Fixture (low)"
        };
        assert!(footer(turn).contains(label), "{adapter}: {}", footer(turn));
        let turn = log.append(&[
            update(json!({"sessionUpdate":"config_option_update","configOptions":config("fixture-high", foreign, "low")})),
            prompt(2), done(2),
        ]);
        let told = footer(turn);
        assert!(!told.contains("(low)"), "{adapter}: {told}");
        assert_eq!(told.contains("(high)"), agy, "{adapter}: {told}");
        if !agy {
            let turn = log.append(&[
                update(json!({"sessionUpdate":"config_option_update","configOptions":config("fixture", key, "unknown")})),
                prompt(3), done(3),
            ]);
            assert!(
                !footer(turn).contains("(unknown)"),
                "{adapter}: {}",
                footer(turn)
            );
        }
    }
}

#[cfg(test)]
fn said(message: &str, text: &str) -> Value {
    update(
        json!({"sessionUpdate": "agent_message_chunk", "messageId": message,
        "content": {"type": "text", "text": text}}),
    )
}

#[cfg(test)]
fn payloads(turn: &TurnOutput) -> Vec<String> {
    let spoken = |ordinal, body_offset, text: &str| {
        vec![RenderedActivity {
            notice: false,
            tool_end: None,
            ordinal,
            piece: 0,
            body_offset,
            payload: text.to_owned(),
        }]
    };
    let cards = turn
        .render_with_speech(
            (true, 0),
            &Default::default(),
            |_| (Level::Detail, false),
            |_, _, fits| fits,
            spoken,
        )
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

#[tokio::test(start_paused = true)]
async fn a_relay_whose_group_survives_the_kill_ends_without_a_seal() {
    use std::os::unix::process::ExitStatusExt;

    let began = tokio::time::Instant::now();
    assert!(!super::vanished(|| Ok(true)).await.unwrap());
    let elapsed = began.elapsed();
    assert!(elapsed >= std::time::Duration::from_secs(10));
    assert!(elapsed < std::time::Duration::from_millis(10_100));
    let mut alive = 3;
    let gone = super::vanished(|| {
        alive -= 1;
        Ok(alive > 0)
    });
    assert!(gone.await.unwrap());

    for (provider, dialect) in [
        ("@agentclientprotocol/claude-agent-acp", Dialect::Claude),
        ("@agentclientprotocol/codex-acp", Dialect::Codex),
    ] {
        for (gone, seals) in [(false, 0), (true, 1)] {
            let mut log = Recording::new();
            log.append_as(
                &[
                    rpc::request(90, "initialize", json!({})),
                    rpc::response(&json!(90), json!({"agentInfo": {"name": provider}})),
                ],
                "setup",
            );
            assert_eq!(log.relay.state.0.lock().unwrap().idle.dialect(), dialect);
            let exit = std::process::ExitStatus::from_raw(0);
            let ended = super::record_exit(&log.relay.state, (exit, gone)).await;
            assert_eq!(ended.is_ok(), gone, "{provider}");
            if let Err(error) = ended {
                assert_eq!(error.to_string(), "relay process group outlived its kill");
            }
            let end = log.prefix.durable_end().unwrap();
            let mut counts = (0, 0);
            while let Some(entry) = log.prefix.next_until(end).unwrap() {
                counts.0 += usize::from(matches!(entry.record, Record::Exit { .. }));
                counts.1 += usize::from(matches!(entry.record, Record::Seal));
            }
            assert_eq!(counts, (1, seals), "{provider}");
            let reopened = Relay::inactive(&log.relay.dir, &log.relay.header, false).unwrap();
            assert_eq!(reopened, gone, "{provider}: retirement evidence");
        }
    }
}

#[test]
fn official_and_screen_turns_post_the_same_cards_thoughts_and_footer() {
    use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
    use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};
    use crate::services::tui_o::writer::pieces::{
        Derived, SummaryInputs, ToolCardInputs, UnitDeriver,
    };
    use crate::services::turn_summary_line::Outcome;
    use chrono::{Duration, Utc};

    let start = Utc::now() - Duration::seconds(2);
    let end = start + Duration::seconds(1);
    let reset = start + Duration::minutes(50) + Duration::seconds(30);
    let session = Uuid::new_v4().to_string();
    let thought = "확인 중입니다.\n".repeat(240);
    let path = "./missing-file";
    let mut screen = Vec::new();
    let mut official = Vec::new();
    for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
        let claude = provider == ShadowProvider::Claude;
        let mut writer = UnitDeriver::new(41, provider)
            .with_tool_cards(ToolCardInputs {
                known: Default::default(),
                recorded_cards: Default::default(),
                switch: std::sync::Arc::new(|| true.into()),
            })
            .with_turn_summary(SummaryInputs {
                turn_marks: Default::default(),
                disposed: Default::default(),
                context_window: Some(100),
            });
        let mut feed = |mut row: Value| {
            row["timestamp"] = json!(start);
            if row["type"] == "system" || row["payload"]["type"] == "task_complete" {
                row["timestamp"] = json!(end);
            }
            for item in writer.derive(&CapturedRecord {
                start: 0,
                end: 1,
                line: serde_json::to_vec(&row).unwrap(),
            }) {
                match item {
                    Derived::Piece(piece) => screen.push(piece.payload),
                    Derived::Excluded { .. } => (),
                    other => panic!("{other:?}"),
                }
            }
        };
        let mut log = agent(if claude {
            "claude-agent-acp"
        } else {
            "codex-acp"
        });
        log.append(&[prompt(1), chunk("agent_thought_chunk", &thought)]);
        if claude {
            std::fs::create_dir_all(record_dir()).unwrap();
            let file = record_path(&record_dir(), &session);
            std::fs::write(
                &file,
                json!({"session_id":session,"model":{"id":"claude-sonnet-4-6"},"fast_mode":true,"rate_limits":{
                    "five_hour":{"used_percentage":24,"resets_at":reset.timestamp()}
                }})
                .to_string(),
            )
            .unwrap();
            feed(json!({"type":"user","sessionId":session,"message":{"content":"question"}}));
            feed(
                json!({"type":"assistant","apiBlockIndex":0,"effort":"high","message":{
                    "id":"a","model":"claude-sonnet-4-6","usage":{"input_tokens":28},"content":[
                    {"type":"thinking","thinking":thought},
                    {"type":"tool_use","id":"run","name":"Bash","input":{"command":"pwd"}}
                ]}}),
            );
            feed(
                json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"run"}]}}),
            );
            feed(json!({"type":"system","subtype":"stop_hook_summary","sessionId":session}));
            std::fs::remove_file(file).unwrap();
            log.append(&[
                update(json!({"sessionUpdate":"config_option_update","configOptions":[
                    {"id":"model","type":"select","currentValue":"claude-sonnet-4-6"},
                    {"id":"effort","type":"select","currentValue":"high","options":[{"value":"high"}]},
                    {"id":"fast","type":"select","currentValue":"on"}
                ]})),
                update(json!({"sessionUpdate":"usage_update","used":28,"size":100})),
                update(json!({"sessionUpdate":"tool_call","toolCallId":"run","kind":"execute",
                    "rawInput":{"command":"pwd"},"status":"completed"})),
                rpc::notification("quota/status_update", json!({"pools":[
                    {"poolId":"plan","meters":[{"meterId":"five_hour","usedPercent":24,"resetsAt":reset}]},
                    {"poolId":"seven_day_fable","meters":[{"meterId":"seven_day","usedPercent":31,"resetsAt":reset}]}
                ]})),
            ]);
        } else {
            feed(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}));
            feed(
                json!({"type":"response_item","payload":{"type":"reasoning","id":"r",
                "summary":[{"type":"summary_text","text":thought}]}}),
            );
            feed(
                json!({"type":"response_item","payload":{"type":"custom_tool_call","id":"c","call_id":"call",
                "name":"exec","input":format!("await tools.exec_command({{cmd:'ls {path}'}})")}}),
            );
            feed(
                json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t",
                "item":{"type":"CommandExecution","id":"exec-a","exit_code":2}}}),
            );
            feed(
                json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call"}}),
            );
            feed(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t"}}));
            log.append(&[
                update(json!({"sessionUpdate":"tool_call","toolCallId":"exec-a","name":"exec_command",
                    "kind":"read","title":format!("List files in '{path}'"),"status":"in_progress"})),
                update(json!({"sessionUpdate":"tool_call_update","toolCallId":"exec-a","status":"failed"})),
            ]);
        }
        let turn = log.append(&[done(1)]);
        official.extend(payloads(turn));
        let quota = turn.stream_quota((turn.dialect.id(), None), 41, start);
        official.push(turn.summary_footer(
            Outcome::Completed,
            Some(1000),
            Some(start),
            Some(end),
            quota,
        ));
    }
    assert!(
        screen
            .iter()
            .any(|line| line.contains("Sonnet 4.6 (high, fast) · 📦 28%\n-# 5h 24%"))
    );
    assert!(
        screen
            .iter()
            .any(|line| line.contains("ls ./missing-file") && line.ends_with('✗'))
    );
    assert_eq!(official, screen);
}

#[test]
fn codex_quoted_shell_cards_mask_assignments_and_withhold_ambiguous_input() {
    let official = |command: &str| {
        let mut log = agent("codex-acp");
        payloads(log.append(&[
            prompt(1),
            update(
                json!({"sessionUpdate":"tool_call","toolCallId":"exec-a","name":"exec_command",
                "kind":"execute","status":"completed","rawInput":{"command":command}}),
            ),
            done(1),
        ]))
    };
    let masked = official(r#"/bin/bash -lc "MODE=\"Fixture Value\" printf ok""#);
    assert_eq!(masked.len(), 1);
    assert!(masked[0].contains("printf ok") && masked[0].contains("MODE="));
    assert!(!masked[0].contains("Fixture") && !masked[0].contains("Value"));
    for command in [
        r#"/bin/bash -lc "TOKEN=\"Fixture Value\" printf ok""#,
        r#"/bin/bash -lc "printf \"unclosed""#,
        r#"/bin/bash -lc "printf \"unsupported\q\"""#,
    ] {
        assert_eq!(official(command), ["-# ▸ Bash  Bash  ?"]);
    }
}

#[test]
fn official_codex_cards_summarize_the_command_inside_every_shell_quoting() {
    for (launched, summary) in [
        (
            r#"/bin/bash -lc "grep '"'$FIX'"' \"a b\" ; true""#,
            r#"Bash · grep '$FIX' "a b" ; true"#,
        ),
        (r#"/bin/bash -lc "ls | awk '{print "'$1}'"'""#, "Bash · ls"),
        (
            r#"/bin/bash -lc "grep 'a\\.b' \"two words\"""#,
            "Bash · grep",
        ),
        (
            r#"/bin/bash -lc "TOKEN='Fixture Value' grep \""'$X"'"#,
            "Bash",
        ),
    ] {
        let turn_cards = payloads(agent("codex-acp").append(&[
            prompt(1),
            update(
                json!({"sessionUpdate":"tool_call","toolCallId":"exec-a","name":"exec_command",
                "kind":"execute","status":"completed","rawInput":{"command":launched}}),
            ),
            done(1),
        ]));
        assert_eq!(
            turn_cards,
            [format!("-# ▸ Bash  {summary}  ?")],
            "{launched}"
        );
    }
}

#[test]
fn official_and_screen_cards_group_repeats_until_the_same_boundary() {
    use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider};
    use crate::services::tui_o::writer::pieces::{Derived, ToolCardInputs, UnitDeriver};

    for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
        let claude = provider == ShadowProvider::Claude;
        let mut log = agent(if claude {
            "claude-agent-acp"
        } else {
            "codex-acp"
        });
        log.append(&[prompt(1)]);
        let mut writer = UnitDeriver::new(41, provider).with_tool_cards(ToolCardInputs {
            known: Default::default(),
            recorded_cards: Default::default(),
            switch: std::sync::Arc::new(|| Level::Detail),
        });
        let mut screen = Vec::new();
        let mut feed = |mut row: Value, ms| {
            row["timestamp"] = json!(chrono::DateTime::from_timestamp_millis(ms).unwrap());
            for item in writer.derive(&CapturedRecord {
                start: 0,
                end: 1,
                line: serde_json::to_vec(&row).unwrap(),
            }) {
                match item {
                    Derived::Piece(piece) if !piece.tool_card_members.is_empty() => {
                        screen.push(piece.payload)
                    }
                    Derived::Piece(_) | Derived::Excluded { .. } => (),
                    other => panic!("{other:?}"),
                }
            }
        };
        let quoted = r#"git status -- "two words""#;
        for (id, command, ms) in [
            ("exec-a", "pwd", 0),
            ("exec-b", "pwd", 1999),
            ("exec-c", "pwd", 2000),
            ("exec-d", quoted, 2100),
            ("exec-e", quoted, 2200),
            ("exec-f", quoted, 2300),
        ] {
            if id == "exec-e" {
                let thought = if claude {
                    json!({"type":"assistant","apiBlockIndex":0,"message":{"id":"think","content":[
                        {"type":"thinking","thinking":"다음 확인"}]}})
                } else {
                    json!({"type":"response_item","payload":{"type":"reasoning","id":"think",
                        "summary":[{"type":"summary_text","text":"다음 확인"}]}})
                };
                feed(thought, ms);
                log.append(&[chunk("agent_thought_chunk", "다음 확인")]);
            }
            if id == "exec-f" {
                let answer = if claude {
                    json!({"type":"assistant","apiBlockIndex":0,"message":{"id":"say","content":[
                        {"type":"text","text":"확인했습니다."}]}})
                } else {
                    json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"say",
                        "content":[{"type":"output_text","text":"확인했습니다."}]}})
                };
                feed(answer, ms);
                log.append(&[said("say", "확인했습니다.")]);
            }
            let (call, result) = if claude {
                (
                    json!({"type":"assistant","apiBlockIndex":0,"message":{"id":id,"content":[
                        {"type":"tool_use","id":id,"name":"Bash","input":{"command":command}}]}}),
                    json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id}]}}),
                )
            } else {
                (
                    json!({"type":"response_item","payload":{"type":"custom_tool_call","id":format!("native-{id}"),
                        "call_id":id,"name":"exec","input":format!("await tools.exec_command({{cmd:'{command}'}})")}}),
                    json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":id}}),
                )
            };
            feed(call, ms);
            feed(result, ms);
            let command = if !claude && command == quoted {
                r#"/bin/bash -lc "git status -- \"two words\"""#
            } else {
                command
            };
            log.append_at(&[
                update(json!({"sessionUpdate":"tool_call","toolCallId":id,"kind":"execute",
                    "rawInput":{"command":command},"status":"in_progress"})),
                update(json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":"completed"})),
            ], "foreground", Some(ms));
        }
        let end = if claude {
            json!({"type":"system","subtype":"stop_hook_summary","sessionId":"s"})
        } else {
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t"}})
        };
        feed(end, 2400);
        assert_eq!(screen.len(), 4);
        assert!(screen[0].contains("×2") && screen[0].contains("pwd"));
        assert!(screen[1].contains("pwd") && screen[1].contains(quoted));
        assert!(screen[1..].iter().all(|card| !card.contains('×')));
        let turn = log.append(&[done(1)]);
        let official: Vec<_> = turn
            .render_activity(true)
            .into_iter()
            .filter(|card| {
                matches!(
                    turn.activity[card.ordinal].1,
                    super::output::Activity::Tool(_)
                )
            })
            .map(|card| card.payload)
            .collect();
        assert_eq!(official, screen, "{provider:?}");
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

    let mut codex = agent("codex-acp");
    let start = update(json!({
        "sessionUpdate":"tool_call","toolCallId":"exec-a","name":"exec_command",
        "kind":"execute","status":"in_progress","title":"pwd",
        "rawInput":{"command":"/bin/bash -lc pwd","cwd":"/work"}
    }));
    let finish = |code| {
        update(json!({
            "sessionUpdate":"tool_call_update","toolCallId":"exec-a","status":"completed",
            "_meta":{"terminal_exit":{"terminal_id":"exec-a","exit_code":code,"signal":null}}
        }))
    };
    let live = codex
        .append(&[prompt(1), start.clone()])
        .render_activity(false);
    let ended = codex.append(&[finish(0), done(1)]);
    assert_eq!(payloads(ended), ["-# ▸ Bash  Bash · pwd  ?"]);
    assert_eq!(live[0].payload, "-# ▸ Bash  Bash · pwd  ?");
    let failed = codex.append(&[prompt(2), start, finish(1), done(2)]);
    assert_eq!(payloads(failed), ["-# ▸ Bash  Bash · pwd  ✗"]);

    let listing = [
        prompt(3),
        update(json!({
            "sessionUpdate":"tool_call","toolCallId":"exec-b","name":"exec_command",
            "kind":"read","status":"in_progress","title":"List files in 'passwd'"
        })),
        update(json!({
            "sessionUpdate":"tool_call_update","toolCallId":"exec-b","status":"failed",
            "rawOutput":{"exit_code":1},
            "_meta":{"terminal_output_delta":{"terminal_id":"exec-b","data":"private error"}}
        })),
        done(3),
    ];
    assert_eq!(
        payloads(codex.append(&listing)),
        ["-# ▸ Bash  Bash · ls  ✗"]
    );
    for mut other in [agent("claude-agent-acp"), Recording::new()] {
        assert_eq!(payloads(other.append(&listing)), ["-# ▸ Bash  exit 1  ✗"]);
    }
}

#[cfg(test)]
fn named_tool(id: &str, name: &str, raw_input: Value) -> Value {
    update(
        json!({"sessionUpdate":"tool_call","toolCallId":id,"name":name,
        "title":"private display title","kind":"other","status":"in_progress","rawInput":raw_input}),
    )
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
        update(json!({"sessionUpdate":"tool_call","toolCallId":"failed","kind":"execute",
            "status":"completed","rawOutput":{"exitCode":7,"combinedOutput":"private output"}})),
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
        "-# ▸ Bash  exit 7  ✗",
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
fn acp_usage_is_scoped_to_current_turn_and_not_terminal() {
    use crate::services::turn_summary_line::Outcome;
    use chrono::{Duration, Utc};

    let options = |id: &str| {
        json!([{"id":"model","type":"select","currentValue":id,
        "options":[{"group":"family","options":[{"value":"one","name":"First"}]}]}])
    };
    let mut log = Recording::new();
    let open = log.append(&[
        rpc::request(
            10,
            "session/new",
            wire::open_params(Dialect::Agy, "/w", None, None),
        ),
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

    let now = Utc::now();
    let five = now + Duration::hours(5);
    let week = now + Duration::days(7);
    let status = |pools| rpc::notification("quota/status_update", json!({"pools":pools}));
    let snapshot = status(json!([
        {"poolId":"plan","meters":[
            {"meterId":"five_hour","usedPercent":12.6,"resetsAt":five},
            {"meterId":"seven_day","usedPercent":24,"resetsAt":week}]},
        {"poolId":"seven_day_fable","meters":[
            {"meterId":"seven_day","usedPercent":31,"resetsAt":week}]}
    ]));
    let footer = |turn: &TurnOutput, profile, at| {
        let quota = turn.stream_quota(("claude", profile), 41, at);
        turn.summary_footer(Outcome::Completed, Some(1000), None, None, quota)
    };
    let mut log = agent("claude-agent-acp");
    let open = log.append(&[prompt(1), snapshot]);
    assert!(open.body.is_empty() && open.responses.is_empty());
    for (id, text, profile) in [(1, "first", "default"), (2, "second", "named")] {
        if id == 2 {
            log.append(&[prompt(id)]);
        }
        let turn = log.append(&[chunk("agent_message_chunk", text), done(id)]);
        assert_eq!(turn.body, text);
        assert_eq!(turn.responses.len(), 1);
        let shown = footer(turn, Some(profile), now);
        assert!(
            shown.contains("\n-# 5h 13% (")
                && shown.contains("7d 24% (")
                && !shown.contains("Fable"),
            "{shown}"
        );
    }
    log.append(&[
        status(json!(null)),
        update(json!({"sessionUpdate":"config_option_update","configOptions":[
            {"id":"model","type":"select","currentValue":"one","options":[{"value":"one","name":"First"}]}
        ]})),
        chunk("agent_message_chunk", "later"),
    ]);
    let mut replay = super::output::Segments::open(&log.relay.dir, &log.relay.header).unwrap();
    replay.advance(false).unwrap();
    let segment = replay.current.as_ref().unwrap();
    let start = segment.accepted_ms.unwrap();
    let resumed = footer(&segment.output, None, five);
    assert!(
        resumed.contains("\n-# 7d 24% (") && !resumed.contains("Fable"),
        "{resumed}"
    );
    let end = update(json!({"sessionUpdate":"usage_update","used":24,"size":100,
        "cost":{"amount":0.25,"currency":"USD"}}));
    {
        let mut state = log.relay.state.0.lock().unwrap();
        state
            .log
            .append(&Record::Inbound {
                tool_images: Value::Null,
                raw: serde_json::to_vec(&end).unwrap(),
                terminal_at: None,
            })
            .unwrap();
    }
    replay.advance_observed(false, Some(start + 2000)).unwrap();
    let mut history = super::output::Segments::open(&log.relay.dir, &log.relay.header).unwrap();
    history.advance(false).unwrap();
    for (mut segments, watched) in [(replay, true), (history, false)] {
        let segment = segments.closed.pop_front().unwrap();
        let ended = segment.terminal_at;
        assert_eq!(
            ended.map(|at| at.timestamp_millis()),
            watched.then_some(start + 2000)
        );
        let quota = segment.output.stream_quota(("claude", None), 41, five);
        let line = segment.output.summary_footer(
            Outcome::Completed,
            ended.map(|at| (at.timestamp_millis() - start) as u64),
            chrono::DateTime::from_timestamp_millis(start),
            ended,
            quota,
        );
        assert!(
            line.contains("First") && line.contains("7d 24% ("),
            "{line}"
        );
        if watched {
            assert!(line.starts_with("-# ⏱️ 2초 ("), "{line}");
        } else {
            assert!(line.starts_with("-# ✅ · First"), "{line}");
        }
    }
    let partial = log.append(&[status(json!([
        {"poolId":"plan","meters":[
            {"meterId":"five_hour","resetsAt":five},
            {"meterId":"seven_day","usedPercent":101,"resetsAt":week},
            {"meterId":"other","usedPercent":88,"resetsAt":week}]},
        {"poolId":"extra_usage","meters":[{"meterId":"seven_day","usedPercent":95,"resetsAt":week}]},
        {"poolId":"seven_day_fable","meters":[{"meterId":"seven_day","usedPercent":32,"resetsAt":week}]}
    ]))]);
    assert_eq!(footer(partial, None, now).lines().count(), 1);
    let cleared = log.append(&[status(json!([])), prompt(3), done(3)]);
    assert_eq!(footer(cleared, None, now).lines().count(), 1);
}

#[cfg(test)]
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
            .stop(&dir, false, (false, false))
            .await
            .unwrap()
    );
    tokio::time::advance(Duration::from_secs(8)).await;
    let second = Controller::attach(&dir, &header).await.unwrap();
    assert!(
        second
            .prompt_control(&header, 1, key.into())
            .stop(&dir, false, (false, false))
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
