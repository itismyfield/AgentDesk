use std::io::Write;
use std::process::Stdio;

use axum::Json;
use axum::routing::{MethodRouter, post};
use serde_json::{Value, json};

use super::super::recovery::{close_for_clear, translations_of};
use super::super::translate::{Translations, tests::serve};
use super::*;
use crate::services::agy_acp::relay::launch::{RecordedObserver, recover_prompt};
use crate::services::agy_acp::relay::output::{
    Activity, RecordedPrompt, RecordedTerminal, StopReason, TurnOutput,
};
use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};
use crate::services::session_host::HostRecovery;
use crate::services::tui_o::shadow::THINKING_LABEL;
use crate::services::tui_o::store::agy_delivery::{Journal, survey};
use crate::services::tui_o::store::tool_card_switch::ToolCardSwitch;
use crate::services::tui_o::writer::confirm::READ_TIMEOUT;
use crate::test_support::wait::poll_within;

const ENGLISH: &str = "Checking the status of the current request.";
const KOREAN: &str = "현재 요청의 상태를 확인합니다.";

struct Recorded {
    root: tempfile::TempDir,
    key: TurnKey,
    lease: TurnLease,
    gate: OwnershipGate,
}

impl Recorded {
    fn new() -> Self {
        let key = TurnKey {
            destination: id(7),
            id: id(100),
            nonce: Uuid::new_v4(),
        };
        let gate = OwnershipGate::default();
        gate.acquired();
        Self {
            root: tempfile::tempdir().unwrap(),
            key,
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
    let f = Recorded::new();
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    let mut output = output();
    let en = format!("{THINKING_LABEL}{ENGLISH}");
    let ko = format!("{THINKING_LABEL}{KOREAN}");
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
    assert_eq!(port.calls.load(Ordering::Relaxed), 1);
    assert_eq!(port.edits.load(Ordering::Relaxed), 1);
    assert_eq!(messages(&port), [(message, ko)]);
}

#[tokio::test]
async fn unconfirmed_english_post_keeps_its_witness_when_translation_arrives() {
    let f = Recorded::new();
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let output = output();
    let ko = format!("{THINKING_LABEL}{KOREAN}");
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
    assert_eq!(english[0].1, format!("{THINKING_LABEL}{ENGLISH}"));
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

#[tokio::test]
async fn late_translation_after_seal_is_discarded_without_damage() {
    let f = Recorded::new();
    let root = f.root.path();
    let epoch = f.epoch();
    let execution = Uuid::new_v4();
    let port = Wire::default();
    let mut live =
        LiveReplay::reserve_recorded(root, &f.gate, epoch, f.lease, (execution, &[], None), None)
            .unwrap();
    let output = output();
    live.capture(root, &output, None).unwrap();
    live.drain_all(&port, &Delivery).await.unwrap();
    drop(live);
    let plan = Plan::record(
        Seal {
            steered: Vec::new(),
            key: f.key,
            last_seq: 41,
            terminal: Terminal::Done {
                conversation: f.key.nonce,
                sha256: hash(&output.body),
                body: output.body.clone(),
                split_version: 1,
            },
        },
        None,
        Some("-# 완료".into()),
    )
    .unwrap();
    Journal::live_recorded(root, f.lease, (execution, &[], None), None, false)
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
    let path = f.dir().join("100.json");
    let sealed = std::fs::read(&path).unwrap();
    let mut live =
        LiveReplay::open_recorded(root, &f.gate, epoch, f.lease, execution, None).unwrap();
    assert!(
        !live
            .apply_translation(0, 0, format!("{THINKING_LABEL}{KOREAN}"))
            .unwrap()
    );
    drop(live);
    assert_eq!(std::fs::read(path).unwrap(), sealed);
    assert_eq!(survey(root, 7).unwrap().len(), 1);
    assert!(
        finish_recorded(
            root,
            &f.gate,
            epoch,
            &plan,
            &port,
            &Delivery,
            &Effects::default()
        )
        .await
        .unwrap()
    );
    let contents: Vec<_> = messages(&port).into_iter().map(|(_, text)| text).collect();
    assert_eq!(
        contents,
        [
            format!("{THINKING_LABEL}{ENGLISH}"),
            output.body,
            "-# 완료".into()
        ]
    );
    assert_eq!(port.edits.load(Ordering::Relaxed), 0);
}

const SECOND: &str = "Verifying the pending card before the final reply.";
const SECOND_KO: &str = "최종 답변 전에 대기 중인 카드를 검증합니다.";
const SESSION: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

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
        let turn = Recorded {
            root: tempfile::tempdir_in("/tmp").unwrap(),
            ..Recorded::new()
        };
        let (root, lease) = (turn.root.path().to_owned(), turn.lease);
        let (relay_dir, fifo) = (root.join("relay"), root.join("held"));
        let mkfifo = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(mkfifo.unwrap().success());
        let header = Header::new(7, Uuid::new_v4(), "fixture".into());
        let relay = Relay::create(&relay_dir, header.clone()).unwrap();
        let chunk = |kind: &str, text: &str| {
            let content = json!({"type": "text", "text": text});
            let update = json!({"sessionUpdate": kind, "content": content});
            let params = json!({"sessionId": SESSION, "update": update});
            json!({"jsonrpc": "2.0", "method": "session/update", "params": params})
        };
        let script = format!(
            r#"set -e
read -r prompt
printf '%s\n' '{}' '{}'
read -r go < "$1"
printf '%s\n' '{}' '{}'
read -r go < "$1"
printf '%s\n' '{}'"#,
            chunk("agent_thought_chunk", ENGLISH),
            chunk("agent_message_chunk", "Part one. "),
            chunk("agent_thought_chunk", SECOND),
            chunk("agent_message_chunk", "Part two."),
            json!({"jsonrpc": "2.0", "id": 1, "result": {"stopReason": "end_turn"}}),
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
            output::recorded_prompt(&self.relay_dir, &self.header, self.turn.key)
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

    async fn settle(&self) {
        let edits = self.edits();
        while !self.recover().await {
            assert_eq!(
                self.edits(),
                edits,
                "the window closed before the turn ended"
            );
        }
    }

    async fn assert_delivered(self, thoughts: [&str; 2], edits: usize) {
        assert_eq!(self.thoughts(), thoughts);
        assert_eq!(messages(&self.port)[2].1, "Part one. Part two.");
        assert_eq!(self.edits(), edits);
        assert_eq!(self.effects.releases.get(), 1);
        self.running.await.unwrap().unwrap();
    }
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
        let mut live = turn.live();
        live.apply_translation(0, 0, format!("{THINKING_LABEL}{KOREAN}"))
            .unwrap();
        if read_failure {
            *turn.port.unavailable.lock().unwrap() = Some((message, false));
        } else {
            *turn.port.next.lock().unwrap() = Some(Post::NotSent("refused".into()));
        }
        live.drain_all(&turn.port, &Delivery).await.unwrap();
        drop(live);
        *turn.port.unavailable.lock().unwrap() = Some((message, true));
        turn.write_second().await;
        turn.proceed();
        await_within(turn.settle(), READ_TIMEOUT).await;
        let delivered = messages(&turn.port);
        assert_eq!(delivered[0].1, format!("{THINKING_LABEL}{ENGLISH}"));
        assert_eq!(delivered[2].1, "Part one. Part two.");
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
async fn resumed_turn_settles_without_waiting_for_translation_or_reediting() {
    let (requested, mut requests) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let silent = post(async move |Json(body): Json<Value>| {
        requested.send(body["prompt"].clone()).unwrap();
        std::future::pending::<()>().await
    });
    let _live = translate_with(silent).await;
    let resume = async {
        let turn = Resumed::new().await;
        let mut live = turn.live();
        let translated = format!("{THINKING_LABEL}{KOREAN}");
        assert!(live.apply_translation(0, 0, translated).unwrap());
        live.drain_all(&turn.port, &Delivery).await.unwrap();
        drop(live);
        turn.write_second().await;
        let mut asked = String::new();
        tokio::join!(turn.settle(), async {
            while !asked.contains(SECOND) {
                let request = await_within(requests.recv(), WAIT_CAP).await.unwrap();
                asked.push_str(request.as_str().unwrap());
            }
            turn.proceed();
        });
        assert!(!asked.contains(ENGLISH));
        turn.assert_delivered([KOREAN, SECOND], 1).await;
    };
    await_within(resume, WAIT_CAP).await;
}

#[tokio::test]
async fn completed_turn_releases_next_input_before_last_thought_translation_edits_its_receipt() {
    let (requested, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (answer, answered) = tokio::sync::oneshot::channel::<()>();
    let answered = Arc::new(Mutex::new(Some(answered)));
    let _live = translate_with(post(async move |Json(body): Json<Value>| {
        if body["prompt"].as_str().unwrap().contains(SECOND) {
            let wait = answered.lock().unwrap().take().unwrap();
            requested.send(()).unwrap();
            wait.await.unwrap();
            Json(json!({"content": SECOND_KO}))
        } else {
            Json(json!({"content": KOREAN}))
        }
    }))
    .await;
    let turn = Resumed::new().await;
    turn.effects.queued.set(true);
    let (_, original) = await_within(
        async {
            tokio::join!(turn.settle(), async {
                turn.shows(KOREAN).await;
                turn.write_second().await;
                requests.recv().await.unwrap();
                turn.shows(SECOND).await;
                let original = messages(&turn.port)[1].0;
                turn.proceed();
                original
            })
        },
        WAIT_CAP,
    )
    .await;
    assert_eq!(turn.effects.releases.get(), 1);
    assert_eq!(turn.effects.claims.get(), 1);
    let mut expected = messages(&turn.port);
    assert_eq!(expected[1], (original, format!("{THINKING_LABEL}{SECOND}")));
    assert_eq!(expected[2].1, "Part one. Part two.");
    assert!(expected.last().unwrap().1.contains("완료"));
    let ledger = turn.turn.dir().join("100.json");
    let sealed = std::fs::read(&ledger).unwrap();
    assert!(survey(turn.turn.root.path(), 7).unwrap()[0].is_terminal());
    expected[1].1 = format!("{THINKING_LABEL}{SECOND_KO}");
    let decoy = Evidence {
        id: id(2000),
        channel: 7,
        bot: 9,
        content: format!("{THINKING_LABEL}{SECOND}"),
    };
    expected.push((decoy.id, decoy.content.clone()));
    turn.port.messages.lock().unwrap().push(decoy);
    answer.send(()).expect("normal completion cancelled the last translation");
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
    for (slow, translated, ended_between_windows) in [
        (ENGLISH, KOREAN, false),
        (ENGLISH, KOREAN, true),
        (SECOND, SECOND_KO, true),
    ] {
        let (requested, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (answer, answered) = tokio::sync::oneshot::channel::<()>();
        let answered = Arc::new(Mutex::new(Some(answered)));
        let _live = translate_with(post(async move |Json(body): Json<Value>| {
            let first = body["prompt"].as_str().unwrap().contains(slow);
            let first = first.then(|| answered.lock().unwrap().take()).flatten();
            let Some(answered) = first else {
                return std::future::pending().await;
            };
            requested.send(()).unwrap();
            answered.await.unwrap();
            Json(json!({"content": translated}))
        }))
        .await;
        let resume = async {
            let turn = Resumed::new().await;
            let unconfirmed = slow == SECOND;
            if unconfirmed {
                turn.write_second().await;
                *turn.port.next.lock().unwrap() = Some(Post::Unknown("ack missing".into()));
                *turn.port.minted.lock().unwrap() = Some(id(1001));
                turn.port.messages.lock().unwrap().push(Evidence {
                    id: id(999),
                    channel: 7,
                    bot: 9,
                    content: format!("{THINKING_LABEL}{SECOND}"),
                });
            }
            let (settled, ()) = tokio::join!(turn.recover(), async {
                await_within(requests.recv(), WAIT_CAP).await.unwrap();
                tokio::time::pause();
                tokio::time::advance(std::time::Duration::from_secs(11)).await;
                tokio::time::resume();
            });
            assert!(!settled);
            assert!(!turn.thoughts().iter().any(|text| text == translated));
            answer.send(()).unwrap();
            let mut others = Translations::new();
            if ended_between_windows {
                let owner = translations_of((turn.turn.key, turn.header.execution_nonce));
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
                assert!(Arc::try_unwrap(owner).is_ok());
            } else {
                tokio::join!(turn.settle(), async {
                    turn.shows(KOREAN).await;
                    turn.write_second().await;
                    turn.proceed();
                });
            }
            let thoughts =
                [ENGLISH, SECOND].map(|text| if text == slow { translated } else { text });
            turn.assert_delivered(thoughts, 1).await;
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
        let open = (turn.key, header.execution_nonce);
        let thought = vec![(0, 0, ENGLISH.to_owned())];
        translations_of(open).lock().await.start(thought.clone());
        await_within(requests.recv(), WAIT_CAP).await.unwrap();
        if cleared {
            close_for_clear(turn.root.path(), &turn.gate, turn.epoch(), 7, open.1)
                .await
                .unwrap();
        } else {
            translations_of(open).lock().await.abort();
        }
        await_within(answer.closed(), READ_TIMEOUT).await;
        let mut next = Translations::new();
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
    let relay = (turn.relay_dir.as_path(), &turn.header, turn.turn.key);
    let authority = (&turn.turn.gate, turn.turn.epoch());
    let mut first = FirstObserved(None);
    let recovered = recover_prompt(relay, &open, None, authority, &mut first);
    assert!(await_within(recovered, WAIT_CAP).await.is_err());
    assert_eq!(first.0.as_deref(), Some("Part one. Part two."));
}
