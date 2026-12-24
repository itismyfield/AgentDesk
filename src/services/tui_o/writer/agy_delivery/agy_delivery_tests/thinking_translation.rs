use std::io::Write;
use std::process::Stdio;

use axum::Json;
use axum::routing::{MethodRouter, post};
use serde_json::{Value, json};

use super::super::recovery::close_for_clear;
use super::super::translate::Translations;
use super::*;
use crate::services::agy_acp::relay::launch::{RecordedObserver, recover_prompt};
use crate::services::agy_acp::relay::output::{
    Activity, RecordedPrompt, RecordedTerminal, StopReason, TurnOutput,
};
use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};
use crate::services::session_host::HostRecovery;
use crate::services::tui_o::shadow::THINKING_LABEL;
use crate::services::tui_o::store::agy_delivery::survey;
use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;
use crate::services::tui_o::writer::confirm::READ_TIMEOUT;
use crate::services::tui_o::writer::translate::tests::serve;
use crate::test_support::wait::poll_within;

impl super::super::live::LatePort for Wire {
    fn late_port(&self) -> Self {
        Wire {
            messages: self.messages.clone(),
            ..Wire::default()
        }
    }
}

const ENGLISH: &str = "Checking the status of the current request.";
const KOREAN: &str = "현재 요청의 상태를 확인합니다.";

struct Recorded {
    root: tempfile::TempDir,
    lease: TurnLease,
    gate: OwnershipGate,
}

impl Recorded {
    fn new(root: tempfile::TempDir) -> Self {
        let key = TurnKey {
            destination: id(7),
            id: id(100),
            nonce: Uuid::new_v4(),
        };
        let gate = OwnershipGate::default();
        gate.acquired();
        Self {
            root,
            lease: TurnLease {
                key,
                revision: id(1),
            },
            gate,
        }
    }

    fn epoch(&self) -> u64 {
        self.gate.current().epoch().unwrap()
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("o_store/7/agy-delivery")
    }
}

fn output() -> TurnOutput {
    let mut output = TurnOutput::default();
    output.activity.push((0, Activity::Thought(ENGLISH.into())));
    output.body = "final answer".into();
    output
}

fn thought(body: &str) -> String {
    format!("{THINKING_LABEL}{body}")
}

fn messages(wire: &Wire) -> Vec<(NonZeroU64, String)> {
    wire.messages
        .lock()
        .unwrap()
        .iter()
        .map(|m| (m.id, m.content.clone()))
        .collect()
}

#[tokio::test]
async fn translated_thought_card_survives_subsequent_capture_and_restart() {
    let f = Recorded::new(tempfile::tempdir().unwrap());
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    let mut output = output();
    let en = thought(ENGLISH);
    let ko = thought(KOREAN);
    assert_eq!(
        live.capture(root, &output, None).unwrap(),
        [(0, 0, en.clone())]
    );
    live.drain_all(&port, &Delivery).await.unwrap();
    let english = messages(&port);
    assert_eq!(english.len(), 1);
    assert_eq!(english[0].1, en);
    let message = english[0].0;
    let path = f.dir().join("100.json");
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(state["version"], 5);
    assert!(
        state["live"]["cards"][0]
            .get("translated_payload")
            .is_none()
    );
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    assert!(live.apply_translation(0, 0, ko.clone()).unwrap());
    live.drain_all(&port, &Delivery).await.unwrap();
    assert_eq!(messages(&port), [(message, ko.clone())]);
    assert!(!live.apply_translation(0, 0, ko.clone()).unwrap());
    output
        .activity
        .push((output.body.len(), Activity::Tool("next".into())));
    assert!(live.capture(root, &output, None).unwrap().is_empty());
    live.drain_all(&port, &Delivery).await.unwrap();
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    let end = (40, RecordedTerminal::Stop(StopReason::EndTurn));
    assert!(live.capture(root, &output, Some(&end)).unwrap().is_empty());
    live.drain_all(&port, &Delivery).await.unwrap();
    assert_eq!(port.calls.load(Ordering::Relaxed), 2);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
    let posted = messages(&port);
    assert_eq!(posted[0], (message, ko));
    assert_eq!(posted[1].1, "final answer");
}

#[tokio::test]
async fn unconfirmed_english_post_keeps_its_witness_when_translation_arrives() {
    let f = Recorded::new(tempfile::tempdir().unwrap());
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let output = output();
    let ko = thought(KOREAN);
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    live.capture(root, &output, None).unwrap();
    *port.next.lock().unwrap() = Some(Post::Unknown("ack missing".into()));
    assert!(matches!(
        live.advance(0, &port, &Delivery).await.unwrap(),
        Progress::UnconfirmedPost(_)
    ));
    let english = messages(&port);
    assert_eq!(english.len(), 1);
    assert_eq!(english[0].1, thought(ENGLISH));
    assert!(live.apply_translation(0, 0, ko.clone()).unwrap());
    drop(live);
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    live.capture(root, &output, None).unwrap();
    assert_eq!(
        live.drain_all(&port, &Delivery).await.unwrap(),
        Progress::Complete
    );
    assert_eq!(messages(&port), [(english[0].0, ko)]);
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
}

