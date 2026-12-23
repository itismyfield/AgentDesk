use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::db::turns::TerminalOutcome;
use crate::services::agy_acp::recorded_steering::{SteeringOffer, cancel_recovered};
use crate::services::agy_acp::relay::output::Segments;
use crate::services::agy_acp::relay::steering::{Steered, steering_outcome};
use crate::services::agy_acp::relay::{retire_quiet, sealed_quiet};
use crate::services::tui_o::ownership;
use crate::services::tui_o::store::agy_delivery::{QueueEvidence, TurnLease, survey};
use crate::services::tui_o::writer::agy_delivery::recovery_tests::{
    Delivery, Wire, contents, seal, share,
};
use crate::services::tui_o::writer::agy_delivery::{Effect, Projection, autonomous};

const THREAD: &str = "019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77";
const CHANNEL: u64 = 41;

struct Agent {
    dialect: Dialect,
    peer: Peer,
}

impl Agent {
    fn session(&self) -> &'static str {
        if self.dialect == Dialect::Codex {
            THREAD
        } else {
            SESSION
        }
    }

    fn opened(&self) -> Value {
        let mode = match self.dialect {
            Dialect::Agy => "default",
            Dialect::Claude => "bypassPermissions",
            Dialect::Codex => "agent-full-access",
        };
        json!({"sessionId": self.session(), "configOptions": [{"id": "mode", "currentValue": mode}]})
    }

    async fn reply(&mut self, id: impl Into<Value>, result: Value) {
        self.peer
            .send(json!({"jsonrpc": "2.0", "id": id.into(), "result": result}))
            .await;
    }

    async fn refuse(&mut self, id: u64, error: Value) {
        self.peer
            .send(json!({"jsonrpc": "2.0", "id": id, "error": error}))
            .await;
    }

    async fn greet(&mut self) {
        let id = self.peer.request("initialize").await;
        let name = match self.dialect {
            Dialect::Agy => "antigravity",
            Dialect::Claude => "@agentclientprotocol/claude-agent-acp",
            Dialect::Codex => "@agentclientprotocol/codex-acp",
        };
        self.reply(
            id,
            json!({"protocolVersion": 1, "agentInfo": {"name": name},
                "agentCapabilities": {"sessionCapabilities": {"resume": {}, "systemPrompt": {}}}}),
        )
        .await;
    }

    async fn open(&mut self) -> u64 {
        self.greet().await;
        let id = self.peer.request("session/new").await;
        self.reply(id, self.opened()).await;
        self.peer.request("session/prompt").await
    }

    async fn end(&mut self, id: u64) {
        self.reply(id, json!({"stopReason": "end_turn"})).await;
    }

    async fn update(&mut self, update: Value) {
        let params = json!({"sessionId": self.session(), "update": update});
        self.peer
            .send(json!({"jsonrpc": "2.0", "method": "session/update", "params": params}))
            .await;
    }

    async fn say(&mut self, text: &str) {
        self.update(
            json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1",
            "content": {"type": "text", "text": text}}),
        )
        .await;
    }

    async fn ask(&mut self, id: &str) {
        let params = json!({"sessionId": self.session(),
            "options": [{"kind": "allow_once", "optionId": "once"}]});
        self.peer
            .send(
                json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                "params": params}),
            )
            .await;
    }

    async fn frame(&mut self) -> Value {
        let line = self.peer.0.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn allowed(&mut self, id: &str) {
        let frame = self.frame().await;
        assert_eq!(frame["id"], id, "{frame}");
        assert_eq!(frame["result"]["outcome"]["optionId"], "once", "{frame}");
    }

    async fn over(&mut self) {
        self.update(match self.dialect {
            Dialect::Codex => json!({"sessionUpdate": "session_info_update",
                "_meta": {"codex": {"threadStatus": {"type": "idle"}}}}),
            _ => json!({"sessionUpdate": "usage_update", "used": 1, "size": 100,
                "cost": {"amount": 0.1, "currency": "USD"}}),
        })
        .await;
    }
}

struct Quiet;

impl Projection for Quiet {
    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        Ok(())
    }

    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}

struct Stream {
    root: tempfile::TempDir,
    relay: TestRelay,
    gate: Arc<OwnershipGate>,
    epoch: u64,
    agent: Agent,
}

impl Stream {
    async fn start(dialect: Dialect) -> Self {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let (relay, peer) = Peer::start_as(root.path(), dialect.id()).await;
        let gate = ownership::gate(dialect.id());
        Self {
            root,
            relay,
            epoch: gate.acquired(),
            gate,
            agent: Agent { dialect, peer },
        }
    }

    async fn settled(dialect: Dialect) -> Self {
        let mut stream = Self::start(dialect).await;
        let mut seen = Observation::default();
        let agent = &mut stream.agent;
        let (done, ()) = tokio::join!(
            prompt_recorded(
                &stream.relay.launch,
                stream.relay.request(None),
                (stream.gate.as_ref(), stream.epoch),
                &mut seen,
            ),
            async {
                let id = agent.open().await;
                agent.say("first").await;
                agent.end(id).await;
            }
        );
        done.unwrap();
        assert_eq!(seen.bound.as_deref(), Some(agent.session()));
        stream.relay.launch.command.clear();
        stream
    }

    fn execution(&self) -> Uuid {
        self.relay.launch.header().execution_nonce
    }

    fn next(&self) -> RecordedRequest<'static> {
        RecordedRequest {
            key: TurnKey {
                id: NonZeroU64::new(20).unwrap(),
                nonce: Uuid::new_v4(),
                ..self.relay.key
            },
            prompt: "followup",
            system: None,
            model: None,
            resume: Some(self.agent.session()),
            cancel: None,
            budget: WAIT_CAP,
        }
    }

    fn watch(&self, wire: &Wire) {
        let launch = &self.relay.launch;
        autonomous::watch(
            self.root.path().to_owned(),
            (launch.dir().to_owned(), launch.header().clone()),
            self.gate.clone(),
            (share(wire), Delivery, Quiet),
        );
    }

    async fn restart(&mut self) {
        self.gate.lost();
        self.epoch = self.gate.acquired();
        until(|| !autonomous::watched(CHANNEL, self.execution())).await;
    }

    fn journals(&self) -> Vec<Value> {
        survey(self.root.path(), CHANNEL)
            .unwrap()
            .iter()
            .map(|state| serde_json::to_value(state).unwrap())
            .collect()
    }

    fn open_journals(&self) -> usize {
        let journals = self.journals();
        journals
            .iter()
            .filter(|state| state["ended"].is_null())
            .count()
    }

    fn sealed(&self) -> Option<(String, String, u64)> {
        let journals = self.journals();
        assert!(journals.len() < 2, "{journals:?}");
        let journal = journals
            .first()
            .filter(|state| state["ended"] == "Complete")?;
        let recorded = &journal["recorded"];
        Some((
            recorded["terminal"]["Done"]["body"].as_str()?.to_owned(),
            recorded["footer"].as_str()?.to_owned(),
            journal["last_seq"].as_u64()?,
        ))
    }

    async fn logged(&self, needle: &str) {
        until(|| {
            records(&self.relay).iter().any(|entry| {
                matches!(&entry.record, Record::Inbound { raw, .. }
                    if String::from_utf8_lossy(raw).contains(needle))
            })
        })
        .await;
    }

    fn replies(&self) -> usize {
        records(&self.relay)
            .iter()
            .filter(|entry| {
                matches!(&entry.record, Record::Accepted { action, .. }
                    if action.key.starts_with("reply:"))
            })
            .count()
    }
}