const SECOND: &str = "Verifying the pending card before the final reply.";
const SECOND_KO: &str = "최종 답변 전에 대기 중인 카드를 검증합니다.";
const SESSION: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

fn update(update: Value) -> Value {
    let params = json!({"sessionId": SESSION, "update": update});
    json!({"jsonrpc": "2.0", "method": "session/update", "params": params})
}

fn chunk(kind: &str, text: &str) -> Value {
    let content = json!({"type": "text", "text": text});
    update(json!({"sessionUpdate": kind, "content": content}))
}

fn thinks(text: &str) -> Value {
    chunk("agent_thought_chunk", text)
}

fn says(text: &str) -> Value {
    chunk("agent_message_chunk", text)
}

fn runs(command: &str) -> Value {
    update(json!({
        "sessionUpdate": "tool_call", "toolCallId": "one", "kind": "execute",
        "status": "completed", "rawInput": {"CommandLine": command},
    }))
}

fn stops(reason: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "result": {"stopReason": reason}})
}

struct Resumed {
    turn: Recorded,
    relay_dir: PathBuf,
    header: Header,
    held: std::fs::File,
    port: Wire,
    effects: Effects,
    running: tokio::task::JoinHandle<io::Result<()>>,
}

impl Resumed {
    async fn new() -> Self {
        let middle = [thinks(SECOND), says("Part two.")];
        Self::with_updates(&middle, &[stops("end_turn")]).await
    }