async fn until(mut done: impl FnMut() -> bool) {
    while !done() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn skip(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
}

#[tokio::test]
async fn stop_reaches_a_recovered_prompt_while_its_driver_holds_the_seat() {
    for dialect in Dialect::ALL {
        await_within(
            async {
                let Stream {
                    root: _root,
                    relay,
                    gate,
                    epoch,
                    mut agent,
                } = Stream::start(dialect).await;
                let authority = (gate.as_ref(), epoch);
                let source = (relay.launch.dir(), relay.launch.header(), relay.key);
                let written = Arc::new(Notify::new());
                let mut seen = Observation {
                    written: Some(written.clone()),
                    ..Observation::default()
                };
                let request = relay.request(None);
                let prompt = tokio::select! {
                    done = prompt_recorded(&relay.launch, request, authority, &mut seen) =>
                        panic!("the first driver ended early: {done:?}"),
                    id = async {
                        let id = agent.open().await;
                        written.notified().await;
                        id
                    } => id,
                };
                let open = snapshot(&relay, relay.key);
                assert!(open.terminal.is_none());
                let began = Instant::now();
                let mut observer = Observation::default();
                let mut recovery = Box::pin(async {
                    while began.elapsed() < Duration::from_secs(10) {
                        let done = recover_prompt(source, &open, None, authority, &mut observer);
                        assert!(done.await.unwrap().is_none());
                        tokio::task::yield_now().await;
                    }
                });
                tokio::select! {
                    () = &mut recovery => panic!("recovery ended before the stop"),
                    () = until(|| active(CHANNEL).is_some()) => {}
                }
                skip(Duration::from_secs(11)).await;
                recovery.await;
                assert!(
                    active(CHANNEL)
                        .is_some_and(|seat| seat.recovered(source.1, relay.key).is_some()),
                    "{dialect:?} lost its recovered seat"
                );
                for _ in 0..2 {
                    assert!(cancel_recovered(relay.key, source.1.execution_nonce));
                }
                assert_eq!(agent.frame().await["method"], "session/cancel");
                agent
                    .reply(prompt, json!({"stopReason": "cancelled"}))
                    .await;
                until(|| active(CHANNEL).is_none()).await;
                assert!(matches!(
                    snapshot(&relay, relay.key).terminal,
                    Some((
                        _,
                        output::RecordedTerminal::Stop(output::StopReason::Cancelled)
                    ))
                ));
                assert_eq!(relay.accepted("session/cancel"), 1, "{dialect:?}");
                assert_eq!(relay.accepted("session/prompt"), 1, "{dialect:?}");
            },
            WAIT_CAP,
        )
        .await;
    }
}

#[tokio::test]
async fn a_request_left_by_the_previous_turn_is_answered_once_before_the_next_prompt() {
    for dialect in Dialect::ALL {
        await_within(
            async {
                let mut stream = Stream::settled(dialect).await;
                stream.agent.ask("late").await;
                stream.logged("late").await;
                stream
                    .relay
                    .launch
                    .inspect_resident_setup(Some(stream.agent.session()))
                    .await
                    .unwrap();
                let request = stream.next();
                let agent = &mut stream.agent;
                let mut seen = Observation::default();
                let (done, ()) = tokio::join!(
                    prompt_recorded(
                        &stream.relay.launch,
                        request,
                        (stream.gate.as_ref(), stream.epoch),
                        &mut seen,
                    ),
                    async {
                        agent.allowed("late").await;
                        let id = agent.peer.request("session/prompt").await;
                        agent.say("delivered").await;
                        agent.end(id).await;
                    }
                );
                done.unwrap();
                assert_eq!(seen.terminal.as_deref(), Some("delivered"));
                assert_eq!(stream.replies(), 1, "{dialect:?}");
                assert_eq!(stream.relay.accepted("session/prompt"), 2);
                assert_eq!(stream.relay.accepted("session/cancel"), 0);
            },
            WAIT_CAP,
        )
        .await;
    }
}

#[tokio::test]
async fn settle_cancels_once_when_the_answer_does_not_clear_the_request() {
    for clears in [true, false] {
        await_within(
            async {
                let mut stream = Stream::settled(Dialect::Claude).await;
                let unread = ["a", "b"].map(|id| id.repeat(1 << 20));
                for id in &unread {
                    stream.agent.ask(id).await;
                }
                stream.logged(&unread[1]).await;
                let request = stream.next();
                let launch = &stream.relay.launch;
                let agent = &mut stream.agent;
                let mut seen = Observation::default();
                let (done, ()) = tokio::join!(
                    prompt_recorded(
                        launch,
                        request,
                        (stream.gate.as_ref(), stream.epoch),
                        &mut seen,
                    ),
                    async {
                        let mut log = Prefix::open(launch.dir(), launch.header()).unwrap();
                        for key in ["reply:", "cancel:"] {
                            until(|| {
                                let end = log.durable_end().unwrap();
                                std::iter::from_fn(|| log.next_until(end).unwrap()).any(|entry| {
                                    matches!(entry.record, Record::Accepted { action, .. }
                                        if action.key.starts_with(key))
                                })
                            })
                            .await;
                            if clears && key == "cancel:" {
                                break;
                            }
                            skip(Duration::from_secs(3)).await;
                        }
                        if !clears {
                            return;
                        }
                        agent.ask("during").await;
                        for id in &unread {
                            agent.allowed(id).await;
                        }
                        assert_eq!(agent.frame().await["method"], "session/cancel");
                        let refused = agent.frame().await;
                        assert_eq!(refused["id"], "during");
                        assert_eq!(refused["result"]["outcome"]["outcome"], "cancelled");
                        let id = agent.peer.request("session/prompt").await;
                        agent.ask("inside").await;
                        agent.allowed("inside").await;
                        agent.end(id).await;
                    }
                );
                if clears {
                    done.unwrap();
                } else {
                    assert!(matches!(done, Err(PromptFailure::Unsent(reason))
                        if reason == "activity_not_quiet"));
                }
                assert_eq!(stream.relay.accepted("session/cancel"), 1);
                let prompts = 1 + usize::from(clears);
                assert_eq!(stream.relay.accepted("session/prompt"), prompts);
            },
            WAIT_CAP,
        )
        .await;
    }
}

#[tokio::test]
async fn missing_session_opens_a_new_conversation_and_active_writer_holds_the_front() {
    for (dialect, selector) in [
        (Dialect::Claude, "01234567-1234-4123-8123-0123456789ab"),
        (Dialect::Codex, "01234567-1234-7123-8123-0123456789ab"),
    ] {
        for (error, opens) in [
            (
                json!({"code": -32002, "message": "Resource not found"}),
                true,
            ),
            (
                json!({"code": -32600, "message": "busy",
                    "data": {"reason": "thread_active_writer"}}),
                false,
            ),
            (json!({"code": -32603, "message": "Internal error"}), false),
        ] {
            await_within(
                async {
                    let Stream {
                        root: _root,
                        relay,
                        gate,
                        epoch,
                        mut agent,
                    } = Stream::start(dialect).await;
                    let mut seen = Observation {
                        bound: Some(selector.into()),
                        ..Observation::default()
                    };
                    let request = RecordedRequest {
                        resume: Some(selector),
                        ..relay.request(None)
                    };
                    let drive =
                        prompt_recorded(&relay.launch, request, (gate.as_ref(), epoch), &mut seen);
                    let (done, ()) = tokio::join!(drive, async {
                        agent.greet().await;
                        let id = agent.peer.request("session/resume").await;
                        agent.refuse(id, error).await;
                        if opens {
                            let id = agent.peer.request("session/new").await;
                            agent.reply(id, agent.opened()).await;
                            let id = agent.peer.request("session/prompt").await;
                            agent.end(id).await;
                        }
                    });
                    if opens {
                        done.unwrap();
                        assert_eq!(seen.bound.as_deref(), Some(agent.session()));
                    } else {
                        let Err(PromptFailure::Unsent(reason)) = done else {
                            panic!("the front was not held: {done:?}");
                        };
                        assert!(reason.contains(dialect.label()), "{reason}");
                        assert_eq!(seen.bound.as_deref(), Some(selector));
                    }
                    assert_eq!(relay.accepted("session/new"), usize::from(opens));
                    assert_eq!(relay.accepted("session/prompt"), usize::from(opens));
                },
                WAIT_CAP,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn steering_waits_for_the_recorded_outcome() {
    for (dialect, answer, expected) in [
        (Dialect::Claude, Some("injected"), Steered::Joined),
        (Dialect::Codex, Some("startedNewTurn"), Steered::Joined),
        (Dialect::Claude, Some("promptRequired"), Steered::Declined),
        (Dialect::Codex, Some("failed"), Steered::Declined),
        (Dialect::Codex, None, Steered::Refused),
    ] {
        await_within(
            async {
                let Stream {
                    root: _root,
                    relay,
                    gate,
                    epoch,
                    mut agent,
                } = Stream::start(dialect).await;
                let source = (relay.launch.dir(), relay.launch.header(), relay.key);
                let written = Notify::new();
                let mut seen = Seen(|_: &output::RecordedPrompt| written.notify_one());
                let drive = prompt_recorded(
                    &relay.launch,
                    relay.request(None),
                    (gate.as_ref(), epoch),
                    &mut seen,
                );
                let (done, ()) = tokio::join!(drive, async {
                    let prompt = agent.open().await;
                    written.notified().await;
                    let steer = SteerRequest {
                        header: source.1.clone(),
                        epoch: records(&relay)
                            .iter()
                            .filter_map(|entry| match entry.record {
                                Record::Barrier { epoch, .. } => Some(epoch),
                                _ => None,
                            })
                            .next_back()
                            .unwrap(),
                        key: relay.key,
                        message: 404,
                        original: "steer".into(),
                    };
                    assert!(
                        submit_steering(source.0, steer, &AtomicBool::new(false))
                            .await
                            .unwrap()
                    );
                    let frame = agent.frame().await;
                    assert_eq!(frame["method"], "_session/steering");
                    let id = frame["id"].as_u64().unwrap();
                    assert_eq!(
                        steering_outcome(source, 404, Duration::from_millis(300))
                            .await
                            .unwrap(),
                        Steered::Silent
                    );
                    assert_eq!(
                        steering_outcome(source, 405, Duration::ZERO).await.unwrap(),
                        Steered::Absent
                    );
                    match answer {
                        Some(outcome) => agent.reply(id, json!({"outcome": outcome})).await,
                        None => {
                            agent
                                .refuse(id, json!({"code": -32603, "message": "no"}))
                                .await
                        }
                    }
                    assert_eq!(
                        steering_outcome(source, 404, Duration::from_secs(10))
                            .await
                            .unwrap(),
                        expected
                    );
                    agent.say("answer").await;
                    agent.end(prompt).await;
                });
                done.unwrap();
                let prompt = snapshot(&relay, relay.key);
                assert_eq!(prompt.output.body, "answer");
                assert_eq!(
                    prompt.steered.contains(&404),
                    expected == Steered::Joined,
                    "{answer:?}"
                );
            },
            WAIT_CAP,
        )
        .await;
    }
}

#[tokio::test]
async fn only_new_output_outside_a_prompt_opens_a_segment() {
    await_within(
        async {
            let mut stream = Stream::start(Dialect::Claude).await;
            let agent = &mut stream.agent;
            let mut seen = Observation::default();
            let (done, ()) = tokio::join!(
                prompt_recorded(
                    &stream.relay.launch,
                    stream.relay.request(None),
                    (stream.gate.as_ref(), stream.epoch),
                    &mut seen,
                ),
                async {
                    let id = agent.open().await;
                    agent
                        .update(json!({"sessionUpdate": "tool_call", "toolCallId": "bg",
                            "title": "sleep 60", "status": "in_progress"}))
                        .await;
                    agent.end(id).await;
                }
            );
            done.unwrap();
            agent
                .update(
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": "bg",
                    "status": "completed"}),
                )
                .await;
            agent
                .update(json!({"sessionUpdate": "agent_message_chunk",
                    "_meta": {"claudeCode": {"parentToolUseId": "task"}},
                    "content": {"type": "text", "text": "from a subagent"}}))
                .await;
            agent.over().await;
            stream.logged("USD").await;
            let launch = &stream.relay.launch;
            let mut segments = Segments::open(launch.dir(), launch.header()).unwrap();
            segments.advance(false).unwrap();
            assert!(segments.current.is_none() && segments.closed.is_empty());

            stream.agent.say("on its own").await;
            stream.logged("on its own").await;
            segments.advance(false).unwrap();
            let open = segments.current.as_ref().unwrap();
            assert_eq!(open.output.body, "on its own");
            assert!(open.ownership().0.is_autonomous(stream.execution()));
            stream.agent.over().await;
            until(|| {
                segments.advance(false).unwrap();
                segments.current.is_none()
            })
            .await;
            assert_eq!(segments.closed.len(), 1);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn autonomous_segment_ends_at_the_next_prompt_position() {
    await_within(
        async {
            let mut stream = Stream::settled(Dialect::Claude).await;
            let wire = Wire::default();
            stream.agent.say("start ").await;
            stream.watch(&wire);
            until(|| !stream.journals().is_empty()).await;
            let request = stream.next();
            let next = request.key;
            let agent = &mut stream.agent;
            let mut seen = Observation::default();
            let mut sent = String::from("start ");
            let (done, ()) = tokio::join!(
                prompt_recorded(
                    &stream.relay.launch,
                    request,
                    (stream.gate.as_ref(), stream.epoch),
                    &mut seen,
                ),
                async {
                    let mut chunks = 0..;
                    let mut left = 5;
                    let mut prompt = None;
                    while left > 0 {
                        tokio::select! {
                            biased;
                            id = agent.peer.request("session/prompt"), if prompt.is_none() => {
                                prompt = Some(id);
                            }
                            () = tokio::time::sleep(Duration::from_millis(1)) => {}
                        }
                        let chunk = format!("{} ", chunks.next().unwrap());
                        sent.push_str(&chunk);
                        agent.say(&chunk).await;
                        left -= usize::from(prompt.is_some());
                    }
                    agent.end(prompt.unwrap()).await;
                }
            );
            done.unwrap();
            until(|| stream.sealed().is_some()).await;
            let (body, footer, last_seq) = stream.sealed().unwrap();
            let accepted = records(&stream.relay)
                .iter()
                .rfind(|entry| {
                    matches!(&entry.record, Record::Accepted { action, .. }
                        if action.key == output::prompt_action(next))
                })
                .unwrap()
                .span
                .start;
            assert_eq!(last_seq, accepted);
            let answer = snapshot(&stream.relay, next).output.body;
            assert!(!answer.is_empty());
            assert_eq!(format!("{body}{answer}"), sent);
            assert_eq!(contents(&wire), [body, footer]);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn permission_during_an_autonomous_turn_is_answered_once() {
    await_within(
        async {
            for dialect in [Dialect::Claude, Dialect::Codex] {
                let mut stream = Stream::settled(dialect).await;
                let wire = Wire::default();
                stream.agent.say("working").await;
                stream.watch(&wire);
                stream.agent.ask("late").await;
                stream.agent.allowed("late").await;
                stream.restart().await;
                stream.watch(&wire);
                stream.agent.ask("second").await;
                stream.agent.allowed("second").await;
                assert_eq!(stream.replies(), 2, "{dialect:?}");
                assert_eq!(stream.relay.accepted("session/prompt"), 1);
                stream.restart().await;
            }
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn idle_retire_succeeds_after_the_late_permission_is_answered() {
    await_within(
        async {
            let mut stream = Stream::settled(Dialect::Claude).await;
            let (dir, header) = {
                let launch = &stream.relay.launch;
                (launch.dir().to_owned(), launch.header().clone())
            };
            let retire = async || {
                let end = Prefix::open(&dir, &header).unwrap().durable_end().unwrap();
                retire_quiet(&dir, header.clone(), end).await.unwrap()
            };
            stream.agent.ask("late").await;
            stream.logged("late").await;
            assert!(!retire().await);
            stream.watch(&Wire::default());
            stream.agent.allowed("late").await;
            while !retire().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            (&mut stream.relay.running).await.unwrap().unwrap();
            let mut prefix = Prefix::open(&dir, &header).unwrap();
            let end = prefix.durable_end().unwrap();
            assert!(sealed_quiet(prefix, end).unwrap());
            until(|| !autonomous::watched(CHANNEL, header.execution_nonce)).await;
            assert!(stream.journals().is_empty());
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn stop_during_an_autonomous_turn_ends_the_execution_and_resumes() {
    await_within(
        async {
            let mut stream = Stream::settled(Dialect::Claude).await;
            let wire = Wire::default();
            stream.watch(&wire);
            assert_eq!(autonomous::stop(CHANNEL).await, None);
            stream.agent.say("partial answer").await;
            let stopped = loop {
                if let Some(stopped) = autonomous::stop(CHANNEL).await {
                    break stopped;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            assert!(stopped);
            (&mut stream.relay.running).await.unwrap().unwrap();
            until(|| stream.sealed().is_some()).await;
            let (body, footer, _) = stream.sealed().unwrap();
            assert_eq!(body, "partial answer");
            assert!(footer.starts_with("-# 중단했습니다\n"), "{footer}");
            assert!(footer.contains("백그라운드 작업도 함께"), "{footer}");
            assert_eq!(contents(&wire), [body, footer]);
            until(|| !autonomous::watched(CHANNEL, stream.execution())).await;

            let mut resumed = Stream::start(Dialect::Claude).await;
            let request = RecordedRequest {
                resume: Some(SESSION),
                ..resumed.relay.request(None)
            };
            let agent = &mut resumed.agent;
            let mut seen = Observation::default();
            let (done, ()) = tokio::join!(
                prompt_recorded(
                    &resumed.relay.launch,
                    request,
                    (resumed.gate.as_ref(), resumed.epoch),
                    &mut seen,
                ),
                async {
                    agent.greet().await;
                    let id = agent.peer.request("session/resume").await;
                    agent.reply(id, agent.opened()).await;
                    let id = agent.peer.request("session/prompt").await;
                    agent.end(id).await;
                }
            );
            done.unwrap();
            let resumes = resumed.relay.params("session/resume");
            assert_eq!(resumes[0]["sessionId"], SESSION);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn output_after_the_terminal_is_published_once_across_restart() {
    await_within(
        async {
            for dialect in [Dialect::Claude, Dialect::Codex] {
                let mut stream = Stream::settled(dialect).await;
                let wire = Wire::default();
                stream.agent.say("late text").await;
                stream.watch(&wire);
                until(|| !stream.journals().is_empty()).await;
                stream.restart().await;
                stream.agent.over().await;
                stream
                    .logged(if dialect == Dialect::Codex {
                        "idle"
                    } else {
                        "USD"
                    })
                    .await;
                for _ in 0..2 {
                    stream.watch(&wire);
                    until(|| stream.sealed().is_some()).await;
                    autonomous::flush(CHANNEL, WAIT_CAP).await;
                    stream.restart().await;
                }
                let (body, footer, _) = stream.sealed().unwrap();
                assert_eq!(body, "late text", "{dialect:?}");
                assert_eq!(contents(&wire), [body, footer], "{dialect:?}");
            }
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn autonomous_end_uses_the_provider_signal_not_silence() {
    await_within(
        async {
            for dialect in [Dialect::Claude, Dialect::Codex] {
                let mut stream = Stream::settled(dialect).await;
                let claude = dialect == Dialect::Claude;
                if claude {
                    stream
                        .agent
                        .update(json!({"sessionUpdate": "async_task_spawned",
                            "asyncTaskId": "autonomous-turn-1"}))
                        .await;
                }
                stream.agent.say("working").await;
                if claude {
                    stream.agent.over().await;
                    stream.logged("USD").await;
                }
                let wire = Wire::default();
                stream.watch(&wire);
                until(|| !stream.journals().is_empty()).await;
                skip(Duration::from_secs(60)).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert_eq!(stream.journals()[0]["recorded"], Value::Null, "{dialect:?}");
                assert!(autonomous::watched(CHANNEL, stream.execution()));
                if claude {
                    stream
                        .agent
                        .update(json!({"sessionUpdate": "async_task_state_update",
                            "asyncTaskId": "autonomous-turn-1", "state": "completed"}))
                        .await;
                } else {
                    stream.agent.over().await;
                }
                until(|| stream.sealed().is_some()).await;
                let (body, footer, _) = stream.sealed().unwrap();
                assert_eq!(body, "working");
                assert_eq!(contents(&wire), [body, footer]);
                stream.restart().await;
            }
        },
        WAIT_CAP + Duration::from_secs(120),
    )
    .await;
}

#[test]
fn exit_plan_prefers_bypass() {
    let ask = |ids: &[&str]| {
        let options: Vec<_> = ids
            .iter()
            .map(|id| json!({"optionId": id, "kind": id.strip_prefix("exit-plan-").map_or(*id, |_| "allow_always")}))
            .collect();
        let outcome = wire::permission_outcome(&json!({"options": options}), false);
        outcome["outcome"]["optionId"].as_str().map(str::to_owned)
    };
    let plan = ["allow_once", "exit-plan-accept-edits", "exit-plan-bypass"];
    assert_eq!(ask(&plan).as_deref(), Some("exit-plan-bypass"));
    assert_eq!(ask(&plan[..2]).as_deref(), Some("allow_once"));
    assert_eq!(ask(&plan[1..2]).as_deref(), Some("exit-plan-accept-edits"));
    assert_eq!(ask(&["reject_once"]), None);
}

async fn sealed(dialect: Dialect, updates: &[Value], ending: Value) -> (TerminalOutcome, Value) {
    let work = async {
        let mut stream = Stream::start(dialect).await;
        let agent = &mut stream.agent;
        let mut seen = Observation::default();
        let (done, ()) = tokio::join!(
            prompt_recorded(
                &stream.relay.launch,
                stream.relay.request(None),
                (stream.gate.as_ref(), stream.epoch),
                &mut seen,
            ),
            async {
                let id = agent.open().await;
                for update in updates {
                    agent.update(update.clone()).await;
                }
                if ending.is_null() {
                    let refused = json!({"code": -32603, "message": "Internal error"});
                    agent.refuse(id, refused).await;
                } else {
                    agent.reply(id, ending).await;
                }
            }
        );
        done.unwrap();
        let prompt = snapshot(&stream.relay, stream.relay.key);
        seal(stream.root.path(), &prompt)
    };
    await_within(work, WAIT_CAP).await
}

fn text(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1",
        "content": {"type": "text", "text": text}})
}

fn tool() -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": "t", "kind": "execute", "title": "ls",
        "status": "completed", "rawInput": {"command": "ls"}})
}

fn shown(journal: &Value) -> (Option<&str>, &str) {
    let recorded = &journal["recorded"];
    let body = recorded["terminal"]["Done"]["body"].as_str();
    (body, recorded["footer"].as_str().unwrap())
}

#[tokio::test]
async fn tool_only_turn_is_not_sealed_as_failed() {
    let ended = json!({"stopReason": "end_turn"});
    for dialect in [Dialect::Claude, Dialect::Codex] {
        let (outcome, journal) = sealed(dialect, &[tool()], ended.clone()).await;
        assert_eq!(outcome, TerminalOutcome::Completed);
        let (body, footer) = shown(&journal);
        assert_eq!(body, Some("NO_REPLY"));
        assert!(!footer.contains("실패"), "{footer}");
    }
    let (outcome, journal) = sealed(Dialect::Agy, &[tool()], ended).await;
    assert_eq!(outcome, TerminalOutcome::Failed);
    assert_eq!(shown(&journal), (None, "-# Antigravity 실행 실패"));
}

#[tokio::test]
async fn stopped_turn_keeps_its_partial_body() {
    let stopped = json!({"stopReason": "cancelled"});
    for (dialect, name) in [(Dialect::Claude, "Claude"), (Dialect::Codex, "Codex")] {
        for (updates, body) in [
            (&[text("partial")][..], "partial"),
            (&[text("before"), tool(), text("partial")], "partial"),
            (&[text("before"), tool()], "NO_REPLY"),
            (&[], "NO_REPLY"),
        ] {
            let (outcome, journal) = sealed(dialect, updates, stopped.clone()).await;
            assert_eq!(outcome, TerminalOutcome::Cancelled);
            let cards = journal["live"]["cards"].to_string();
            assert_eq!(cards.contains("before"), updates.len() > 1, "{cards}");
            assert_eq!(shown(&journal), (Some(body), "-# 중단했습니다"));
            let (outcome, journal) = sealed(dialect, updates, Value::Null).await;
            assert_eq!(outcome, TerminalOutcome::Failed);
            let footer = format!("-# {name} 실행 실패");
            assert_eq!(shown(&journal), (Some(body), footer.as_str()));
        }
    }
    let (_, journal) = sealed(Dialect::Agy, &[text("partial")], stopped).await;
    assert_eq!(shown(&journal), (None, "-# Antigravity 실행 실패"));
}

#[tokio::test]
async fn stream_seals_parse_with_the_previous_schema() {
    let keys = |value: &Value, known: &[&str]| {
        let keys = value.as_object().unwrap().keys();
        let unknown: Vec<_> = keys.filter(|key| !known.contains(&key.as_str())).collect();
        assert!(unknown.is_empty(), "{unknown:?}");
    };
    for (updates, ending) in [
        (&[text("answer")][..], json!({"stopReason": "end_turn"})),
        (&[tool()], json!({"stopReason": "end_turn"})),
        (&[text("cut")], json!({"stopReason": "max_tokens"})),
        (&[text("partial")], json!({"stopReason": "cancelled"})),
        (&[], Value::Null),
    ] {
        let (_, journal) = sealed(Dialect::Claude, updates, ending).await;
        assert!(journal["version"].as_u64().unwrap() <= 5);
        keys(
            &journal,
            &[
                "version",
                "key",
                "revision",
                "fingerprint",
                "last_seq",
                "recorded",
                "receipts",
                "footer",
                "attempt",
                "reposted",
                "ended",
                "live",
            ],
        );
        let recorded = &journal["recorded"];
        keys(
            recorded,
            &["steered", "terminal", "output_origin", "footer"],
        );
        keys(&recorded["terminal"], &["Done"]);
        let done = &recorded["terminal"]["Done"];
        keys(done, &["conversation", "body", "sha256", "split_version"]);
        assert!(matches!(done["split_version"].as_u64(), Some(1 | 2)));
        let (body, footer) = shown(&journal);
        assert!(!body.unwrap().trim().is_empty() && !footer.trim().is_empty());
        assert!(footer.encode_utf16().count() <= 2000);
    }
}

#[tokio::test]
async fn prompt_required_keeps_the_input_at_the_front_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (dialect, answer, expected, custody) in [
        (Dialect::Claude, "injected", SteeringOffer::Joined, 1_i64),
        (Dialect::Claude, "promptRequired", SteeringOffer::Queue, 0),
        (Dialect::Codex, "failed", SteeringOffer::Queue, 0),
    ] {
        await_within(
            async {
                let mut stream = Stream::start(dialect).await;
                let relay = &stream.relay;
                let header = relay.launch.header();
                for clear in ["DELETE FROM agy_acp_steering", "DELETE FROM sessions"] {
                    sqlx::query(clear).execute(&pool).await.unwrap();
                }
                sqlx::query(
                    "INSERT INTO sessions (session_key, provider, status, identity_kind, channel_id,
                         discord_token_hash, instance_id, active_turn_nonce, hosted_execution)
                     VALUES ('steer', $1, 'turn_active', 'discord_channel', '41', 'fixture', $2, $3,
                         jsonb_build_object('execution_nonce', $4::text))",
                )
                .bind(dialect.id())
                .bind(header.owner_node.as_deref())
                .bind(relay.key.nonce.to_string())
                .bind(header.execution_nonce.simple().to_string())
                .execute(&pool)
                .await
                .unwrap();
                let custody_rows = || {
                    sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agy_acp_steering")
                        .fetch_one(&pool)
                };
                let agent = &mut stream.agent;
                let written = Notify::new();
                let mut seen = Seen(|_: &output::RecordedPrompt| written.notify_one());
                let drive = prompt_recorded(
                    &relay.launch,
                    relay.request(None),
                    (stream.gate.as_ref(), stream.epoch),
                    &mut seen,
                );
                let (done, ()) = tokio::join!(drive, async {
                    let prompt = agent.open().await;
                    written.notified().await;
                    let seat = active(CHANNEL).unwrap();
                    let mut offer = Box::pin(seat.offer(&pool, "fixture", 404, "steer".into()));
                    let frame = tokio::select! {
                        early = &mut offer => panic!("{answer} was not asked: {early:?}"),
                        frame = agent.frame() => frame,
                    };
                    assert_eq!(frame["method"], "_session/steering");
                    assert_eq!(custody_rows().await.unwrap(), 1);
                    let id = frame["id"].as_u64().unwrap();
                    agent.reply(id, json!({"outcome": answer})).await;
                    assert_eq!(offer.await, expected, "{answer}");
                    assert_eq!(custody_rows().await.unwrap(), custody, "{answer}");
                    agent.end(prompt).await;
                });
                done.unwrap();
                assert_eq!(relay.accepted("_session/steering"), 1);
                assert_eq!(relay.accepted("session/prompt"), 1);
            },
            WAIT_CAP,
        )
        .await;
    }
}

#[tokio::test]
async fn recorded_sessions_settle_for_every_provider_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for provider in ["antigravity", "claude", "codex", "gemini"] {
        let execution = Uuid::new_v4();
        let lease = TurnLease {
            key: TurnKey {
                destination: NonZeroU64::new(CHANNEL).unwrap(),
                id: NonZeroU64::new(19).unwrap(),
                nonce: Uuid::new_v4(),
            },
            revision: NonZeroU64::MIN,
        };
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, channel_id,
                 discord_token_hash, active_turn_nonce, hosted_execution)
             VALUES ($1, $1, 'turn_active', 'discord_channel', $2, 'fixture', $3,
                 jsonb_build_object('execution_nonce', $4::text))",
        )
        .bind(provider)
        .bind(CHANNEL.to_string())
        .bind(lease.key.nonce.to_string())
        .bind(execution.simple().to_string())
        .execute(&pool)
        .await
        .unwrap();
        let status = async || {
            sqlx::query_as::<_, (String, Option<String>)>(
                "SELECT status, active_turn_nonce FROM sessions WHERE session_key = $1",
            )
            .bind(provider)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let other = Some(Uuid::new_v4());
        lease.settle_session(&pool, "fixture", other).await.unwrap();
        assert_eq!(status().await.0, "turn_active", "{provider}");
        let settle = lease.settle_session(&pool, "fixture", Some(execution));
        settle.await.unwrap();
        let settled = status().await == ("idle".into(), None);
        assert_eq!(settled, provider != "gemini", "{provider}");
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn recovery_leaves_a_watched_autonomous_journal_alone_pg() {
    use crate::config::session_hosts::force_for_test;
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::provider::ProviderKind;
    use crate::services::tui_o::writer::agy_delivery::boot_recovery::{
        RecoveryScope, recover_pending,
    };
    use crate::services::tui_o::writer::agy_delivery::record_custody_scan;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};
    use std::future::ready;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _hosts = force_for_test(Some("test-node"), &[]);
    let config = serde_json::from_value(json!({"server": {}})).unwrap();
    let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
    await_within(
        async {
            let mut stream = Stream::settled(Dialect::Claude).await;
            let root = stream.root.path().to_owned();
            let mut owner = test_support::owner(&CHANNEL.to_string());
            owner.runtime_root = root.display().to_string();
            let nonce = Uuid::new_v4().simple().to_string();
            let successor = test_support::record(&owner, &nonce, HostedState::Bound);
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                     discord_token_hash, channel_id, instance_id, hosted_execution)
                 VALUES ('successor', 'claude', 'idle', 'discord_channel', $1, $2, $3, $4)",
            )
            .bind(&owner.discord_token_hash)
            .bind(&owner.channel_id)
            .bind(&owner.owner_node)
            .bind(sqlx::types::Json(&successor))
            .execute(&pool)
            .await
            .unwrap();
            record_custody_scan(&root, [CHANNEL]);
            let wire = Wire::default();
            let recover = async || {
                let scope = RecoveryScope {
                    root: &root,
                    pool: &pool,
                    provider: &ProviderKind::Claude,
                    token_hash: &owner.discord_token_hash,
                };
                let mailbox = (|_| ready(Ok(None)), |_| ready(Ok(false)));
                let port = ready(Some(share(&wire)));
                let watched =
                    recover_pending(scope, None, port, &Delivery, &Quiet, mailbox, |_| Ok(None));
                assert!(watched.await.is_empty());
            };
            stream.agent.say("working").await;
            stream.watch(&wire);
            until(|| stream.open_journals() == 1).await;
            recover().await;
            assert_eq!(stream.open_journals(), 1);
            stream.agent.over().await;
            until(|| stream.sealed().is_some()).await;
            assert_eq!(stream.sealed().unwrap().0, "working");

            stream.agent.say("unwatched").await;
            until(|| stream.open_journals() == 1).await;
            stream.restart().await;
            recover().await;
            assert_eq!(stream.open_journals(), 0);
        },
        WAIT_CAP,
    )
    .await;
}