    async fn with_updates(middle: &[Value], finish: &[Value]) -> Self {
        let turn = Recorded::new(tempfile::tempdir_in("/tmp").unwrap());
        let (root, lease) = (turn.root.path().to_owned(), turn.lease);
        let (relay_dir, fifo) = (root.join("relay"), root.join("held"));
        let mkfifo = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(mkfifo.unwrap().success());
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let relay = Relay::create(&relay_dir, header.clone()).unwrap();
        let lines = |frames: &[Value]| {
            frames
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let script = format!(
            r#"set -e
read -r prompt
printf '%s\n' '{}' '{}'
read -r go < "$1"
printf '%s\n' '{}'
read -r go < "$1"
printf '%s\n' '{}'"#,
            thinks(ENGLISH),
            says("Part one. "),
            lines(middle),
            lines(finish),
        );
        let child = tokio::process::Command::new("/bin/sh")
            .args(["-c", &script, "sh"])
            .arg(&fifo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut held = std::fs::File::options();
        let resumed = Self {
            held: held.read(true).write(true).open(fifo).unwrap(),
            running: tokio::spawn(relay.run(child)),
            port: Wire::default(),
            effects: Effects::default(),
            turn,
            relay_dir,
            header,
        };
        resumed.effects.session.set(Some(lease));
        resumed.effects.active.set(Some(lease));
        record_custody_scan(&root, [7]);
        let (gate, epoch) = (&resumed.turn.gate, resumed.turn.epoch());
        let bound = (resumed.header.execution_nonce, &[][..], None);
        drop(LiveReplay::reserve_recorded(&root, gate, epoch, lease, bound, None).unwrap());
        let mut controller = Controller::attach(&resumed.relay_dir, &resumed.header)
            .await
            .unwrap();
        let intent = controller.intent(output::prompt_intent(lease.key)).await;
        let text = json!([{"type": "text", "text": "original"}]);
        let params = json!({"sessionId": SESSION, "prompt": text});
        let frame =
            json!({"jsonrpc": "2.0", "id": 1, "method": "session/prompt", "params": params});
        let prompt = Action {
            key: output::prompt_action(lease.key),
            cause: intent.unwrap().start,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(1.into()),
            raw: format!("{frame}\n").into_bytes(),
        };
        controller.accept(prompt).await.unwrap();
        let prompt = resumed.recorded("Part one. ").await;
        let mut live = resumed.live();
        live.capture(&root, &prompt.output, None).unwrap();
        live.drain_all(&resumed.port, &Delivery).await.unwrap();
        drop(live);
        assert_eq!(resumed.thoughts(), [ENGLISH]);
        resumed
    }

    fn live(&self) -> LiveReplay<'_> {
        let (turn, execution) = (&self.turn, self.header.execution_nonce);
        let root = turn.root.path();
        LiveReplay::open_recorded(root, &turn.gate, turn.epoch(), turn.lease, execution, None)
            .unwrap()
    }

    async fn recorded(&self, body: &str) -> RecordedPrompt {
        let read = async || {
            output::recorded_prompt(&self.relay_dir, &self.header, self.turn.lease.key)
                .map_err(|error| error.to_string())?
                .filter(|prompt| prompt.output.body == body)
                .ok_or_else(|| "prompt is still behind".to_owned())
        };
        poll_within(read, WAIT_CAP, body).await.unwrap()
    }

    fn proceed(&self) {
        (&self.held).write_all(b"go\n").unwrap();
    }

    async fn write_second(&self) {
        self.proceed();
        self.recorded("Part one. Part two.").await;
    }

    async fn translate_first(&self) {
        let mut live = self.live();
        assert!(live.apply_translation(0, 0, thought(KOREAN)).unwrap());
        live.drain_all(&self.port, &Delivery).await.unwrap();
    }

    fn edits(&self) -> usize {
        self.port.edits.load(Ordering::Relaxed)
    }

    fn thoughts(&self) -> Vec<String> {
        let shown = messages(&self.port).into_iter();
        shown
            .filter_map(|(_, text)| text.strip_prefix(THINKING_LABEL).map(str::to_owned))
            .collect()
    }

    async fn shows(&self, thought: &str) {
        let shown = async || match self.thoughts() {
            thoughts if thoughts.iter().any(|text| text == thought) => Ok(()),
            thoughts => Err(format!("{thoughts:?}")),
        };
        poll_within(shown, WAIT_CAP, thought).await.unwrap();
    }

    async fn occupy_relay(&self, busy: bool) -> Option<Controller> {
        if !busy {
            return None;
        }
        let controller = Controller::attach(&self.relay_dir, &self.header).await;
        Some(controller.unwrap())
    }

    async fn recover(&self) -> bool {
        let host = Some(HostRecovery::SameExecution);
        recover_custody(
            self.turn.root.path(),
            7,
            (&self.relay_dir, &self.header, host, None),
            &self.turn.gate,
            &self.port,
            &Delivery,
            &self.effects,
        )
        .await
        .unwrap()
    }

    fn attached_windows(&self) -> usize {
        let log = std::fs::read(self.relay_dir.join("relay.log")).unwrap();
        let attached = String::from_utf8_lossy(&log)
            .matches(r#"{"kind":"barrier""#)
            .count();
        assert!(attached > 0, "the fixture attached once");
        attached
    }

    async fn settle(&self) {
        loop {
            let (edits, attached) = (self.edits(), self.attached_windows());
            if self.recover().await {
                return;
            }
            assert!(
                self.edits() == edits || self.attached_windows() == attached,
                "the window closed before the turn ended"
            );
            tokio::task::yield_now().await;
        }
    }

    async fn finished(middle: &[Value], reason: &str) -> (Vec<String>, Option<String>) {
        let mut turn = Self::with_updates(middle, &[stops(reason)]).await;
        turn.proceed();
        turn.proceed();
        (&mut turn.running).await.unwrap().unwrap();
        turn.settle().await;
        turn.shown_and_stored()
    }

    fn shown_and_stored(&self) -> (Vec<String>, Option<String>) {
        let state = survey(self.turn.root.path(), 7).unwrap().remove(0);
        let mut shown: Vec<_> = messages(&self.port)
            .into_iter()
            .map(|(_, text)| {
                if text.contains("git status") {
                    "git status".into()
                } else {
                    text.trim().to_owned()
                }
            })
            .collect();
        assert_eq!(self.port.posts(), shown.len());
        let footer = state.restore_plan().unwrap().footer.payload;
        assert_eq!(shown.pop(), Some(footer));
        assert_eq!(shown.remove(0), thought(ENGLISH));
        (shown, self.effects.transcript.take())
    }

    async fn assert_delivered(self, thoughts: [&str; 2], edits: usize) {
        assert_eq!(self.thoughts(), thoughts);
        let delivered = messages(&self.port);
        assert_eq!(delivered[1].1.trim(), "Part one.");
        assert_eq!(delivered[3].1, "Part two.");
        let replies = delivered.iter().filter(|(_, text)| text == "Part two.");
        assert_eq!(replies.count(), 1, "{delivered:?}");
        assert_eq!(self.edits(), edits);
        assert_eq!(self.effects.releases.get(), 1);
        self.running.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn system_blocks_end_at_speech_segment_edges() {
    let block = "[System Message]: event\n[End System Message]";
    let second = thought(SECOND);
    for text in [
        block.to_owned(),
        format!("{block}\nCurrent local time: 09:30"),
    ] {
        let middle = [
            runs("git status"),
            says(&text),
            thinks(SECOND),
            says("결론"),
        ];
        let (shown, stored) = Resumed::finished(&middle, "end_turn").await;
        assert_eq!(shown, ["Part one.", "git status", &second, "결론"]);
        assert_eq!(stored.as_deref(), Some("Part one. 결론"));
    }
    let before_reply = [
        says(&format!("\n{block}\nCurrent local time: 09:30")),
        thinks(SECOND),
        says("첫 줄\n둘째 줄"),
    ];
    let (shown, stored) = Resumed::finished(&before_reply, "end_turn").await;
    assert_eq!(shown, ["Part one.", &second, "첫 줄\n둘째 줄"]);
    assert_eq!(stored.as_deref(), Some("Part one. \n첫 줄\n둘째 줄"));
    let middle = [
        says("\n[System Message]: 미완성"),
        runs("git status"),
        says("중간"),
        thinks(SECOND),
    ];
    let mut turn = Resumed::with_updates(&middle, &[says("결론"), stops("end_turn")]).await;
    ToolCardSwitch::Tool
        .set(turn.turn.root.path(), 7, false, 456)
        .unwrap();
    turn.proceed();
    let open = turn
        .recorded("Part one. \n[System Message]: 미완성중간")
        .await;
    let mut live = turn.live();
    live.capture(turn.turn.root.path(), &open.output, None)
        .unwrap();
    live.drain_all(&turn.port, &Delivery).await.unwrap();
    drop(live);
    turn.proceed();
    (&mut turn.running).await.unwrap().unwrap();
    turn.settle().await;
    let (shown, stored) = turn.shown_and_stored();
    assert_eq!(
        shown,
        [
            "Part one. \n[System Message]: 미완성",
            "중간",
            &second,
            "결론"
        ]
    );
    assert_eq!(
        stored.as_deref(),
        Some("Part one. \n[System Message]: 미완성중간결론")
    );
}

#[tokio::test]
async fn acp_posts_text_before_tools_and_thoughts_then_only_the_remaining_reply() {
    for (tail, wrapped) in [("결론", false), ("", false), ("결론", true)] {
        let mut middle = vec![runs("git status")];
        if wrapped {
            middle.push(says("\n[System Message]:\ninternal"));
            middle.push(says("\n[End System Message]\nCurrent local time: 09:30"));
        } else {
            middle.push(says("Part two."));
        }
        middle.push(thinks(SECOND));
        let mut turn = Resumed::with_updates(&middle, &[says(tail), stops("end_turn")]).await;
        turn.proceed();
        let read = async || {
            output::recorded_prompt(&turn.relay_dir, &turn.header, turn.turn.lease.key)
                .map_err(|error| error.to_string())?
                .filter(|prompt| prompt.output.activity.len() == 3)
                .ok_or_else(|| "waiting for thought".to_owned())
        };
        let open = poll_within(read, WAIT_CAP, "activity").await.unwrap();
        for _ in 0..2 {
            let mut live = turn.live();
            live.capture(turn.turn.root.path(), &open.output, None)
                .unwrap();
            live.drain_all(&turn.port, &Delivery).await.unwrap();
        }
        let posted = messages(&turn.port);
        let texts = posted
            .iter()
            .map(|(_, text)| text.trim())
            .collect::<Vec<_>>();
        assert_eq!(texts.len(), if wrapped { 3 } else { 4 }, "{texts:?}");
        assert_eq!(texts[1], "Part one.");
        assert!(texts[2].contains("git status"));
        assert_eq!(texts.get(3).copied(), (!wrapped).then_some("Part two."));
        turn.proceed();
        (&mut turn.running).await.unwrap().unwrap();
        turn.settle().await;
        let second = thought(SECOND);
        let mut expected = vec!["Part one.", "git status"];
        expected.extend((!wrapped).then_some("Part two."));
        expected.push(&second);
        expected.extend(Some(tail).filter(|tail| !tail.is_empty()));
        let (shown, stored) = turn.shown_and_stored();
        assert_eq!(shown, expected);
        let between = if wrapped { "\n" } else { "Part two." };
        assert_eq!(stored, Some(format!("Part one. {between}{tail}")));
        let saved = std::fs::read(turn.turn.dir().join("100.json")).unwrap();
        let journal: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(journal["version"], 6, "v5 readers reject posted offsets");
    }
}

async fn background_speech(first: &str, more: &[Value]) -> Resumed {
    let tool = |kind: &str, status: &str| {
        update(
            json!({"sessionUpdate": kind, "toolCallId": "one", "kind": "execute",
            "status": status, "rawInput": {"CommandLine": "git status"}}),
        )
    };
    let usage = update(json!({"sessionUpdate": "usage_update", "used": 1, "size": 100}));
    let middle = [tool("tool_call", "in_progress"), says(first), usage];
    let ended = tool("tool_call_update", "completed");
    let mut finish = more.to_vec();
    finish.extend([ended, says("결론"), stops("end_turn")]);
    let mut turn = Resumed::with_updates(&middle, &finish).await;
    turn.proceed();
    let read = async || {
        output::recorded_prompt(&turn.relay_dir, &turn.header, turn.turn.lease.key)
            .map_err(|error| error.to_string())?
            .filter(|prompt| prompt.output.usage.is_some())
            .ok_or_else(|| "waiting for usage".to_owned())
    };
    let open = poll_within(read, WAIT_CAP, "usage").await.unwrap();
    let mut live = turn.live();
    let root = turn.turn.root.path();
    live.capture(root, &open.output, None).unwrap();
    live.drain_all(&turn.port, &Delivery).await.unwrap();
    drop(live);
    assert_eq!(messages(&turn.port).last().unwrap().1, first.trim_start());
    turn.proceed();
    (&mut turn.running).await.unwrap().unwrap();
    turn.settle().await;
    turn
}

#[tokio::test]
async fn waiting_speech_after_a_blank_chunk_is_delivered_once() {
    let first = format!("\n\n{}", "a".repeat(1989));
    let turn = background_speech(&first, &[says("Part three."), thinks(SECOND)]).await;
    let (shown, stored) = turn.shown_and_stored();
    assert_eq!(
        shown,
        [
            "Part one.",
            "git status",
            first.trim(),
            "Part three.",
            &thought(SECOND),
            "결론"
        ]
    );
    assert_eq!(stored, Some(format!("Part one. {first}Part three.결론")));
}

#[tokio::test]
async fn stored_reply_preserves_separately_posted_waiting_speech() {
    let first = "[System Message]: 미완성";
    let next = "\n[End System Message]\n중간";
    let turn = background_speech(first, &[says(next), thinks(SECOND)]).await;
    let (shown, stored) = turn.shown_and_stored();
    assert_eq!(
        shown,
        [
            "Part one.",
            "git status",
            first,
            next.trim(),
            &thought(SECOND),
            "결론"
        ]
    );
    assert_eq!(stored, Some(format!("Part one. {first}{next}결론")));
}

#[tokio::test]
async fn text_said_while_a_background_tool_runs_is_posted_before_the_tool_ends() {
    let turn = background_speech("Part two.", &[]).await;
    let (shown, stored) = turn.shown_and_stored();
    assert_eq!(shown, ["Part one.", "git status", "Part two.", "결론"]);
    assert_eq!(stored.as_deref(), Some("Part one. Part two.결론"));
}

#[tokio::test]
async fn text_already_posted_before_a_tool_is_not_posted_again_when_the_turn_ends() {
    let (shown, stored) = Resumed::finished(&[runs("git status")], "end_turn").await;
    assert_eq!(shown, ["Part one.", "git status"]);
    assert_eq!(stored.as_deref(), Some("Part one. "));
}

#[tokio::test]
async fn blank_text_after_a_tool_is_stored_but_not_posted() {
    let middle = [runs("git status"), says("\n\n")];
    let (shown, stored) = Resumed::finished(&middle, "end_turn").await;
    assert_eq!(shown, ["Part one.", "git status"]);
    assert_eq!(stored.as_deref(), Some("Part one. \n\n"));
}

#[tokio::test]
async fn text_after_a_tool_is_posted_alone_and_the_transcript_keeps_both_parts() {
    let middle = [runs("git status"), says("Part two.")];
    let (shown, stored) = Resumed::finished(&middle, "end_turn").await;
    assert_eq!(shown, ["Part one.", "git status", "Part two."]);
    assert_eq!(stored.as_deref(), Some("Part one. Part two."));
}

#[tokio::test]
async fn turn_without_spoken_cards_posts_and_stores_the_whole_text_once() {
    let (shown, stored) = Resumed::finished(&[says("Part two.")], "end_turn").await;
    assert_eq!(shown, ["Part one. Part two."]);
    assert_eq!(stored.as_deref(), Some("Part one. Part two."));
}

#[tokio::test]
async fn turn_cut_at_the_length_limit_after_a_tool_posts_only_the_notice() {
    let (shown, stored) = Resumed::finished(&[runs("git status")], "max_tokens").await;
    let notice = "(agy 응답이 길이 한도에서 잘렸습니다.)";
    assert_eq!(shown, ["Part one.", "git status", notice]);
    assert_eq!(stored, Some(format!("Part one. \n\n{notice}")));
}

#[tokio::test]
async fn no_reply_after_a_tool_is_stored_but_not_posted() {
    let middle = [runs("git status"), says("NO_REPLY")];
    let (shown, stored) = Resumed::finished(&middle, "end_turn").await;
    assert_eq!(shown, ["Part one.", "git status"]);
    assert_eq!(stored.as_deref(), Some("Part one. NO_REPLY"));
}

#[tokio::test]
async fn file_links_around_a_tool_keep_the_posted_boundary() {
    let middle = [
        says("[one](file:///tmp/one.rs)"),
        runs("git status"),
        says("[two](file:///tmp/two.rs)"),
    ];
    let (shown, stored) = Resumed::finished(&middle, "end_turn").await;
    assert_eq!(shown, ["Part one. `one`", "git status", "`two`"]);
    assert_eq!(stored.as_deref(), Some("Part one. `one``two`"));
}

async fn translate_with(handler: MethodRouter) -> impl Drop {
    let live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (url, _) = serve(axum::Router::new().route("/completion", handler)).await;
    let mut config = crate::config::Config::default();
    config.agy_acp.thinking_translate_endpoint = Some(url);
    crate::config_live_reload::install(config);
    live
}

fn korean() -> MethodRouter {
    post(async |Json(body): Json<Value>| {
        let second = body["prompt"].as_str().unwrap().contains(SECOND);
        Json(json!({"content": if second { SECOND_KO } else { KOREAN }}))
    })
}

#[tokio::test]
async fn resumed_turn_translates_already_posted_thought_after_display_is_disabled() {
    let _live = translate_with(korean()).await;
    let turn = Resumed::new().await;
    let original = messages(&turn.port)[0].0;
    ToolCardSwitch::Thinking
        .set(turn.turn.root.path(), 7, false, 456)
        .unwrap();
    tokio::join!(turn.settle(), async {
        turn.shows(KOREAN).await;
        turn.write_second().await;
        turn.proceed();
    });
    assert_eq!(turn.thoughts(), [KOREAN]);
    assert_eq!(messages(&turn.port)[0].0, original);
    turn.running.await.unwrap().unwrap();
}

#[tokio::test]
async fn optional_translation_read_failure_is_consumed_before_terminal_delivery() {
    let _live = translate_with(korean()).await;
    for read_failure in [true, false] {
        let turn = Resumed::new().await;
        let message = messages(&turn.port)[0].0;
        if read_failure {
            *turn.port.unavailable.lock().unwrap() = Some((message, false));
        } else {
            *turn.port.next.lock().unwrap() = Some(Post::NotSent("refused".into()));
        }
        turn.translate_first().await;
        *turn.port.unavailable.lock().unwrap() = Some((message, true));
        turn.write_second().await;
        turn.proceed();
        await_within(turn.settle(), READ_TIMEOUT).await;
        let delivered = messages(&turn.port);
        assert_eq!(delivered[0].1, thought(ENGLISH));
        assert_eq!(delivered[1].1.trim(), "Part one.");
        assert_eq!(delivered[3].1, "Part two.");
        assert_eq!(turn.effects.releases.get(), 1);
        turn.running.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn resumed_turn_translates_restart_backlog_and_resumed_thought_once() {
    let _live = translate_with(korean()).await;
    for written_after_reattach in [true, false] {
        let resume = async {
            let turn = Resumed::new().await;
            if !written_after_reattach {
                turn.write_second().await;
            }
            tokio::join!(turn.settle(), async {
                turn.shows(KOREAN).await;
                if written_after_reattach {
                    turn.write_second().await;
                }
                turn.shows(SECOND_KO).await;
                turn.proceed();
            });
            turn.assert_delivered([KOREAN, SECOND_KO], 2).await;
        };
        await_within(resume, WAIT_CAP).await;
    }
}

#[tokio::test]
async fn first_recovery_after_terminal_translates_both_existing_and_new_receipts() {
    let (release, waiting) = tokio::sync::watch::channel(false);
    let _live = translate_with(post(async move |Json(body): Json<Value>| {
        let mut waiting = waiting.clone();
        waiting.wait_for(|released| *released).await.unwrap();
        let second = body["prompt"].as_str().unwrap().contains(SECOND);
        Json(json!({"content": if second { SECOND_KO } else { KOREAN }}))
    }))
    .await;
    let mut turn = Resumed::new().await;
    let original = messages(&turn.port)[0].0;
    turn.effects.queued.set(true);
    turn.write_second().await;
    turn.proceed();
    await_within(&mut turn.running, WAIT_CAP)
        .await
        .unwrap()
        .unwrap();
    assert!(
        turn.recorded("Part one. Part two.")
            .await
            .terminal
            .is_some()
    );
    await_within(turn.settle(), WAIT_CAP).await;
    assert_eq!(
        (turn.effects.releases.get(), turn.effects.claims.get()),
        (1, 1)
    );
    assert_eq!(turn.thoughts(), [ENGLISH, SECOND]);
    let mut expected = messages(&turn.port);
    assert_eq!(expected[0].0, original);
    assert_eq!(expected[1].1.trim(), "Part one.");
    assert_eq!(expected[3].1, "Part two.");
    expected[0].1 = thought(KOREAN);
    expected[2].1 = thought(SECOND_KO);
    release.send(true).unwrap();
    turn.shows(KOREAN).await;
    turn.shows(SECOND_KO).await;
    assert_eq!(messages(&turn.port), expected);
}

async fn delayed_translation(
    slow: &'static str,
    translated: &'static str,
) -> (
    impl Drop,
    tokio::sync::mpsc::UnboundedReceiver<bool>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (requested, requests) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answered) = tokio::sync::oneshot::channel();
    let answered = Arc::new(Mutex::new(Some(answered)));
    let live = translate_with(post(async move |Json(body): Json<Value>| {
        let matches = body["prompt"].as_str().unwrap().contains(slow);
        let first = matches.then(|| answered.lock().unwrap().take()).flatten();
        let _ = requested.send(matches);
        let Some(first) = first else {
            return std::future::pending().await;
        };
        first.await.unwrap();
        Json(json!({"content": translated}))
    }))
    .await;
    (live, requests, answer)
}

#[tokio::test]
async fn completed_turn_releases_next_input_before_last_thought_translation_edits_its_receipt() {
    let (_live, mut requests, answer) = delayed_translation(SECOND, SECOND_KO).await;
    let turn = Resumed::new().await;
    turn.translate_first().await;
    turn.effects.queued.set(true);
    let finish = async {
        turn.write_second().await;
        assert!(
            await_within(requests.recv(), WAIT_CAP).await.unwrap(),
            "re-requested first thought"
        );
        turn.shows(SECOND).await;
        let original = messages(&turn.port)[2].0;
        turn.proceed();
        original
    };
    let (_, original) = await_within(async { tokio::join!(turn.settle(), finish) }, WAIT_CAP).await;
    assert_eq!(turn.effects.releases.get(), 1);
    assert_eq!(turn.effects.claims.get(), 1);
    assert_eq!(turn.edits(), 1);
    assert_eq!(turn.thoughts(), [KOREAN, SECOND]);
    let mut expected = messages(&turn.port);
    assert_eq!(expected[2], (original, thought(SECOND)));
    assert_eq!(expected[1].1.trim(), "Part one.");
    assert_eq!(expected[3].1, "Part two.");
    let state = survey(turn.turn.root.path(), 7).unwrap().remove(0);
    assert_eq!(state.ended, Some(Stage::Complete));
    assert_eq!(
        expected.last().unwrap().1,
        state.restore_plan().unwrap().footer.payload
    );
    let ledger = turn.turn.dir().join("100.json");
    let sealed = std::fs::read(&ledger).unwrap();
    let translated = thought(SECOND_KO);
    let applied = turn.live().apply_translation(1, 0, translated.clone());
    assert!(!applied.unwrap());
    expected[2].1 = translated;
    let decoy = Evidence {
        id: id(2000),
        channel: 7,
        bot: 9,
        content: thought(SECOND),
    };
    expected.push((decoy.id, decoy.content.clone()));
    turn.port.messages.lock().unwrap().push(decoy);
    answer
        .send(())
        .expect("normal completion cancelled the last translation");
    turn.shows(SECOND_KO).await;
    assert_eq!(messages(&turn.port), expected);
    assert_eq!(std::fs::read(ledger).unwrap(), sealed);
    turn.running.await.unwrap().unwrap();
}

#[tokio::test]
async fn resumed_turn_keeps_observing_while_translation_edit_is_blocked() {
    let (requested, mut requests) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let _live = translate_with(post(async move |Json(body): Json<Value>| {
        let second = body["prompt"].as_str().unwrap().contains(SECOND);
        requested.send(second).unwrap();
        Json(json!({"content": if second { SECOND_KO } else { KOREAN }}))
    }))
    .await;
    let resume = async {
        let turn = Resumed::new().await;
        let (finish, blocked) = tokio::sync::oneshot::channel();
        *turn.port.blocked.lock().unwrap() = Some(blocked);
        let recovered = async { while !turn.recover().await {} };
        tokio::join!(recovered, async {
            let sent = async || (turn.edits() > 0).then_some(()).ok_or_else(String::new);
            poll_within(sent, WAIT_CAP, "edit").await.unwrap();
            turn.write_second().await;
            while !await_within(requests.recv(), WAIT_CAP).await.unwrap() {}
            assert_eq!(turn.thoughts(), [ENGLISH]);
            tokio::time::pause();
            tokio::time::advance(std::time::Duration::from_secs(10)).await;
            tokio::time::resume();
            tokio::task::yield_now().await;
            finish.send(()).unwrap();
            turn.shows(SECOND_KO).await;
            turn.proceed();
        });
        turn.assert_delivered([KOREAN, SECOND_KO], 2).await;
    };
    await_within(resume, WAIT_CAP * 2).await;
}

#[tokio::test]
async fn translation_slower_than_one_recovery_window_reaches_the_next_window() {
    for (slow, translated, ended_between_windows, relay_busy) in [
        (ENGLISH, KOREAN, false, false),
        (ENGLISH, KOREAN, false, true),
        (ENGLISH, KOREAN, true, false),
        (SECOND, SECOND_KO, true, false),
    ] {
        let (_live, mut requests, answer) = delayed_translation(slow, translated).await;
        let resume = async {
            let turn = Resumed::new().await;
            let unconfirmed = slow == SECOND;
            if unconfirmed {
                turn.write_second().await;
                *turn.port.lose_ack_for.lock().unwrap() = Some(thought(SECOND));
                *turn.port.minted.lock().unwrap() = Some(id(1001));
                turn.port.messages.lock().unwrap().push(Evidence {
                    id: id(999),
                    channel: 7,
                    bot: 9,
                    content: thought(SECOND),
                });
            }
            let mut busy = turn.occupy_relay(relay_busy).await;
            let translating = Cell::new(false);
            let first_window = async {
                while !translating.get() {
                    assert!(!turn.recover().await);
                    drop(busy.take());
                }
            };
            tokio::join!(first_window, async {
                while !await_within(requests.recv(), WAIT_CAP).await.unwrap() {}
                translating.set(true);
                tokio::time::pause();
                tokio::time::advance(std::time::Duration::from_secs(11)).await;
                tokio::time::resume();
            });
            assert!(!turn.thoughts().iter().any(|text| text == translated));
            answer.send(()).unwrap();
            let mut others = Translations::default();
            if ended_between_windows {
                let owner = Translations::of((turn.turn.lease.key, turn.header.execution_nonce));
                await_within(async { owner.lock().await.ready().await }, WAIT_CAP).await;
                let other = |i| {
                    (
                        i,
                        0,
                        format!("Checking another pending request number {i}."),
                    )
                };
                others.start((0..64).map(other).collect());
                if !unconfirmed {
                    turn.write_second().await;
                }
                turn.proceed();
                turn.port
                    .messages
                    .lock()
                    .unwrap()
                    .retain(|message| message.id != id(999));
                turn.settle().await;
                turn.shows(translated).await;
                assert!(Arc::try_unwrap(owner).is_ok());
            } else {
                let busy = turn.occupy_relay(relay_busy).await;
                tokio::join!(turn.settle(), async {
                    turn.shows(KOREAN).await;
                    drop(busy);
                    turn.write_second().await;
                    turn.proceed();
                });
            }
            let thoughts =
                [ENGLISH, SECOND].map(|text| if text == slow { translated } else { text });
            turn.assert_delivered(thoughts, usize::from(!ended_between_windows))
                .await;
        };
        await_within(resume, WAIT_CAP * 2).await;
    }
}

#[tokio::test]
async fn aborted_translation_never_answers_another_turn_with_the_same_thought() {
    for cleared in [false, true] {
        let (requested, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (mut answer, answered) = tokio::sync::oneshot::channel::<()>();
        let answered = Arc::new(Mutex::new(Some(answered)));
        let _live = translate_with(post(async move || {
            let first = answered.lock().unwrap().take();
            requested.send(()).unwrap();
            let Some(answered) = first else {
                return Json(json!({"content": SECOND_KO}));
            };
            answered.await.unwrap();
            Json(json!({"content": KOREAN}))
        }))
        .await;
        let Resumed { turn, header, .. } = Resumed::new().await;
        let open = (turn.lease.key, header.execution_nonce);
        let thought = vec![(0, 0, ENGLISH.to_owned())];
        Translations::of(open).lock().await.start(thought.clone());
        await_within(requests.recv(), WAIT_CAP).await.unwrap();
        if cleared {
            close_for_clear(turn.root.path(), &turn.gate, turn.epoch(), 7, open.1)
                .await
                .unwrap();
        } else {
            *Translations::of(open).lock().await = Translations::default();
        }
        await_within(answer.closed(), READ_TIMEOUT).await;
        let mut next = Translations::default();
        next.start(thought);
        await_within(next.ready(), WAIT_CAP).await;
        assert_eq!(next.next_ready(), Some((0, 0, SECOND_KO.into())));
    }
}

#[tokio::test]
async fn resumed_turn_finishes_when_posted_thought_was_deleted() {
    let _live = translate_with(korean()).await;
    let resume = async {
        let turn = Resumed::new().await;
        turn.port.messages.lock().unwrap()[0].channel = 0;
        tokio::join!(turn.settle(), async {
            turn.write_second().await;
            turn.shows(SECOND_KO).await;
            turn.proceed();
        });
        turn.assert_delivered([ENGLISH, SECOND_KO], 1).await;
    };
    await_within(resume, WAIT_CAP).await;
}

struct FirstObserved(Option<String>);

impl RecordedObserver for FirstObserved {
    async fn discard(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    async fn bind(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        self.0 = Some(prompt.output.body.clone());
        Err("first observation recorded".into())
    }
}

#[tokio::test]
async fn resumed_turn_observes_output_between_snapshot_and_attach() {
    let turn = Resumed::new().await;
    let open = turn.recorded("Part one. ").await;
    turn.write_second().await;
    let relay = (turn.relay_dir.as_path(), &turn.header, turn.turn.lease.key);
    let authority = (&turn.turn.gate, turn.turn.epoch());
    let mut first = FirstObserved(None);
    let recovered = recover_prompt(relay, &open, None, authority, &mut first);
    assert!(await_within(recovered, WAIT_CAP).await.is_err());
    assert_eq!(first.0.as_deref(), Some("Part one. Part two."));
}
