use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::db::turns::TerminalOutcome;
use crate::services::agent_protocol::choice::ChoiceRequest;
use crate::services::agy_acp::recorded_steering::{SteeringOffer, active_for, cancel_recovered};
use crate::services::agy_acp::relay::{Steered, steering_outcome};
use crate::services::agy_acp::relay::{retire_quiet, sealed_quiet};
use crate::services::chat::agy_delivery::autonomous;
use crate::services::chat::agy_delivery::recovery_tests::{
    Delivery, Settled, Wire, contents, seal, share,
};
use crate::services::tui_o::ownership;
use crate::services::tui_o::store::agy_delivery::{TurnLease, survey};

const THREAD: &str = "019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77";
const CHANNEL: u64 = 41;

struct Agent {
    dialect: Dialect,
    peer: Peer,
    notices: bool,
    forms: bool,
    leaves_subagents_running: bool,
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
        let frame = self.frame().await;
        assert_eq!(frame["method"], "initialize");
        let id = frame["id"].as_u64().unwrap();
        self.forms = frame["params"]["clientCapabilities"]["elicitation"]["form"].is_object();
        self.notices = frame["params"]["clientCapabilities"]["session"]["notices"].is_object();
        self.leaves_subagents_running = frame["params"]["clientCapabilities"]["_meta"]["jetbrains"]
            ["air"]["capabilities"]
            .as_array()
            .is_some_and(|all| all.contains(&json!("backgroundSubagents")));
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
            "toolCall":{"kind":"switch_mode","toolCallId":id},
            "options": [{"kind": "allow_once", "optionId": "implement_plan"}]});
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

    async fn followup(&mut self) -> u64 {
        let mut frame = self.frame().await;
        if frame["method"] == "session/set_config_option" {
            let id = frame["id"].as_u64().unwrap();
            self.refuse(id, json!({"code": -32602, "message": "invalid option"}))
                .await;
            frame = self.frame().await;
        }
        assert_eq!(frame["method"], "session/prompt");
        assert_eq!(frame["params"]["sessionId"], self.session());
        frame["id"].as_u64().unwrap()
    }

    async fn allowed(&mut self, id: &str) {
        let frame = self.frame().await;
        assert_eq!(frame["id"], id, "{frame}");
        assert_eq!(
            frame["result"]["outcome"]["optionId"], "implement_plan",
            "{frame}"
        );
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

struct Stream {
    root: tempfile::TempDir,
    relay: TestRelay,
    gate: Arc<OwnershipGate>,
    epoch: u64,
    agent: Agent,
}

impl Stream {
    async fn start(dialect: Dialect) -> Self {
        Self::start_on(dialect, CHANNEL, Path::new("/tmp")).await
    }

    async fn start_on(dialect: Dialect, channel: u64, base: &Path) -> Self {
        Self::with_gate(dialect, channel, base, ownership::gate(dialect.id())).await
    }

    async fn with_gate(
        dialect: Dialect,
        channel: u64,
        base: &Path,
        gate: Arc<OwnershipGate>,
    ) -> Self {
        let root = tempfile::tempdir_in(base).unwrap();
        let (relay, peer) = Peer::start_as(root.path(), dialect.id(), channel).await;
        Self {
            root,
            relay,
            epoch: gate.acquired(),
            gate,
            agent: Agent {
                dialect,
                peer,
                notices: false,
                forms: false,
                leaves_subagents_running: false,
            },
        }
    }

    async fn turn(
        &mut self,
        request: RecordedRequest<'_>,
        script: impl AsyncFnOnce(&mut Agent),
    ) -> (Result<(), PromptFailure>, Observation) {
        let mut seen = Observation {
            bound: request.resume.map(str::to_owned),
            ..Observation::default()
        };
        let authority = (self.gate.as_ref(), self.epoch);
        let drive = prompt_recorded(&self.relay.launch, request, authority, &mut seen);
        let (done, ()) = tokio::join!(drive, script(&mut self.agent));
        (done, seen)
    }

    async fn settled(dialect: Dialect) -> Self {
        Self::start(dialect).await.first_answer().await
    }

    async fn first_answer(mut self) -> Self {
        let stream = &mut self;
        let first = stream.relay.request(None);
        let (done, seen) = stream
            .turn(first, async |agent: &mut Agent| {
                let id = agent.open().await;
                agent.say("first").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        assert_eq!(seen.bound.as_deref(), Some(stream.agent.session()));
        stream.relay.reattach();
        self
    }

    fn source(&self) -> (std::path::PathBuf, Header) {
        let launch = &self.relay.launch;
        (launch.dir().to_owned(), launch.header().clone())
    }

    fn execution(&self) -> Uuid {
        self.source().1.execution_nonce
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
            effort: None,
            fast: None,
            cswap_account: None,
            resume: Some(self.agent.session()),
            cancel: None,
            budget: WAIT_CAP,
        }
    }

    fn watch(&self, wire: &Wire) {
        autonomous::watch(
            self.root.path().to_owned(),
            self.source(),
            self.gate.clone(),
            self.agent.dialect.id(),
            (share(wire), Delivery, Settled),
        );
    }

    async fn restart(&mut self) {
        self.gate.lost();
        self.epoch = self.gate.acquired();
        until(|| !autonomous::watched(self.relay.key.destination.get(), self.execution())).await;
    }

    fn journals(&self) -> Vec<Value> {
        survey(self.root.path(), self.relay.key.destination.get())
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
        Self::wait_for_record(&self.relay, needle).await;
    }

    async fn wait_for_record(relay: &TestRelay, needle: &str) {
        until(|| {
            records(relay).iter().any(|entry| {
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
                    if action.key.trim_start_matches("expired:").starts_with("reply:"))
            })
            .count()
    }

    fn assert_written_permission_replies(&self, expected: &[(&str, Value)]) {
        let journal = records(&self.relay);
        let replies: Vec<_> = journal
            .iter()
            .filter_map(|entry| match &entry.record {
                Record::Accepted { action, .. }
                    if action
                        .key
                        .trim_start_matches("expired:")
                        .starts_with("reply:") =>
                {
                    let frame: Value = serde_json::from_slice(&action.raw).unwrap();
                    Some((entry.span.start, frame))
                }
                _ => None,
            })
            .collect();
        assert_eq!(replies.len(), expected.len());
        for ((start, frame), (id, outcome)) in replies.iter().zip(expected) {
            assert_eq!(frame["id"], *id);
            assert_eq!(&frame["result"]["outcome"], outcome);
            let writes = journal.iter().filter(|entry| {
                matches!(&entry.record, Record::WriteResult {
                    accepted_start, complete: true, unsent: false,
                } if accepted_start == start)
            });
            assert_eq!(writes.count(), 1, "{id}");
        }
    }
}

#[track_caller]
fn within(work: impl Future<Output = ()>) -> impl Future<Output = ()> {
    await_within(work, WAIT_CAP)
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
async fn recovered_agy_status_uses_only_recorded_end_time() {
    within(async {
        let stream = Stream::settled(Dialect::Agy).await;
        let (dir, header) = stream.source();
        let mut found = snapshot(&stream.relay, stream.relay.key);
        let end = found.terminal.take().unwrap();
        for (terminal, since) in [
            (None, None),
            (Some(end.clone()), None),
            (Some(end), Some(chrono::DateTime::UNIX_EPOCH)),
        ] {
            (found.terminal, found.terminal_at) = (terminal, since);
            found.recover_display(&dir, &header, (&stream.gate, stream.gate.acquired()));
            assert_eq!(recorded_state(CHANNEL).unwrap().state_since, since);
        }
    })
    .await;
}

#[tokio::test]
async fn stop_reaches_a_recovered_prompt_while_its_driver_holds_the_seat() {
    for dialect in Dialect::ALL {
        within(async {
            let mut stream = Stream::start(dialect).await;
            let authority = (stream.gate.as_ref(), stream.epoch);
            let (relay, agent) = (&stream.relay, &mut stream.agent);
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
            let open = snapshot(relay, relay.key);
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
                active(CHANNEL).is_some_and(|seat| seat.recovered(source.1, relay.key).is_some()),
                "{dialect:?} lost its recovered seat"
            );
            if dialect == Dialect::Agy {
                agent.ask("resume").await;
                let blocked = loop {
                    let state = recorded_state(CHANNEL).unwrap();
                    if state.permission_pending {
                        break state.state_since.unwrap();
                    }
                    tokio::task::yield_now().await;
                };
                agent.allowed("resume").await;
                until(|| !recorded_state(CHANNEL).unwrap().permission_pending).await;
                assert!(recorded_state(CHANNEL).unwrap().state_since.unwrap() > blocked);
            }
            for _ in 0..2 {
                assert!(cancel_recovered(relay.key, source.1.execution_nonce));
            }
            assert_eq!(agent.frame().await["method"], "session/cancel");
            agent
                .reply(prompt, json!({"stopReason": "cancelled"}))
                .await;
            until(|| active(CHANNEL).is_none()).await;
            assert!(matches!(
                snapshot(relay, relay.key).terminal,
                Some((
                    _,
                    output::RecordedTerminal::Stop(output::StopReason::Cancelled)
                ))
            ));
            assert_eq!(relay.accepted("session/cancel"), 1, "{dialect:?}");
            assert_eq!(relay.accepted("session/prompt"), 1, "{dialect:?}");
        })
        .await;
    }
}

#[tokio::test]
async fn claude_project_open_and_resume_require_auto_permissions() {
    for (resume, confirmed) in [(None, true), (Some(SESSION), true), (None, false)] {
        within(async {
            let mut stream = Stream::start(Dialect::Claude).await;
            let request = RecordedRequest {
                cswap_account: Some("project"),
                resume,
                ..stream.relay.request(None)
            };
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    agent.greet().await;
                    let frame = agent.frame().await;
                    let method = if resume.is_some() {
                        "session/resume"
                    } else {
                        "session/new"
                    };
                    assert_eq!(frame["method"], method);
                    let params = &frame["params"];
                    assert!(params["configOptions"].as_array().unwrap().iter().any(
                        |option| option["configId"] == "mode" && option["value"] == "auto"
                    ));
                    assert_eq!(
                        params["_meta"]["claudeCode"]["options"]["allowDangerouslySkipPermissions"],
                        false
                    );
                    let mut opened = agent.opened();
                    if confirmed {
                        opened["configOptions"][0]["currentValue"] = json!("auto");
                    }
                    agent.reply(frame["id"].clone(), opened).await;
                    if confirmed {
                        let id = agent.peer.request("session/prompt").await;
                        agent.end(id).await;
                    }
                })
                .await;
            if confirmed {
                done.unwrap();
            } else {
                assert!(matches!(done, Err(PromptFailure::Unsent(reason)) if reason.contains("permission mode")));
                assert_eq!(stream.relay.accepted("session/prompt"), 0);
            }
        })
        .await;
    }
}

#[tokio::test]
async fn followup_reaches_the_same_conversation_once_after_cli_exit() {
    for (dialect, interrupted, mut state, model) in [
        (Dialect::Claude, true, -32002, None),
        (Dialect::Claude, false, -32002, Some("opus")),
        (Dialect::Claude, false, -32603, None),
        (Dialect::Claude, false, -32602, None),
        (Dialect::Codex, true, -32602, None),
        (Dialect::Codex, false, -32002, None),
    ] {
        within(async {
            let mut stream = Stream::start(dialect).await;
            let (done, _) = stream
                .turn(stream.relay.request(None), async |agent: &mut Agent| {
                    let id = agent.open().await;
                    agent.say("first").await;
                    if model.is_some() {
                        agent
                            .update(json!({"sessionUpdate":"tool_call","toolCallId":"t",
                        "status":"completed","_meta":{"claudeCode":{"toolName":"CronCreate"}},
                        "rawInput":{"cron":"0 9 * * *","recurring":true}}))
                            .await;
                    }
                    if interrupted {
                        let code = if dialect == Dialect::Codex {
                            1001
                        } else {
                            -32603
                        };
                        agent
                            .refuse(
                                id,
                                json!({"code":code,"message":"exit","data":{"restartable":true}}),
                            )
                            .await;
                    } else {
                        agent.end(id).await;
                    }
                })
                .await;
            done.unwrap();
            stream.relay.reattach();
            let mut selected = None;
            let request = RecordedRequest {
                model,
                ..stream.next()
            };
            let (done, seen) = stream
                .turn(request, async |agent: &mut Agent| {
                    loop {
                        let frame = agent.frame().await;
                        let params = &frame["params"];
                        assert_eq!(params["sessionId"], agent.session());
                        let id = frame["id"].as_u64().unwrap();
                        match frame["method"].as_str().unwrap() {
                            "session/set_config_option" if params["configId"] == "model" => {
                                assert_eq!(state, -32602, "model sent to dead session");
                                selected = params["value"].as_str().map(str::to_owned);
                                agent.reply(id, agent.opened()).await;
                            }
                            "session/set_config_option" => {
                                let mut error = json!({"code":state,"message":"fixture"});
                                if state == -32002 {
                                    error["data"] = json!({"sessionId":agent.session()});
                                }
                                agent.refuse(id, error).await;
                            }
                            "session/status" => agent.reply(id, json!({"status":"open"})).await,
                            "session/close" => {
                                assert_eq!(state, -32603, "closed a live session");
                                state = -32002;
                                agent.reply(id, json!({})).await;
                            }
                            "session/resume" => {
                                assert_eq!(state, -32002, "reopened a resident session");
                                state = -32602;
                                agent.reply(id, agent.opened()).await;
                            }
                            "session/prompt" => {
                                assert_eq!(state, -32602, "followup lost to a dead session");
                                assert_eq!(selected.as_deref(), model);
                                agent.say("continued").await;
                                break agent.end(id).await;
                            }
                            _ => panic!("unexpected request {frame}"),
                        }
                    }
                })
                .await;
            done.unwrap();
            assert_eq!(seen.terminal.as_deref(), Some("continued"));
            assert_eq!(stream.relay.accepted("session/prompt"), 2);
        })
        .await;
    }
}

#[tokio::test]
async fn a_request_left_by_the_previous_turn_is_answered_once_before_the_next_prompt() {
    for dialect in Dialect::ALL {
        within(async {
            let mut stream = Stream::settled(dialect).await;
            let sid = stream.agent.session();
            stream
                .agent
                .peer
                .send(
                    json!({"jsonrpc":"2.0","id":"late","method":"session/request_permission",
                "params":{"sessionId":sid,"toolCall":{"kind":"read","toolCallId":"inherited"},
                    "options":[{"kind":"allow_once","optionId":"once"}]}}),
                )
                .await;
            stream.logged("late").await;
            stream
                .relay
                .launch
                .inspect_resident_setup(Some(stream.agent.session()))
                .await
                .unwrap();
            let request = stream.next();
            let (done, seen) = stream
                .turn(request, async |agent: &mut Agent| {
                    let reply = agent.frame().await;
                    assert_eq!(reply["id"], "late");
                    assert_eq!(reply["result"]["outcome"]["outcome"], "cancelled");
                    let id = agent.followup().await;
                    agent.say("delivered").await;
                    agent.end(id).await;
                })
                .await;
            done.unwrap();
            assert_eq!(seen.terminal.as_deref(), Some("delivered"));
            assert_eq!(stream.replies(), 1, "{dialect:?}");
            stream.assert_written_permission_replies(&[("late", json!({"outcome":"cancelled"}))]);
            assert_eq!(stream.relay.accepted("session/prompt"), 2);
            assert_eq!(stream.relay.accepted("session/cancel"), 0);
        })
        .await;
    }
}

#[tokio::test]
async fn settle_cancels_once_when_the_answer_does_not_clear_the_request() {
    for clears in [true, false] {
        within(async {
            let mut stream = Stream::settled(Dialect::Claude).await;
            let unread = ["a", "b"].map(|id| id.repeat(1 << 20));
            for id in &unread {
                stream.agent.ask(id).await;
            }
            stream.logged(&unread[1]).await;
            let request = stream.next();
            let (dir, header) = stream.source();
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    let mut log = Prefix::open(&dir, &header).unwrap();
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
                    let id = agent.followup().await;
                    agent.ask("inside").await;
                    agent.allowed("inside").await;
                    agent.end(id).await;
                })
                .await;
            if clears {
                done.unwrap();
            } else {
                assert!(matches!(done, Err(PromptFailure::Unsent(reason))
                        if reason == "activity_not_quiet"));
            }
            assert_eq!(stream.relay.accepted("session/cancel"), 1);
            let prompts = 1 + usize::from(clears);
            assert_eq!(stream.relay.accepted("session/prompt"), prompts);
        })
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
            within(async {
                let mut stream = Stream::start(dialect).await;
                let request = RecordedRequest {
                    resume: Some(selector),
                    ..stream.relay.request(None)
                };
                let (done, seen) = stream
                    .turn(request, async |agent: &mut Agent| {
                        agent.greet().await;
                        let id = agent.peer.request("session/resume").await;
                        agent.refuse(id, error).await;
                        if opens {
                            let id = agent.peer.request("session/new").await;
                            agent.reply(id, agent.opened()).await;
                            let id = agent.peer.request("session/prompt").await;
                            agent.end(id).await;
                        }
                    })
                    .await;
                if opens {
                    done.unwrap();
                    assert_eq!(seen.bound.as_deref(), Some(stream.agent.session()));
                } else {
                    let Err(PromptFailure::Unsent(reason)) = done else {
                        panic!("the front was not held: {done:?}");
                    };
                    assert!(reason.contains(dialect.label()), "{reason}");
                    assert_eq!(seen.bound.as_deref(), Some(selector));
                }
                for method in ["session/new", "session/prompt"] {
                    assert_eq!(stream.relay.accepted(method), usize::from(opens));
                }
            })
            .await;
        }
    }
}

#[tokio::test]
async fn codex_posts_thoughts_before_the_answer_and_keeps_recovery_on_the_first_footer() {
    use crate::services::{
        chat::agy_delivery::LiveReplay, provider::session_prompt, turn_summary_line::recovery,
    };
    within(async {
        let channel = 8_834_612;
        let mut stream = Stream::start_on(Dialect::Codex, channel, Path::new("/tmp")).await;
        let token = CancelToken::new();
        let provider = Dialect::Codex.provider();
        session_prompt::arm(&token, None, &provider, channel, "fresh", vec![]);
        token.plan_recent_pairs(3);
        recovery::publish("codex", channel, 3);
        let (relay, root) = (&stream.relay, stream.root.path());
        let key = relay.key;
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let source = (stream.execution(), &[][..], None);
        let gate = &*stream.gate;
        let mut live =
            LiveReplay::reserve_recorded(root, gate, stream.epoch, lease, source, None).unwrap();
        let port = Wire::default();
        let expected = [
            "-# 💭 생각\nNext step here",
            "-# 💭 생각\n다음 생각",
            "-# 💭 생각\n마지막 생각",
        ];
        let request = relay.request(Some(&token));
        let mut seen = Observation::default();
        let drive = prompt_recorded(&relay.launch, request, (gate, stream.epoch), &mut seen);
        let agent = &mut stream.agent;
        let (done, ()) = tokio::join!(drive, async {
            let id = agent.open().await;
            for (item, text, shown) in [
                ("a", "I'm looking at how the", 0),
                ("a", " token is refreshed.", 0),
                ("b", "Next step", 0),
                ("b", " here", 0),
                ("c", "다음 생각", 1),
                ("d", "마지막 생각", 2),
            ] {
                let thought = json!({"sessionUpdate":"agent_thought_chunk","messageId":item,
                    "content":{"type":"text","text":text}});
                agent.update(thought).await;
                Stream::wait_for_record(relay, text).await;
                live.capture(root, &snapshot(relay, key).output, None)
                    .unwrap();
                live.drain_all(&port, &Delivery).await.unwrap();
                assert_eq!(contents(&port), &expected[..shown]);
            }
            agent.say("answer").await;
            agent.end(id).await;
        });
        done.unwrap();
        let prompt = snapshot(relay, key);
        live.capture(root, &prompt.output, prompt.terminal.as_ref())
            .unwrap();
        live.drain_all(&port, &Delivery).await.unwrap();
        assert_eq!(contents(&port), expected);
        let plan = live.seal(&prompt, None, Default::default(), None).unwrap();
        let next = recovery::for_turn("codex", channel, chrono::Utc::now(), "screen");
        assert!(plan.footer.payload.contains("최근 대화 3개"));
        assert_eq!(next, None);
    })
    .await;
}

#[tokio::test]
async fn adapter_options_follow_advertised_capabilities() {
    let select = |id: &str, current: &str, values: &[&str]| {
        let options: Vec<_> = values.iter().map(|value| json!({"value": value})).collect();
        json!({"id": id, "type": "select", "currentValue": current, "options": options})
    };
    let claude = |levels: &[&str]| {
        vec![
            select("effort", "default", levels),
            select("ultracode", "off", &["on", "off"]),
            select("fast", "off", &["on", "off"]),
        ]
    };
    let codex = vec![
        select("reasoning_effort", "medium", &["medium", "high"]),
        select("fast-mode", "off", &["off", "fast", "ultrafast"]),
    ];
    let levels = ["default", "low", "high"];
    for (dialect, offered, effort, written, refused) in [
        (
            Dialect::Claude,
            claude(&levels),
            "ultra",
            vec![("ultracode", "on"), ("fast", "on")],
            false,
        ),
        (
            Dialect::Claude,
            claude(&levels),
            "max",
            vec![("fast", "on")],
            false,
        ),
        (Dialect::Claude, Vec::new(), "high", Vec::new(), false),
        (
            Dialect::Codex,
            codex,
            "high",
            vec![("reasoning_effort", "high"), ("fast-mode", "fast")],
            false,
        ),
        (
            Dialect::Claude,
            claude(&levels),
            "high",
            vec![("effort", "high")],
            true,
        ),
    ] {
        within(async {
            let mut stream = Stream::start(dialect).await;
            let request = RecordedRequest {
                effort: Some(effort),
                fast: Some(true),
                ..stream.relay.request(None)
            };
            let (done, seen) = stream
                .turn(request, async |agent: &mut Agent| {
                    agent.greet().await;
                    assert!(agent.forms);
                    let id = agent.peer.request("session/new").await;
                    let mut opened = agent.opened();
                    let options = opened["configOptions"].as_array_mut().unwrap();
                    options.extend(offered);
                    agent.reply(id, opened.clone()).await;
                    for (config, value) in written {
                        let write = agent.frame().await;
                        assert_eq!(write["method"], "session/set_config_option");
                        assert_eq!(write["params"]["configId"], config);
                        assert_eq!(write["params"]["value"], value);
                        let id = write["id"].as_u64().unwrap();
                        if refused {
                            let error = json!({"code": -32602, "message": "Invalid params"});
                            return agent.refuse(id, error).await;
                        }
                        for option in opened["configOptions"].as_array_mut().unwrap() {
                            if option["id"] == config {
                                option["currentValue"] = value.into();
                            }
                        }
                        let options = opened["configOptions"].clone();
                        agent.reply(id, json!({"configOptions": options})).await;
                    }
                    let id = agent.peer.request("session/prompt").await;
                    agent.end(id).await;
                })
                .await;
            if refused {
                assert!(
                    matches!(done, Err(PromptFailure::SettingRefused(_))),
                    "{done:?}"
                );
            }
            assert_eq!(done.is_ok(), !refused, "{done:?}");
            assert_eq!(seen.ready, !refused);
            let sent = stream.relay.accepted("session/prompt");
            assert_eq!(sent, usize::from(!refused));
        })
        .await;
    }
}

#[tokio::test]
async fn steering_waits_for_the_recorded_outcome() {
    for (dialect, answer, expected, stop) in [
        (Dialect::Claude, Some("injected"), Steered::Joined, None),
        (
            Dialect::Codex,
            Some("startedNewTurn"),
            Steered::Started,
            None,
        ),
        (
            Dialect::Claude,
            Some("promptRequired"),
            Steered::Declined,
            None,
        ),
        (Dialect::Codex, Some("failed"), Steered::Declined, None),
        (Dialect::Codex, None, Steered::Refused, None),
        (
            Dialect::Claude,
            Some("injected"),
            Steered::Joined,
            Some("quiet"),
        ),
        (
            Dialect::Claude,
            Some("injected"),
            Steered::Joined,
            Some("tool"),
        ),
        (
            Dialect::Claude,
            Some("injected"),
            Steered::Joined,
            Some("partial"),
        ),
    ] {
        within(async {
            let mut stream = Stream::start(dialect).await;
            let authority = (stream.gate.as_ref(), stream.epoch);
            let (relay, agent) = (&stream.relay, &mut stream.agent);
            let source = (relay.launch.dir(), relay.launch.header(), relay.key);
            let written = Notify::new();
            let mut seen = Seen(|_: &output::RecordedPrompt| written.notify_one());
            let token=CancelToken::from_persisted_turn_nonce(Some(relay.key.nonce.to_string()));
            let request=relay.request(stop.map(|_|&token));
            let drive = prompt_recorded(&relay.launch, request, authority, &mut seen);
            let (done, ()) = tokio::join!(drive, async {
                let prompt = agent.open().await;
                written.notified().await;
                if stop.is_some() {
                    agent.update(json!({"sessionUpdate":"tool_call","toolCallId":"old","kind":"execute","status":"in_progress","title":"pwd"})).await;
                    Stream::wait_for_record(relay,"old").await;
                }
                let steer = SteerRequest {
                    header: source.1.clone(),
                    epoch: records(relay)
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
                if let Some(mode)=stop {
                    agent.reply(id,json!({"outcome":"injected"})).await;
                    agent.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"old","status":"completed"})).await;
                    match mode {
                        "tool"=>agent.update(json!({"sessionUpdate":"tool_call","toolCallId":"new","kind":"execute","status":"in_progress","title":"ls"})).await,
                        "partial"=>agent.say("partial").await,
                        _=>(),
                    }
                    token.publish_cancel("explicit_stop");
                    assert_eq!(agent.frame().await["method"],"session/cancel");
                    agent.reply(prompt,json!({"stopReason":"cancelled"})).await;
                    return;
                }
                agent.say("answer").await;
                agent.end(prompt).await;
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
            });
            done.unwrap();
            if let Some(mode)=stop {
                let prompt=snapshot(relay,relay.key);
                assert!(prompt.user_stopped() && prompt.steered.contains(&404));
                assert_eq!(prompt.stopped_inputs.contains(&404),mode=="quiet");
                return;
            }
            let status = crate::services::chat::watch::supervisor::status(CHANNEL).unwrap();
            assert_eq!(status["reason"], "done");
            assert!(status["activity_since"].is_string(), "{answer:?}");
            let prompt = snapshot(relay, relay.key);
            assert_eq!(prompt.output.body, "answer");
            assert_eq!(
                prompt.steered.contains(&404),
                matches!(expected, Steered::Joined | Steered::Started),
                "{answer:?}"
            );
        })
        .await;
    }
}

#[tokio::test]
async fn autonomous_reply_survives_the_first_history_failure() {
    use std::sync::atomic::Ordering;
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        let wire = Wire::default();
        wire.fail_next_history.store(true, Ordering::SeqCst);
        stream.watch(&wire);
        stream.agent.update(tool()).await;
        until(|| !wire.fail_next_history.load(Ordering::SeqCst)).await;
        stream.agent.say("after the tool").await;
        stream.agent.over().await;
        until(|| stream.sealed().is_some() || !autonomous::watched(CHANNEL, stream.execution()))
            .await;
        assert_eq!(
            contents(&wire)
                .iter()
                .filter(|s| *s == "after the tool")
                .count(),
            1
        );
        assert_eq!(*wire.turn_posts.lock().unwrap(), [(CHANNEL, None)]);
        stream.restart().await;
    })
    .await;
}

#[tokio::test]
async fn autonomous_segment_ends_at_the_next_prompt_position() {
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        let wire = Wire::default();
        stream.agent.say("start ").await;
        stream.watch(&wire);
        until(|| !stream.journals().is_empty()).await;
        let request = stream.next();
        let next = request.key;
        let mut sent = String::from("start ");
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let mut chunks = 0..;
                let mut left = 5;
                let mut prompt = None;
                while left > 0 {
                    tokio::select! {
                        biased;
                        id = agent.followup(), if prompt.is_none() => {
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
            })
            .await;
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
    })
    .await;
}

#[tokio::test]
async fn codex_form_returns_one_answer_even_after_end_turn() {
    within(async {
        let mut stream = Stream::start(Dialect::Codex).await;
        let request = stream.relay.request(None);
        let ask = async |agent: &mut Agent, name: &str, meta: Value, required: Vec<&str>| {
            let q = json!({"type":"string","title":"Color?","oneOf":[{"const":"Red"},{"const":"Blue"}],
                "_meta":{"codex":{"isSecret":false}}});
            agent.peer.send(json!({"jsonrpc":"2.0","id":u64::from(name == "color"),"method":"elicitation/create",
                "params":{"sessionId":THREAD,"mode":"form","toolCallId":(name == "color").then_some(name),"_meta":{"codex":meta},
                "requestedSchema":{"properties":{(name):q},"required":required}}})).await;
        };
        let open = async || {
            until(|| recorded_state(CHANNEL).is_some_and(|t| t.question.is_some())).await;
            recorded_state(CHANNEL).unwrap()
        };
        let reply = async |agent: &mut Agent, name: &str| {
            let reply = crate::test_support::wait::poll_within(
                async || Ok(agent.frame().await), WAIT_CAP / 2, name,
            ).await.expect("missing ACP form response");
            assert_eq!(reply["id"], u64::from(name == "color"));
            assert_eq!(reply["result"], json!({"action":"accept", "content":{(name):"Blue"}}));
        };
        let (done, _) = stream.turn(request, async |agent: &mut Agent| {
            let id = agent.open().await;
            ask(agent, "color", json!({"autoResolutionMs":null}), vec!["color"]).await;
            assert!(open().await.pick("Blue".into(), || {}).is_some());
            reply(agent, "color").await;
            agent.say("asked").await;
            ask(agent, "question_0", json!({"delivery":"async"}), vec![]).await;
            open().await;
            agent.end(id).await;
        }).await;
        done.unwrap();
        stream.agent.over().await;
        stream.logged("idle").await;
        let wire = Wire::default();
        let before = open().await;
        stream.restart().await;
        stream.watch(&wire);
        let turn = open().await;
        assert!(before.pick("Red".into(), || {}).is_none());
        assert!(turn.pick("Blue".into(), || stream.watch(&wire)).is_some());
        assert!(turn.pick("Red".into(), || stream.watch(&wire)).is_none());
        reply(&mut stream.agent, "question_0").await;
        stream.agent.update(json!({"sessionUpdate":"session_info_update",
            "_meta":{"codex":{"threadStatus":{"type":"active","activeFlags":[]}}}})).await;
        stream.agent.update(json!({"sessionUpdate":"agent_message_chunk","messageId":"m2",
            "content":{"type":"text","text":"Blue"}})).await;
        stream.agent.over().await;
        until(|| stream.sealed().is_some()).await;
        let (body, footer, _) = stream.sealed().unwrap();
        assert_eq!(body, "Blue");
        assert_eq!(contents(&wire), [body, footer]);
        assert_eq!(stream.replies(), 2);
        stream.restart().await;
    }).await;
}

#[tokio::test]
async fn several_questions_reach_the_adapter_as_one_answer() {
    within(async {
        for dialect in [Dialect::Claude, Dialect::Codex] {
            let mut stream = Stream::start(dialect).await;
            let request = stream.relay.request(None);
            let claude = dialect == Dialect::Claude;
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    let id = agent.open().await;
                    assert!(agent.forms);
                    let options = json!([{"const":"Red","title":"Red"},{"const":"Blue","title":"Blue"}]);
                    let other = json!({"const":"None of the above","title":"None of the above",
                        "description":"Provide a different answer in the note field."});
                    let properties = if claude {
                        json!({
                            "question_0":{"type":"string","title":"Color","description":"Which color?","oneOf":options},
                            "question_0_custom":{"type":"string","title":"Other"},
                            "question_1":{"type":"array","title":"Mix","description":"Which mix?","items":{"anyOf":options}},
                            "question_1_custom":{"type":"string","title":"Other"}})
                    } else {
                        let meta = json!({"codex":{"isSecret":false}});
                        let mut offered = options.clone();
                        offered.as_array_mut().unwrap().push(other);
                        json!({
                            "question_0":{"type":"string","title":"Which color?","oneOf":offered,"_meta":meta},
                            "question_0_note":{"type":"string","_meta":{"codex":{"role":"user_note","questionId":"question_0"}}},
                            "question_1":{"type":"string","title":"Which mix?","_meta":meta},
                            "question_2":{"type":"string","title":"Which size?","enum":["S","L"],"_meta":meta},
                            "question_3":{"type":"string","title":"Which shape?","anyOf":options,"_meta":meta}})
                    };
                    let sid = agent.session();
                    agent.peer.send(json!({"jsonrpc":"2.0","id":"form","method":"elicitation/create",
                        "params":{"sessionId":sid,"mode":"form","toolCallId":claude.then_some("ask"),
                            "message":"Please answer the following questions.",
                            "_meta":{"codex":{"delivery":"async"}},
                            "requestedSchema":{"type":"object","properties":properties}}})).await;
                    let mut steps = vec![("question_0", "Which color?", json!({"written":"teal, maybe"}))];
                    if claude {
                        steps.push(("question_1", "Which mix?", json!(["Red","Blue"])));
                    } else {
                        steps.push(("question_1", "Which mix?", json!({"written":"both"})));
                        steps.push(("question_2", r#"Which size?","options":[["S",""],["L",""]]"#, json!("L")));
                        steps.push(("question_3", r#"Which shape?","options":[["Red",""],["Blue",""]]"#, json!("Blue")));
                    }
                    let many = steps.len();
                    for (at, (key, title, picked)) in steps.into_iter().enumerate() {
                        let title = format!("{}/{many} · {title}", at + 1);
                        let asked = || recorded_state(CHANNEL).filter(|t| {
                            t.question.as_ref().is_some_and(|q| q.1 == key)
                        });
                        until(|| asked().is_some()).await;
                        let turn = asked().unwrap();
                        assert!(serde_json::to_string(&turn.question).unwrap().contains(&title));
                        turn.permission_shown();
                        assert!(turn.pick(picked, || {}).is_some());
                    }
                    let frame = agent.frame().await;
                    assert_eq!(frame["id"], "form");
                    let content = if claude {
                        json!({"question_0_custom":"teal, maybe","question_1":["Red","Blue"]})
                    } else {
                        json!({"question_0":"None of the above","question_0_note":"teal, maybe","question_1":"both",
                            "question_2":"L","question_3":"Blue"})
                    };
                    assert_eq!(frame["result"], json!({"action":"accept","content":content}));
                    if !claude {
                        agent.peer.send(json!({"jsonrpc":"2.0","id":"secret","method":"elicitation/create",
                            "params":{"sessionId":sid,"mode":"form","_meta":{"codex":{"delivery":"async"}},
                                "requestedSchema":{"type":"object","properties":{"question_0":{
                                    "type":"string","title":"Key?","format":"password",
                                    "_meta":{"codex":{"isSecret":false}}}}}}})).await;
                        let refused = agent.frame().await;
                        assert_eq!(refused["id"], "secret");
                        assert_eq!(refused["result"], json!({"action":"cancel"}));
                    }
                    agent.say("answered").await;
                    agent.end(id).await;
                })
                .await;
            done.unwrap();
            assert_eq!(stream.replies(), if claude { 1 } else { 2 }, "{dialect:?}");
        }
    })
    .await;
}

#[tokio::test]
async fn every_answerable_form_returns_its_own_fields_and_values() {
    within(async {
        let named = |pairs: &[(&str, &str)]| -> Value {
            pairs.iter().map(|(id, title)| json!({"const":id,"title":title})).collect()
        };
        let form = |tool: Option<&str>, meta: Value, properties: Value| {
            ("elicitation/create", json!({"mode":"form","toolCallId":tool,"message":"Please answer.",
                "_meta":meta,"requestedSchema":{"type":"object","properties":properties}}))
        };
        let server = || form(None, Value::Null, json!({
            "count":{"type":"integer","title":"Count"},
            "dry":{"type":"boolean","title":"Dry run"},
            "env":{"type":"string","title":"Environment","enum":["dev","prod"]}}));
        let timed = |limit: u64| form(Some("ask"), json!({"codex":{"autoResolutionMs":limit}}),
            json!({"color":{"type":"string","title":"Color?","enum":["Red","Blue"],
                "_meta":{"codex":{"isSecret":false}}}}));
        let refusal = form(None, Value::Null, json!({"choice":{"type":"string",
            "oneOf":named(&[("retry_fallback","Retry with B"),("cancelled","Keep the refusal")])}}));
        let several = form(None, Value::Null, json!({
            "color":{"type":"string","title":"Color?","oneOf":named(&[("1","Red"),("2","Blue")])},
            "color_other":{"type":"string"},
            "size":{"type":"string","title":"Size?","oneOf":named(&[("s","Small"),("l","Large")])}}));
        let secret = form(None, Value::Null, json!({
            "api_key":{"type":"string"},"env":{"type":"string","enum":["dev"]}}));
        let option = |kind: &str, id: &str| json!({"kind":kind,"optionId":id,"name":id});
        let scope = |input: Value| ("session/request_permission", json!({
            "toolCall":{"toolCallId":"scope","kind":"other","rawInput":input},
            "options":[option("allow_once","allow_permissions_turn"),
                option("allow_once","allow_permissions_turn_strict_auto_review"),
                option("allow_always","allow_permissions_session"),
                option("reject_once","reject_permissions")]}));
        let url = "https://example.com/connect?state=abc";
        let link = ("elicitation/create", json!({"mode":"url","message":"Connect","url":url,"elicitationId":"e1"}));
        let server_link = ("session/request_permission", json!({
            "toolCall":{"toolCallId":"elicitation-e1","kind":"fetch",
                "rawInput":{"serverName":"files","description":"Connect","url":url}},
            "options":[option("allow_once","accept"),option("reject_once","decline"),option("reject_once","cancel")]}));
        let granted = |network: Value, path: &str| scope(json!({"cwd":"/tmp","permissions":{
            "network":network,"fileSystem":{"read":null,"write":[path]}}}));
        let message_secret = form(None, Value::Null, json!({"value":{"type":"string","title":"Value"}}));
        let message_secret = {
            let (method, mut params) = message_secret;
            params["message"] = "Enter your API key and password".into();
            (method, params)
        };
        let side_secret = form(None, Value::Null, json!({
            "env":{"type":"string","enum":["dev","prod"]},
            "env_custom":{"type":"string","title":"API Key"}}));
        let union = form(None, Value::Null, json!({"target":{"title":"Target","anyOf":[
            {"type":"string","title":"URL"},{"type":"integer","title":"ID"}]}}));
        let refused = json!({"outcome":{"outcome":"selected","optionId":"reject_permissions"}});
        let accept = |content: Value| json!({"action":"accept","content":content});
        let cancel = json!({"action":"cancel"});
        let steps = [(json!({"written":"many"}), false), (json!({"written":"3"}), true),
            (json!("예"), true), (json!("prod"), true)];
        let answered = accept(json!({"count":3,"dry":true,"env":"prod"}));
        for (name, dialect, (method, mut params), picks, expected) in [
            ("refusal", Dialect::Claude, refusal, vec![(json!("Retry with B"), true)],
                accept(json!({"choice":"retry_fallback"}))),
            ("claude server", Dialect::Claude, server(), steps.to_vec(), answered.clone()),
            ("codex server", Dialect::Codex, server(), steps.to_vec(), answered),
            ("timed", Dialect::Codex, timed(600_000), vec![(json!("Blue"), true)],
                accept(json!({"color":"Blue"}))),
            ("late", Dialect::Codex, timed(0), vec![], cancel.clone()),
            ("scope", Dialect::Codex, granted(json!({"enabled":true}), "/srv/data"), vec![(json!("allow"), true)],
                json!({"outcome":{"outcome":"selected","optionId":"allow_permissions_turn"}})),
            ("hidden network", Dialect::Codex, granted(json!({"allowedDomains":["example.com"]}), "/srv/data"),
                vec![(json!("deny"), true)], refused.clone()),
            ("masked path", Dialect::Codex, granted(Value::Null, "/srv/token=abc123/out"),
                vec![(json!("deny"), true)], refused.clone()),
            ("missing scope", Dialect::Codex, scope(json!({})), vec![(json!("deny"), true)], refused),
            ("link", Dialect::Claude, link, vec![(json!("allow"), true)], json!({"action":"accept"})),
            ("server link", Dialect::Codex, server_link, vec![(json!("allow"), true)],
                json!({"outcome":{"outcome":"selected","optionId":"accept"}})),
            ("several", Dialect::Agy, several,
                vec![(json!({"written":"teal"}), true), (json!("l"), true)],
                accept(json!({"color_other":"teal","size":"l"}))),
            ("message secret", Dialect::Claude, message_secret, vec![], cancel.clone()),
            ("side secret", Dialect::Codex, side_secret, vec![], cancel.clone()),
            ("union", Dialect::Claude, union, vec![], cancel.clone()),
            ("secret", Dialect::Claude, secret, vec![], cancel),
        ] {
            let mut stream = Stream::start(dialect).await;
            let request = stream.relay.request(None);
            let (done, _) = stream.turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                params["sessionId"] = agent.session().into();
                agent.peer.send(json!({"jsonrpc":"2.0","id":"form","method":method,"params":params})).await;
                for (picked, accepted) in picks {
                    let asked = || recorded_state(CHANNEL).filter(|t| t.question.is_some());
                    until(|| asked().is_some()).await;
                    let turn = asked().unwrap();
                    turn.permission_shown();
                    if let Some((_, _, ChoiceRequest::Approval { allow, .. })) = &turn.question {
                        assert_eq!(allow.is_some(), picked == "allow", "{name}");
                    }
                    let mut written = turn.pick(picked.clone(), || {}).expect(name);
                    assert!(turn.pick(picked, || {}).is_none(), "{name}");
                    assert_eq!(written.recv().await, Some(accepted), "{name}");
                }
                let frame = agent.frame().await;
                assert_eq!(frame["id"], "form", "{name}");
                assert_eq!(frame["result"], expected, "{name}");
                agent.say("answered").await;
                agent.end(id).await;
            }).await;
            done.unwrap();
            assert_eq!(stream.replies(), 1, "{name}");
        }
    })
    .await;
}

#[tokio::test]
async fn claude_question_during_an_autonomous_turn_is_answered() {
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        stream.agent.say("working").await;
        stream.watch(&Wire::default());
        let sid = stream.agent.session();
        stream.agent.peer.send(json!({"jsonrpc":"2.0","id":"form","method":"elicitation/create",
            "params":{"sessionId":sid,"mode":"form","toolCallId":"ask","message":"Which color?",
                "requestedSchema":{"type":"object","properties":{
                    "question_0":{"type":"string","oneOf":[{"const":"Red","title":"Red"},{"const":"Blue","title":"Blue"}]},
                    "question_0_custom":{"type":"string","title":"Other"}}}}})).await;
        until(|| recorded_state(CHANNEL).is_some_and(|t| t.question.is_some())).await;
        let turn = recorded_state(CHANNEL).unwrap();
        turn.permission_shown();
        assert!(turn.pick("Red".into(), || {}).is_some());
        let frame = stream.agent.frame().await;
        assert_eq!(frame["id"], "form");
        assert_eq!(
            frame["result"],
            json!({"action":"accept","content":{"question_0":"Red"}})
        );
    })
    .await;
}

#[tokio::test]
async fn permission_during_an_autonomous_turn_is_answered_once() {
    within(async {
        for dialect in [Dialect::Claude, Dialect::Codex] {
            let mut stream = Stream::settled(dialect).await;
            let wire = Wire::default();
            stream.agent.say("working").await;
            stream.watch(&wire);
            stream.agent.ask("late").await;
            stream.agent.allowed("late").await;
            stream.restart().await;
            stream.watch(&wire);
            let sid = stream.agent.session();
            stream
                .agent
                .peer
                .send(
                    json!({"jsonrpc":"2.0","id":"second","method":"session/request_permission",
                "params":{"sessionId":sid,"options":[{"kind":"allow_once","optionId":"once"}],
                "toolCall":{"kind":"execute","toolCallId":"late","rawInput":{"command":"pwd"}}}}),
                )
                .await;
            until(|| recorded_state(CHANNEL).is_some_and(|s| s.question.is_some())).await;
            skip(Duration::from_secs(9)).await;
            let frame = stream.agent.frame().await;
            assert_eq!(frame["id"], "second");
            assert_eq!(frame["result"]["outcome"]["outcome"], "cancelled");
            stream.agent.over().await;
            until(|| {
                contents(&wire)
                    .iter()
                    .any(|line| line.contains("요청을 거절했어요"))
            })
            .await;
            assert_eq!(stream.replies(), 2, "{dialect:?}");
            assert_eq!(stream.relay.accepted("session/prompt"), 1);
            stream.restart().await;
            stream.assert_written_permission_replies(&[
                (
                    "late",
                    json!({"outcome":"selected","optionId":"implement_plan"}),
                ),
                ("second", json!({"outcome":"cancelled"})),
            ]);
            assert_eq!(
                contents(&wire)
                    .iter()
                    .map(|line| line.matches("요청을 거절했어요").count())
                    .sum::<usize>(),
                1,
                "{dialect:?}"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn idle_retire_succeeds_after_the_late_permission_is_answered() {
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        let (dir, header) = stream.source();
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
    })
    .await;
}

#[tokio::test]
async fn stop_during_an_autonomous_turn_ends_the_execution_and_resumes() {
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        let wire = Wire::default();
        stream.watch(&wire);
        assert_eq!(autonomous::stop(CHANNEL).await, None);
        stream.agent.say("partial answer").await;
        let stopped = loop {
            if let Some(stopped) = autonomous::stop_for(CHANNEL, "claude").await {
                break stopped;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(stopped);
        (&mut stream.relay.running).await.unwrap().unwrap();
        until(|| stream.sealed().is_some()).await;
        let (body, footer, _) = stream.sealed().unwrap();
        assert_eq!(body, "partial answer");
        assert!(
            footer.starts_with(&format!("{STOPPED}\n-# 작업 정보 · ")),
            "{footer}"
        );
        assert!(footer.ends_with("\n-# 백그라운드 작업도 끝났어요."));
        assert_eq!(contents(&wire), [body, footer]);
        until(|| !autonomous::watched(CHANNEL, stream.execution())).await;

        let mut resumed = Stream::start(Dialect::Claude).await;
        let request = RecordedRequest {
            resume: Some(SESSION),
            ..resumed.relay.request(None)
        };
        let (done, _) = resumed
            .turn(request, async |agent: &mut Agent| {
                agent.greet().await;
                let id = agent.peer.request("session/resume").await;
                agent.reply(id, agent.opened()).await;
                let id = agent.peer.request("session/prompt").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        let resumes = resumed.relay.params("session/resume");
        assert_eq!(resumes[0]["sessionId"], SESSION);
    })
    .await;
}

#[tokio::test]
async fn output_after_the_terminal_is_published_once_across_restart() {
    within(async {
        for dialect in [Dialect::Claude, Dialect::Codex] {
            let mut stream = Stream::settled(dialect).await;
            let wire = Wire::default();
            if dialect == Dialect::Claude {
                for (id, name) in [
                    ("job", "API_KEY=fixture cargo test /fixtures/work"),
                    ("cancel", ""),
                    ("build", "cargo build --release"),
                ] {
                    stream
                        .agent
                        .update(json!({"sessionUpdate":"async_task_spawned",
                            "asyncTaskId":id, "taskType":"shell", "name":name}))
                        .await;
                }
                for (id, state) in [
                    ("job", "completed"),
                    ("job", "completed"),
                    ("build", "stopped"),
                    ("cancel", "stopped"),
                    ("build", "failed"),
                ] {
                    stream
                        .agent
                        .update(json!({"sessionUpdate":"async_task_state_update",
                            "asyncTaskId":id,"state":state}))
                        .await;
                }
            }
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
            let mut posted = contents(&wire);
            if dialect == Dialect::Claude {
                for expected in [
                    "-# ✅ 완료 · 백그라운드 명령",
                    "-# ❌ 실패 · cargo",
                    "-# 🛑 멈춤 · 백그라운드 명령",
                ] {
                    assert_eq!(
                        crate::domain::outbound::alert_origin::strip_operational_alert_origin(
                            &posted.remove(0)
                        )
                        .0,
                        expected
                    );
                }
            }
            assert_eq!(posted, [body, footer], "{dialect:?}");
        }
    })
    .await;
}

#[tokio::test]
async fn claude_answers_end_while_subagents_run_and_each_result_is_posted_once() {
    within(async {
        let mut stream = Stream::start(Dialect::Claude).await;
        let child = |worker: &str, id: &str, name: &str| {
            json!({"sessionUpdate":"tool_call","toolCallId":id,"status":"pending","title":name,
                "_meta":{"claudeCode":{"toolName":name,"parentToolUseId":worker}}})
        };
        let request = stream.relay.request(None);
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                for worker in ["alpha", "beta"] {
                    agent
                        .update(json!({"sessionUpdate":"tool_call","toolCallId":worker,
                            "status":"pending","title":"Task",
                            "_meta":{"claudeCode":{"toolName":"Agent"}}}))
                        .await;
                    agent
                        .update(
                            json!({"sessionUpdate":"tool_call_update","toolCallId":worker,
                            "status":"completed","_meta":{"claudeCode":{"toolResponse":{
                                "status":"async_launched","isAsync":true}}}}),
                        )
                        .await;
                }
                agent.say("launched").await;
                if !agent.leaves_subagents_running {
                    std::future::pending::<()>().await;
                }
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        stream.relay.reattach();
        stream.agent.over().await;
        stream.agent.update(child("alpha", "a1", "Bash")).await;

        let request = stream.next();
        let second = request.key;
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.followup().await;
                let mut inner = text("subagent words");
                inner["_meta"] = json!({"claudeCode":{"parentToolUseId":"beta"}});
                agent.update(inner).await;
                agent.say("second").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        assert_eq!(snapshot(&stream.relay, second).output.body, "second");
        stream.relay.reattach();

        for worker in ["alpha", "beta"] {
            let report = child(worker, &format!("{worker}-report"), "SubagentHandback");
            stream.agent.update(report).await;
            let turn = format!("autonomous-turn-{worker}");
            stream
                .agent
                .update(
                    json!({"sessionUpdate":"async_task_spawned","asyncTaskId":turn,
                    "taskType":"turn"}),
                )
                .await;
            stream.agent.say(&format!("done {worker}")).await;
            stream
                .agent
                .update(json!({"sessionUpdate":"async_task_state_update",
                    "asyncTaskId":turn,"state":"completed"}))
                .await;
            stream.agent.over().await;
        }
        stream.logged("autonomous-turn-beta").await;
        let wire = Wire::default();
        for _ in 0..2 {
            stream.watch(&wire);
            until(|| {
                let journals = stream.journals();
                journals.len() == 2 && journals.iter().all(|state| state["ended"] == "Complete")
            })
            .await;
            autonomous::flush(CHANNEL, WAIT_CAP).await;
            stream.restart().await;
        }
        let posted = contents(&wire);
        let bodies: Vec<_> = posted
            .iter()
            .filter(|line| !line.starts_with("-# "))
            .collect();
        assert_eq!(bodies, ["done alpha", "done beta"], "{posted:?}");
    })
    .await;
}

#[tokio::test]
async fn background_task_finished_mid_sentence_keeps_the_answer_and_posts_one_line() {
    const COMMAND: &str = "cargo build /fixtures/work";
    for (kind, tool, name, states, line) in [
        (
            "shell",
            "Bash",
            COMMAND,
            &["stopped", "completed"][..],
            "-# ✅ 완료 · 빌드",
        ),
        (
            "monitor",
            "Monitor",
            "빌드",
            &["completed"][..],
            r#"-# ✅ Monitor "빌드" stream ended"#,
        ),
        (
            "monitor",
            "Monitor",
            "빌드",
            &["failed"][..],
            r#"-# ❌ Monitor "빌드" script failed"#,
        ),
        (
            "monitor",
            "Monitor",
            "빌드",
            &["stopped"][..],
            r#"-# 🛑 Monitor "빌드" stopped"#,
        ),
        (
            "workflow",
            "Workflow",
            "build-flow",
            &["completed"][..],
            "-# ✅ 워크플로 완료 · 빌드",
        ),
        (
            "workflow",
            "Workflow",
            "build-flow",
            &["failed"][..],
            "-# ❌ 워크플로 실패 · 빌드",
        ),
        (
            "workflow",
            "Workflow",
            "build-flow",
            &["stopped"][..],
            "-# 🛑 워크플로 멈춤 · 빌드",
        ),
    ] {
        within(async {
            let mut stream = Stream::start(Dialect::Claude).await;
            let request = stream.relay.request(None);
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    let id = agent.open().await;
                    agent
                        .update(json!({"sessionUpdate":"tool_call","toolCallId":"bash",
                "_meta":{"claudeCode":{"toolName":tool}}, "kind":"execute","status":"in_progress",
                "rawInput":{"command":"cargo build /fixtures/work","description":"빌드"}}))
                        .await;
                    agent
                        .update(
                            json!({"sessionUpdate":"async_task_spawned","toolCallId":"bash",
                "asyncTaskId":"job","taskType":kind,"name":name,"description":"빌드"}),
                        )
                        .await;
                    agent
                        .update(
                            json!({"sessionUpdate":"tool_call_update","toolCallId":"bash",
                "status":"completed"}),
                        )
                        .await;
                    agent.say("first").await;
                    agent.end(id).await;
                })
                .await;
            done.unwrap();
            stream.relay.reattach();
            stream.agent.say("백그라운드 작업이 끝났").await;
            for status in states {
                stream
                    .agent
                    .update(json!({"sessionUpdate":"async_task_state_update",
                "asyncTaskId":"job","state":status}))
                    .await;
            }
            stream.agent.say("습니다.").await;
            stream.agent.over().await;
            stream.logged("USD").await;
            let wire = Wire::default();
            stream.watch(&wire);
            until(|| stream.sealed().is_some()).await;
            autonomous::flush(CHANNEL, WAIT_CAP).await;
            let (body, footer, _) = stream.sealed().unwrap();
            assert_eq!(body, "백그라운드 작업이 끝났습니다.");
            let posted = contents(&wire);
            assert_eq!(
                crate::domain::outbound::alert_origin::strip_operational_alert_origin(&posted[0]).0,
                line
            );
            assert_eq!(posted[1..], [body, footer]);
            stream.restart().await;
        })
        .await;
    }
}

#[tokio::test]
async fn long_codex_command_result_fits_one_message_during_the_next_answer() {
    within(async {
        let job = |kind: &str| {
            json!({"sessionUpdate": kind, "toolCallId": "build", "asyncTaskId": "job",
                "taskType": "shell", "name": "build", "state": "completed"})
        };
        let mut stream = Stream::start(Dialect::Codex).await;
        let request = stream.relay.request(None);
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                agent
                    .update(json!({"sessionUpdate": "tool_call", "toolCallId": "build",
                        "kind": "execute", "status": "in_progress"}))
                    .await;
                agent.update(job("async_task_spawned")).await;
                agent.say("first").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        stream.relay.reattach();
        let request = stream.next();
        let lease = TurnLease {
            key: request.key,
            revision: NonZeroU64::MIN,
        };
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.followup().await;
                agent.update(job("async_task_state_update")).await;
                let data = format!("{}build-end", "abc 😀 ".repeat(500));
                agent
                    .update(
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": "build",
                        "status": "completed",
                        "_meta": {"terminal_output_delta": {"data": data}}}),
                    )
                    .await;
                agent.say("second").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        let output = snapshot(&stream.relay, lease.key).output;
        let source = (stream.execution(), &[][..], None);
        let (root, gate) = (stream.root.path(), stream.gate.as_ref());
        let mut live = crate::services::chat::agy_delivery::LiveReplay::reserve_recorded(
            root,
            gate,
            stream.epoch,
            lease,
            source,
            None,
        )
        .unwrap();
        live.capture(root, &output, None).unwrap();
        let wire = Wire::default();
        live.drain_all(&wire, &Delivery).await.unwrap();
        let posted = contents(&wire);
        let results: Vec<_> = posted.iter().filter(|p| p.contains("build-end")).collect();
        assert_eq!(results.len(), 1, "{posted:?}");
        assert!(results[0].encode_utf16().count() <= 2000);
    })
    .await;
}

#[tokio::test]
async fn agy_background_work_is_held_as_soon_as_its_answer_is_out() {
    within(async {
        let mut stream = Stream::start(Dialect::Agy).await;
        let request = stream.relay.request(None);
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                agent
                    .update(json!({"sessionUpdate": "tool_call", "toolCallId": "one",
                        "kind": "execute", "status": "in_progress"}))
                    .await;
                agent.say("started").await;
                agent
                    .update(json!({"sessionUpdate": "usage_update", "used": 1, "size": 100}))
                    .await;
                let agy = Dialect::Agy.id();
                until(|| autonomous::holds_background(CHANNEL, agy)).await;
                assert!(!autonomous::answer_left_background(CHANNEL, agy));
                agent
                    .update(
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": "one",
                        "status": "completed"}),
                    )
                    .await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
    })
    .await;
}

#[tokio::test]
async fn cards_saved_with_other_ordinals_stay_put_while_the_answer_continues() {
    use crate::services::chat::agy_delivery::{
        LiveReplay, live::visible_cards, record_custody_scan, recover_custody,
    };

    let call = |id: &str, name: &str| {
        json!({"sessionUpdate":"tool_call","toolCallId":id, "kind":"execute","status":"completed",
            "_meta":{"claudeCode":{"toolName":"Bash"}},
            "rawInput":{"command":"ls","description":name}})
    };
    let thought = |text: &str| {
        json!({"sessionUpdate":"agent_thought_chunk","messageId":"m0",
            "content":{"type":"text","text":text}})
    };
    for stopped_at in ["line", "tool", "text"] {
        within(async {
            let mut stream = Stream::start(Dialect::Claude).await;
            let (dir, header) = stream.source();
            let (root, gate) = (stream.root.path(), stream.gate.as_ref());
            let execution = header.execution_nonce;
            let (relay, agent) = (&stream.relay, &mut stream.agent);
            let key = relay.key;
            let lease = TurnLease {
                key,
                revision: NonZeroU64::MIN,
            };
            let source = (execution, &[][..], None);
            let mut old =
                LiveReplay::reserve_recorded(root, gate, stream.epoch, lease, source, None)
                    .unwrap();
            let wire = Wire::default();
            let request = relay.request(None);
            let mut seen = Observation::default();
            let run = prompt_recorded(&relay.launch, request, (gate, stream.epoch), &mut seen);
            let mut expected = vec!["생각 하나", "도구 하나", "완료", "완료"];
            let (done, ()) = tokio::join!(run, async {
                let id = agent.open().await;
                agent.update(thought("생각 하나")).await;
                agent.update(call("a", "도구 하나")).await;
                for job in ["job-1", "job-2"] {
                    agent
                        .update(
                            json!({"sessionUpdate":"async_task_spawned","toolCallId":"a",
                            "asyncTaskId":job,"taskType":"shell","name":"ls"}),
                        )
                        .await;
                    agent
                        .update(json!({"sessionUpdate":"async_task_state_update",
                            "asyncTaskId":job,"state":"completed"}))
                        .await;
                }
                if stopped_at == "text" {
                    agent.say("중간 글.").await;
                    agent
                        .update(json!({"sessionUpdate":"tool_call","toolCallId":"unnamed",
                            "title":"","status":"pending"}))
                        .await;
                    expected.push("중간 글.");
                }
                if stopped_at == "tool" {
                    agent.update(thought("생각 둘")).await;
                    agent.update(call("b", "도구 둘")).await;
                    agent.say("첫 글.").await;
                    agent.update(call("c", "도구 셋")).await;
                    expected.extend(["생각 둘", "도구 둘", "첫 글.", "도구 셋"]);
                }
                let last = match stopped_at {
                    "line" => "job-2",
                    "tool" => "도구 셋",
                    _ => "unnamed",
                };
                Stream::wait_for_record(relay, last).await;
                until(|| snapshot(relay, key).output.completion_cards().count() == 2).await;
                let output = snapshot(relay, key).output;
                let lines: Vec<_> = output.completion_cards().map(|(_, line)| line).collect();
                let (before, after): (Vec<_>, Vec<_>) =
                    visible_cards(root, CHANNEL, &output, None, &mut old.changes())
                        .into_iter()
                        .map(|card| card.activity)
                        .filter(|card| card.ordinal < lines[0].ordinal)
                        .partition(|card| card.ordinal < 2);
                let counted = lines.iter().cloned().zip(2..).map(|(mut line, ordinal)| {
                    line.ordinal = ordinal;
                    line
                });
                let moved = after.into_iter().map(|mut card| {
                    card.ordinal += 2;
                    card.tool_end = card.tool_end.map(|end| end + 2);
                    card
                });
                for card in before.into_iter().chain(counted).chain(moved) {
                    old.queue(card, true, None).unwrap();
                }
                old.drain_all(&wire, &Delivery).await.unwrap();
                let sent = contents(&wire);
                drop(old);
                gate.lost();
                let epoch = gate.acquired();
                let reopen =
                    || LiveReplay::open_recorded(root, gate, epoch, lease, execution, None);

                let mut next = call("d", "도구 넷");
                if stopped_at == "text" {
                    next["sessionUpdate"] = "tool_call_update".into();
                    next["toolCallId"] = "unnamed".into();
                }
                agent.update(next).await;
                agent.update(thought("생각 셋")).await;
                agent.say("둘째 글.").await;
                agent.update(call("e", "도구 다섯")).await;
                Stream::wait_for_record(relay, "도구 다섯").await;
                for _ in 0..2 {
                    let mut live = reopen().unwrap();
                    live.capture(root, &snapshot(relay, key).output, None)
                        .unwrap();
                    live.drain_all(&wire, &Delivery).await.unwrap();
                }
                assert_eq!(contents(&wire)[..sent.len()], sent);
                agent.say("마지막 답.").await;
                agent.end(id).await;
            });
            drop(done);
            until(|| snapshot(relay, key).terminal.is_some()).await;
            record_custody_scan(root, [CHANNEL]);
            for _ in 0..2 {
                let relay = (dir.as_path(), &header, None, None);
                let recovered =
                    recover_custody(root, CHANNEL, relay, gate, &wire, &Delivery, &Settled);
                assert!(recovered.await.unwrap());
            }
            expected.extend([
                "도구 넷",
                "생각 셋",
                "둘째 글.",
                "도구 다섯",
                "마지막 답.",
                "-#",
            ]);
            let posted = contents(&wire);
            assert_eq!(posted.len(), expected.len(), "{stopped_at}: {posted:?}");
            for (post, text) in posted.iter().zip(expected) {
                assert!(post.contains(text), "{text}: {posted:?}");
            }
            assert_eq!(wire.posts(), posted.len());
        })
        .await;
    }
}

#[test]
fn concurrent_tool_turns_finish_once_and_continue_across_restart_pg() {
    restarted_turns(Restart::Sweep);
    for generation in [Generation::Quiet, Generation::Tool, Generation::Partial] {
        for replace in [true, false] {
            restarted_turns(Restart::Stop(
                Dialect::Claude,
                generation,
                replace,
                false,
                false,
            ));
        }
    }
    restarted_turns(Restart::Stop(
        Dialect::Claude,
        Generation::Quiet,
        false,
        true,
        false,
    ));
    for dialect in [Dialect::Codex, Dialect::Agy] {
        for generation in [Generation::Quiet, Generation::Partial] {
            for replace in [true, false] {
                restarted_turns(Restart::Stop(dialect, generation, replace, false, false));
            }
        }
    }
    for generation in [Generation::Quiet, Generation::Partial] {
        restarted_turns(Restart::CancelledFirst(generation));
    }
    for generation in [Generation::Quiet, Generation::Partial] {
        for replace in [true, false] {
            restarted_turns(Restart::Stop(
                Dialect::Agy,
                generation,
                replace,
                false,
                true,
            ));
        }
    }
    for dialect in [Dialect::Claude, Dialect::Codex] {
        restarted_turns(Restart::Stop(dialect, Generation::Quiet, true, false, true));
    }
}

#[test]
fn adopted_tool_turns_publish_without_a_periodic_sweep_pg() {
    restarted_turns(Restart::Adopt);
}

#[test]
fn woken_answer_is_posted_while_a_command_runs_without_a_periodic_sweep_pg() {
    restarted_turns(Restart::Woken);
}

#[test]
fn agy_answer_after_restart_reaches_discord_once_pg() {
    restarted_turns(Restart::AgyQuestion);
}

use joined_turn::screen_turn_takes_people;
pub(crate) use joined_turn::{Busy, send_people, switch_ai, wait_behind};

mod joined_turn {
    use super::{Arc, Path, TestPostgresDb, Value, admit_phone, json};
    use crate::config::session_hosts::force_config_for_test;
    use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
    use crate::domain::human_input::native_source::Source;
    use crate::domain::{ids::ChannelId, provider::ProviderKind};
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage as make;
    use crate::services::chat::finish::test_support::native_turn::{
        SupplyCapture, active_owner, b2b_active, codex_input, codex_reply, native_poll,
        owned_receipts, r3_keyed, receipt_fixture, reserve_receipt,
    };
    use crate::services::chat::input::test_fixture::{StoredRuntime, seed_session};
    use crate::services::chat::queue::input_owner::ingress::enqueue;
    use crate::services::chat::stop::codex_stop_delivery_hook_test_support::TestBindingRoot;
    use crate::services::chat::stop::codex_stop_delivery_test_support::Case;
    use crate::services::chat::{self, SharedData};
    use crate::services::hosted_admission::{Admission, force_for_test};
    use crate::services::hosted_launch::{force_writer_accepts, o_store_for_test};
    use crate::services::session_host::HostKind;
    use crate::services::session_host::registry::session_core_rig_tests::FakeCore;
    use crate::services::session_host::registry::session_core_rig_tests::boot_config;
    use crate::services::session_host::session_fixture_tests::NODE;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
    use crate::services::tui_o::cutover::{boot_ownership, test_override::force_boot};
    use crate::services::tui_o::{ownership::OwnershipGate, turn_mode::TestConfirmation};
    use crate::services::tui_o::{shadow::ShadowProvider, writer::host};
    use crate::services::tui_prompt_dedupe::TEST_LOCK;
    use crate::services::turn_orchestrator::{
        QueuePersistenceContext,
        queued_head::root_test_support::{hydrate, queue},
        test_support::queue_item,
    };
    use ProviderKind::{Claude, Codex};
    use adk_test_support::test_support::wait::{WAIT_CAP, poll_within};
    use poise::serenity_prelude::Http;
    use std::{fs::File, io::Write, sync::atomic::Ordering};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Busy {
        RoutineFirst,
        Subagents,
        Restarted,
        Switched,
    }

    pub(crate) async fn switch_ai(
        pool: &sqlx::PgPool,
        channel: u64,
        provider: &ProviderKind,
        first: u64,
        (http, session): (&Http, &str),
    ) {
        use crate::db::agents::{channel_ai, channel_snapshot, finish_switch, visible};
        use crate::services::chat::actions::text_command_match::is_text_command;
        use crate::services::chat::prompt::ChannelRecentContextManifestInput as Context;
        let other = if *provider == Claude { Codex } else { Claude };
        let (old, new) = (other.as_str(), provider.as_str());
        let choose = |change| channel_ai(pool, channel, channel, &other, change);
        choose(None).await.unwrap();
        for (name, id) in [(new, first - 3), (old, first - 2)] {
            visible(pool, channel, name, &[id], None).await.unwrap();
        }
        choose(Some(provider)).await.unwrap();
        finish_switch(pool, channel, &other, provider)
            .await
            .unwrap();
        let target = ChannelId::new(channel);
        let (http, input) = (Some(http), (first, &[][..]));
        let session = Some(session);
        Context::unread(
            Some(pool),
            new,
            http,
            target,
            session,
            input,
            (is_text_command, crate::services::chat::messenger::post_url),
        )
        .await
        .unwrap();
        let state = channel_snapshot(pool, channel).await.unwrap();
        assert!(!state["read"][new]["from"].is_null(), "{state}");
    }

    pub(crate) async fn wait_behind(
        shared: &Arc<SharedData>,
        channel: u64,
        first: u64,
        busy: Busy,
    ) -> (Vec<(u64, String)>, Vec<(u64, String)>) {
        let target = ChannelId::new(channel);
        let persistence = QueuePersistenceContext::new(&shared.provider, &shared.token_hash, None);
        hydrate(&shared.mailbox(target), persistence, target).await;
        let mut waits = Vec::new();
        if matches!(busy, Busy::RoutineFirst | Busy::Restarted) {
            waits = vec![
                (first + 1, "routine 1".to_owned()),
                (first + 2, "routine 2".to_owned()),
                (first + 3, "DISPATCH: separate".to_owned()),
            ];
        }
        for (id, text) in waits.iter().take(2) {
            let context = json!({"origin":"headless","source":"wake-watch",
                "metadata":{"routine_id":"fixture","interrupt_policy":"next_turn"}});
            let item = queue_item(channel, *id, 1, 5, text.clone());
            shared
                .mailbox(target)
                .v2_admit_ticket_with_context(item, format!("routine-{id}"), context)
                .await
                .unwrap();
        }
        send(shared, channel, waits.iter().skip(2).cloned()).await;
        let people = send_people(shared, channel, first + 4..first + 11).await;
        (waits, people)
    }

    pub(crate) async fn send_people(
        shared: &Arc<SharedData>,
        channel: u64,
        ids: std::ops::Range<u64>,
    ) -> Vec<(u64, String)> {
        let mut people = Vec::new();
        for id in ids {
            let text = format!("person {id}");
            let sent = if id % 2 == 0 {
                admit_phone(shared, channel, &text).await.0
            } else {
                send(shared, channel, std::iter::once((id, text.clone()))).await;
                id
            };
            people.push((sent, text));
        }
        people
    }

    async fn send(
        shared: &Arc<SharedData>,
        channel: u64,
        texts: impl Iterator<Item = (u64, String)>,
    ) {
        for (id, text) in texts {
            let input = chat::mailbox_ops::soft_input(
                id.into(),
                7.into(),
                text,
                None,
                Some("discord"),
                None,
            );
            let queued = enqueue(shared, &shared.provider, ChannelId::new(channel), &input).await;
            assert!(queued.unwrap().enqueued);
        }
    }

    pub(super) fn screen_turn_takes_people(provider: ProviderKind, busy: Busy) {
        let _runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let n = 125_600 + 10 * u64::from(provider == Codex) + busy as u64;
        let channel = Case::channel(n).get();
        let session_root = crate::config::runtime_root().unwrap();
        let core = FakeCore::start(HostKind::HerdrCore);
        let config = boot_config(
            (NODE, &channel.to_string(), &provider),
            core.kind(),
            &[&core],
        );
        let mut config = serde_json::to_value(config).unwrap();
        config["tui_o"] = json!({"writer":{"channels":[channel]}, "turn":{"all_owned":false}});
        let config: crate::config::Config = serde_json::from_value(config).unwrap();
        let adoption = if provider == Claude {
            Adoption::Pending
        } else {
            Adoption::Committed
        };
        let boot = BootChannels::validate(&config).unwrap().adopted(adoption);
        let (root, stop) = (session_root.clone(), session_root.join("absent-stop"));
        let install = move || {
            (
                TestBindingRoot::enter(Some(&root)),
                force_boot(boot.clone()),
                force_for_test(Admission::new(true, Some(stop.clone()))),
                force_writer_accepts(Some(true)),
                force_config_for_test(&config).with_screen(),
            )
        };
        let _here = install();
        let _turns = TestConfirmation::new(channel);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || std::mem::forget(install()))
            .build()
            .unwrap()
            .block_on(screen_case(provider, n, busy, &core, &session_root));
    }

    async fn open_turn(
        shared: &Arc<SharedData>,
        case: &Case,
        dir: &Path,
        record: &HostedExecution,
    ) -> Fixture {
        let (channel, now) = (case.channel.get(), chrono::Utc::now);
        let at = record.location.as_ref().unwrap();
        let target = json!({"host":at.host, "owner":record.owner.logical_key,
            "root":at.socket_addr, "execution_nonce":record.execution_nonce});
        let file = case.path.metadata().unwrap();
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&file);
        let provider = case.provider.as_str();
        let source = Source {
            origin: Source::origin(target, provider.into(), "parent".into(), case.path.clone()),
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        };
        let message = channel + 1;
        let (id, key) = reserve_receipt(shared, channel, message, &source, "go", true).await;
        r3_keyed(shared, channel, &id, &key).await;
        let owner = active_owner(shared, channel).await;
        let turn = receipt_fixture(&owner, &id, &dir.join("frames.json")).await;
        let nonce = &turn.ticket.owning_episode.as_ref().unwrap().turn_nonce;
        sqlx::query(
            "UPDATE sessions SET status='turn_active', active_turn_nonce=$1 WHERE channel_id=$2",
        )
        .bind(nonce)
        .bind(channel.to_string())
        .execute(shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
        let rows: Vec<Value> = if case.provider == Claude {
            vec![
                json!({"type":"assistant","uuid":"part-0","sessionId":"parent","timestamp":now(),
                "apiBlockIndex":0,"message":{"id":"reply","role":"assistant","stop_reason":null,
                "content":[{"type":"text","text":"part 0"}]}}),
            ]
        } else {
            let input = codex_input("turn-a", "go").into_iter();
            input
                .chain(codex_reply("turn-a", "part 0", "commentary"))
                .collect()
        };
        for row in rows {
            case.append_claude_row(row);
        }
        let mut capture = SupplyCapture::new(&turn, &dir.join("writer"), true);
        native_poll(&mut capture, shared).await;
        assert!(!owned_receipts(&owner, &id).await.is_empty());
        turn
    }

    async fn screen_case(
        provider: ProviderKind,
        n: u64,
        busy: Busy,
        core: &FakeCore,
        session_root: &Path,
    ) {
        use crate::services::chat::input::start::owner_drive_for_test;
        use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
        use crate::services::chat::queue::input_owner::{
            drive,
            refusal::{Cause, Failure, NoKey},
        };
        use crate::services::chat::test_fixtures::discord_http::MockDiscord;
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let root = tempfile::tempdir().unwrap();
        let case = Case::new(make, &pool, session_root, provider.clone(), n).await;
        let (target, channel) = (case.channel, case.channel.get());
        let mut record = case.record.clone();
        let hosts = core.take_over_stored(&pool, &mut record, &[]).await;
        let _hosts = hosts.with_screen();
        let output = root.path().join("writer-source.jsonl");
        std::fs::write(&output, "").unwrap();
        let source =
            crate::services::tui_o::shadow::binding_reader::source_id_for("parent", &output)
                .unwrap();
        let io = host::test_io::TestHost::new([(channel, source)]);
        let logical = case.owner.logical_key.clone();
        io.sessions.lock().unwrap().insert(channel, logical.clone());
        let gate = Arc::new(OwnershipGate::default());
        let _writer = (provider == Claude).then(|| {
            host::start_managed(ShadowProvider::Claude, true, boot_ownership(), || {
                host::HostParts {
                    io: io.clone(),
                    runtime_root: Some(session_root.to_owned()),
                    gate: gate.clone(),
                    readiness: host::process_readiness(),
                }
            })
        });
        let _store = if provider == Claude {
            gate.acquired();
            poll_within(
                async || {
                    host::channel_accepts(channel)
                        .then_some(())
                        .ok_or_else(|| format!("{:?}", io.alarms.0.lock().unwrap()))
                },
                WAIT_CAP,
                "the screen's answer writer",
            )
            .await
            .unwrap();
            None
        } else {
            let (store, era) = o_store_for_test(session_root, &[channel]);
            let mut opened = store.open_channel(&era, channel).unwrap().unwrap();
            opened.set_binding_checkpoint(1).unwrap();
            drop(opened);
            Some((store, era))
        };
        let transcript = case.path.clone();
        let writes = provider == Claude;
        {
            let mut world = core.world();
            world.sessions[0].report("working");
            world.on_input = Some(Box::new(move |session| {
                if writes {
                    let row = json!({"type":"queue-operation","operation":"enqueue",
                        "content":session.typed.last(),"sessionId":"parent",
                        "timestamp":chrono::Utc::now()});
                    let mut log = File::options().append(true).open(&transcript).unwrap();
                    writeln!(log, "{row}").unwrap();
                }
            }));
        }
        let first = 940_000_008_836_000 + 20 * n;
        let discord = MockDiscord::start_with(Arc::new(|_, path| {
            path.ends_with("/messages").then(|| (200, json!([])))
        }))
        .await;
        let _http = chat::state::test_rest::install(discord.http.clone());
        crate::config_live_reload::install(crate::config::Config::default());
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        if busy == Busy::Switched {
            switch_ai(&pool, channel, &provider, first, (&discord.http, "parent")).await;
        }
        let stored = StoredRuntime::at(root.path());
        let open = async |previous| {
            let mut shared = stored.restart(previous).await;
            let own = Arc::get_mut(&mut shared).unwrap();
            own.restart.current_generation = 1;
            own.owner_wake = |_, _| {};
            own.restart.reconcile_done.store(true, Ordering::Release);
            seed_session(&shared, target).await;
            let name = logical.strip_prefix(&format!("AgentDesk-{}-", provider.as_str()));
            let mut core = shared.core.lock().await;
            core.sessions.get_mut(&target).unwrap().channel_name = name.map(str::to_owned);
            drop(core);
            shared
        };
        let mut shared = open(case.shared.clone()).await;
        let turn = open_turn(&shared, &case, root.path(), &record).await;
        if busy == Busy::Subagents {
            case.append_claude_row(if provider == Claude {
                json!({"type":"assistant","uuid":"child","sessionId":"parent",
                    "timestamp":chrono::Utc::now(),"message":{"id":"child","role":"assistant",
                    "stop_reason":"tool_use","content":[{"type":"tool_use","id":"child",
                    "name":"Agent","input":{"description":"private task","prompt":"look"}}]}})
            } else {
                json!({"timestamp":chrono::Utc::now(),"type":"response_item","payload":{
                    "type":"function_call","name":"spawn_agent","call_id":"child",
                    "arguments":"{}"}})
            });
        }
        let (mut waits, mut people) = wait_behind(&shared, channel, first, busy).await;
        if busy == Busy::Restarted {
            waits.rotate_right(1);
            shared = open(shared).await;
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            hydrate(&shared.mailbox(target), persistence, target).await;
            people.extend(send_people(&shared, channel, first + 11..first + 14).await);
            assert!(!shared.mailbox(target).has_active_turn().await.unwrap());
        } else {
            b2b_active(&turn, &shared).await;
        }
        assert!(crate::db::agents::can_join_turn(&pool, channel, provider.as_str()).await);
        let begun = Arc::new(std::sync::Mutex::new(Vec::new()));
        let started = begun.clone();
        drive::wake(owner_drive_for_test(
            (shared.mailbox(target), Some(pool.clone())),
            (provider.clone(), channel),
            Arc::new(move |front| {
                started.lock().unwrap().push(front.1.text.clone());
                let refusal = NoKey::new(Cause::TurnRunning, "the restored turn still runs");
                Box::pin(async { Err(Failure::veto(refusal)) })
            }),
            Some(shared.clone()),
        ));
        poll_within(
            async || {
                let typed = core.world().sessions[0].typed.concat();
                let left = queue(&shared.mailbox(target)).await;
                let places: Vec<_> = people
                    .iter()
                    .map(|(_, text)| {
                        let at = typed.find(text)?;
                        (typed.rfind(text) == Some(at)).then_some(at)
                    })
                    .collect();
                (left == waits
                    && places.iter().all(Option::is_some)
                    && places.is_sorted()
                    && waits.iter().all(|(_, text)| !typed.contains(text)))
                .then_some(())
                .ok_or_else(|| {
                    let handed = OwnerTurn::drive_results(channel);
                    format!("handed {handed:?} waiting {left:?} typed {typed:?}")
                })
            },
            WAIT_CAP,
            "every person reaches the running screen once, in order",
        )
        .await
        .unwrap();
        assert!(begun.lock().unwrap().is_empty(), "{begun:?}");
        drop(shared);
        pool.close().await;
        db.drop().await;
    }
}

#[test]
fn a_person_joins_the_running_turn_for_every_ai_and_connection_pg() {
    use crate::services::chat::agy_delivery::recovery_tests::agy_screen_takes_people;
    let mut waited = Vec::new();
    for (dialect, screen) in Dialect::ALL
        .into_iter()
        .flat_map(|dialect| [(dialect, false), (dialect, true)])
    {
        for busy in [
            Busy::RoutineFirst,
            Busy::Subagents,
            Busy::Restarted,
            Busy::Switched,
        ] {
            let row = || match screen {
                true if dialect == Dialect::Agy => agy_screen_takes_people(busy),
                true => screen_turn_takes_people(dialect.provider(), busy),
                false => restarted_turns(Restart::Join(dialect, busy)),
            };
            if std::panic::catch_unwind(row).is_err() {
                waited.push((dialect, screen, busy));
            }
        }
    }
    assert!(waited.is_empty(), "(AI, screen, situation): {waited:?}");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Generation {
    Quiet,
    Tool,
    Partial,
}

#[derive(Clone, Copy)]
enum Restart {
    Synthetic,
    Stop(Dialect, Generation, bool, bool, bool),
    CancelledFirst(Generation),
    Join(Dialect, Busy),
    Sweep,
    Adopt,
    AgyQuestion,
    Woken,
}

#[test]
fn agy_restart_returns_a_synthetic_input_on_its_original_ticket_pg() {
    restarted_turns(Restart::Synthetic);
}

async fn admit_phone(
    shared: &Arc<crate::services::chat::SharedData>,
    channel: u64,
    text: &str,
) -> (u64, String) {
    use crate::services::chat::queue::input_owner::{
        admission::{Admission, admit_with_context},
        start::{HeadlessProvenance, original},
    };
    let mailbox = shared.mailbox(channel.into());
    let mut context = HeadlessProvenance {
        owner: (7, "phone:7"),
        source: Some("phone"),
        metadata: Some(json!({"human_input":{"source":"phone","origin_id":text}})),
        channel_hint: None,
        dm: None,
    }
    .json("");
    let (item, ticket) = original(&mailbox, ("", channel, text), &mut context)
        .await
        .unwrap();
    let admitted = admit_with_context(&mailbox, &item, ticket, context).await;
    let Admission::Accepted(ticket) = admitted else {
        panic!("{admitted:?}")
    };
    (item.message_id, ticket.as_str().to_owned())
}

fn write_stopped_rollout(root: &Path, relay: &TestRelay, steer: &Value, generation: Generation) {
    let opening = relay.params("session/prompt").remove(0);
    let event = |payload: Value| json!({"type":"event_msg","timestamp":chrono::Utc::now().to_rfc3339(),"payload":payload});
    let item =
        |item: Value| event(json!({"type":"item_completed","turn_id":"stopped","item":item}));
    let input = |params: &Value| item(json!({"type":"UserMessage","content":params["prompt"]}));
    let mut rows = vec![
        json!({"type":"session_meta","payload":{"id":THREAD,"cwd":"/tmp"}}),
        event(json!({"type":"task_started","turn_id":"stopped","root_turn_id":"stopped"})),
        input(&opening),
        json!({"type":"response_item","payload":{"type":"function_call","call_id":"t"}}),
        input(&steer["params"]),
        json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"t"}}),
    ];
    if generation != Generation::Quiet {
        rows.push(item(json!({"type":"AgentMessage"})));
    }
    rows.push(event(json!({"type":"turn_aborted","turn_id":"stopped"})));
    let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
    let folder = root.join("codex/sessions/2026/10/02");
    std::fs::create_dir_all(&folder).unwrap();
    let name = format!("rollout-2026-10-02T00-00-00-{THREAD}.jsonl");
    std::fs::write(folder.join(name), rows).unwrap();
}

fn restarted_turns(restart: Restart) {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedState, ProcessStamp, test_support,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::{
        agy_delivery::{LiveReplay, TranscriptSource, record_custody_scan, unfinished},
        outbound::answer_port::agy::recovery::{adopt_restarted_turns, recover_pending},
        recovery::boot::periodic_recovery_pass,
        shared_state::ChannelOwners,
        state::test_rest,
        task_supervisor::spawn_observed,
        test_fixtures::{
            discord_http::{MockDiscord, message_json},
            discord_user_json,
        },
    };
    use crate::services::tui_o::cutover::test_override;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::utils::process_image::provenance::{StartIdentity, process_start_for_test};
    use tokio::sync::Barrier;

    async fn run(
        dialect: Dialect,
        channel: u64,
        both: &Barrier,
        root: &Path,
        pool: &sqlx::PgPool,
        activation: ActivationRoot,
        restart: Restart,
    ) {
        let adopt = matches!(
            restart,
            Restart::Adopt | Restart::AgyQuestion | Restart::Woken
        );
        let woken = matches!(restart, Restart::Woken);
        let synthetic = matches!(restart, Restart::Synthetic);
        let stop = match restart {
            Restart::Synthetic => Some((Generation::Quiet, true, false)),
            Restart::Stop(_, generation, replace, leaving, _) => {
                Some((generation, replace, leaving))
            }
            Restart::CancelledFirst(generation) => Some((generation, true, false)),
            _ => None,
        };
        let cancelled_first = matches!(restart, Restart::CancelledFirst(_));
        let errored = matches!(restart, Restart::Stop(.., true));
        let mut stream = Stream::start_on(dialect, channel, root).await;
        let join = match restart {
            Restart::Join(_, busy) => Some(busy),
            _ => None,
        };
        let (dir, header) = stream.source();
        let mut owner = stream.relay.launch.plan().owner.clone();
        owner.runtime_root = root.display().to_string();
        owner.logical_key = format!("AgentDesk-{}-hosted", dialect.id());
        if let Some((generation, replace, leaving)) = stop {
            let offset = 4 * generation as u64
                + 2 * u64::from(replace)
                + 16 * u64::from(leaving || cancelled_first)
                + 32 * dialect as u64
                + 128 * u64::from(errored);
            stream.relay.key.id = NonZeroU64::new(if synthetic {
                9_100_000_000_000_009_001
            } else {
                940_000_008_834_000 + offset
            })
            .unwrap();
        } else if join.is_some() {
            stream.relay.key.id = NonZeroU64::new(940_000_008_835_000).unwrap();
        }
        let open = || {
            let owners = ChannelOwners::new(activation.clone()).unwrap();
            let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
            let inner = Arc::get_mut(&mut shared).unwrap();
            inner.provider = dialect.provider();
            inner.set_token_hash_for_test(&owner.discord_token_hash);
            if stop.is_some() || join.is_some() {
                inner.owner_wake = |_, _| {};
                inner
                    .restart
                    .reconcile_done
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            assert!(shared.restart.native_channel_owners.set(owners).is_ok());
            shared
        };
        let mut shared = open();
        let pid = std::process::id();
        let start = match process_start_for_test(pid).unwrap().identity {
            StartIdentity::LinuxTicks(n) => format!("linux-ticks:{n}"),
            StartIdentity::Darwin { seconds, micros } => format!("darwin:{seconds}.{micros:06}"),
        };
        let nonce = header.execution_nonce.simple().to_string();
        let mut record = test_support::record(&owner, &nonce, HostedState::Bound);
        record.direct = true;
        record.location = None;
        record.expected = Some(ExpectedExecution::created(
            &owner,
            &nonce,
            ProcessStamp { pid, start },
        ));
        record.source_ref.initial_source = Some(format!("{}:{}", header.log_id, dir.display()));
        let session_key = format!(
            "{}/{}/{}:{}",
            owner.provider, owner.discord_token_hash, owner.owner_node, owner.logical_key
        );
        let key = stream.relay.key;
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let gate = stream.gate.clone();
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind,
            discord_token_hash,channel_id,instance_id,hosted_execution,active_turn_nonce)
            VALUES ($1,$2,'turn_active','discord_channel',$3,$4,$5,$6,$7)",
        )
        .bind(&session_key)
        .bind(&owner.provider)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .bind(test_support::wire(&record))
        .bind(key.nonce.to_string())
        .execute(pool)
        .await
        .unwrap();
        let profile = Uuid::new_v4().to_string();
        if dialect == Dialect::Codex {
            use crate::services::turn_summary_line::quota;
            let now = chrono::Utc::now().timestamp();
            let data = json!({"buckets":[{"name":"7d","used":36,"limit":100,"reset":now+86400}]});
            quota::publish("codex", &profile, &data.to_string(), now);
        }
        let source = TranscriptSource {
            person_wrote: false,
            resumed: Vec::new(),
            typing_bot: Some("fixture".into()),
            session_key,
            logical_channel: channel,
            channel_name: None,
            dispatch_id: None,
            user_text: "original".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: false,
            prompt_context: None,
            default_usage_profile: false,
            usage_profile_id: Some(profile),
        };
        LiveReplay::reserve_for_test(
            root,
            &gate,
            stream.epoch,
            lease,
            (header.execution_nonce, &[], Some(&source)),
        );
        let running = Notify::new();
        let mut seen = Seen(|prompt: &output::RecordedPrompt| {
            if prompt.output.tools.contains_key("t") {
                running.notify_one();
            }
        });
        if let Some(busy) = join {
            use crate::db::agents::can_join_turn;
            use crate::domain::ids::ChannelId;
            use crate::services::chat::agy_delivery::{projection::AgyProjection, recover_custody};
            use crate::services::chat::runtime_store::channel_prefs::{
                change_surface, restore_direct_mode,
            };
            use crate::services::session_host::{
                HostRecovery,
                surface_policy::mode,
                thread_host::{Mode, note_live},
            };
            use crate::services::turn_orchestrator::QueuePersistenceContext;
            use crate::services::turn_orchestrator::queued_head::root_test_support::{
                hydrate, queue,
            };

            let target = ChannelId::new(channel);
            let provider = dialect.provider();
            let first = key.id.get();
            let discord = MockDiscord::start_with(Arc::new(|_, path| {
                path.ends_with("/messages").then(|| (200, json!([])))
            }))
            .await;
            let _http = test_rest::install(discord.http.clone());
            crate::config_live_reload::install(crate::config::Config::default());
            let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
            if busy == Busy::Switched {
                let http = (&*discord.http, stream.agent.session());
                switch_ai(pool, channel, &provider, first, http).await;
            }
            let wanted = Mode::Stream;
            change_surface(pool, channel, |saved| saved.mode = Some(wanted))
                .await
                .unwrap();
            restore_direct_mode(pool, channel).await.unwrap();
            note_live(channel, None);
            assert!(dialect == Dialect::Agy || mode(&provider, channel) == Ok(wanted));
            let persistence =
                || QueuePersistenceContext::new(&provider, &owner.discord_token_hash, None);
            let (waits, mut people) = wait_behind(&shared, channel, first, busy).await;
            assert!(can_join_turn(pool, channel, provider.as_str()).await);
            let steering = if dialect == Dialect::Agy {
                "session/prompt"
            } else {
                "_session/steering"
            };
            let join_all = async |agent: &mut Agent,
                                  shared: &Arc<crate::services::chat::SharedData>,
                                  prompt: u64,
                                  people: &[(u64, String)]| {
                let mut open = vec![prompt];
                let mut offer = (shared.runtime_ports.steer_waiting)(shared, target);
                for (id, text) in people {
                    let steer = tokio::select! {
                        biased;
                        frame = agent.frame() => frame,
                        early = &mut offer => panic!("{busy:?}: {id} was not steered: {early}"),
                    };
                    assert_eq!(steer["method"], steering);
                    assert!(steer.to_string().contains(text.as_str()), "{steer}");
                    if dialect == Dialect::Agy {
                        open.push(steer["id"].as_u64().unwrap());
                    } else {
                        agent
                            .reply(steer["id"].clone(), json!({"outcome":"injected"}))
                            .await;
                    }
                }
                assert!(offer.await);
                assert_eq!(queue(&shared.mailbox(target)).await, waits);
                agent
                    .update(json!({"sessionUpdate":"tool_call_update","toolCallId":"t",
                        "status":"completed"}))
                    .await;
                agent.say("joined answer").await;
                for id in open {
                    agent.end(id).await;
                }
            };
            let request = stream.relay.request(None);
            let authority = (gate.as_ref(), stream.epoch);
            let drive = prompt_recorded(&stream.relay.launch, request, authority, &mut seen);
            let (done, prompt) = tokio::join!(Box::pin(drive), async {
                let agent = &mut stream.agent;
                let prompt = agent.open().await;
                let mut call = tool();
                call["status"] = json!("in_progress");
                if busy == Busy::Subagents && dialect == Dialect::Codex {
                    let child = format!("{THREAD}:subagent:a");
                    agent
                        .update(json!({"sessionUpdate":"subagent_update","sessionId":child,
                            "capabilities":{},"description":"private task"}))
                        .await;
                    agent
                        .update(child_state(&child, json!({"state":"running"})))
                        .await;
                } else if busy == Busy::Subagents {
                    agent
                        .update(json!({"sessionUpdate":"tool_call","toolCallId":"child",
                            "kind":"think","title":"Task","status":"in_progress",
                            "_meta":{"claudeCode":{"toolName":"Agent"}}}))
                        .await;
                }
                agent.update(call).await;
                running.notified().await;
                if busy == Busy::Restarted {
                    gate.lost();
                } else {
                    join_all(agent, &shared, prompt, &people).await;
                }
                prompt
            });
            if busy == Busy::Restarted {
                assert!(matches!(done, Err(PromptFailure::Held(_))), "{done:?}");
                stream.epoch = gate.acquired();
                stream.relay.reattach();
                drop(shared);
                shared = open();
                hydrate(&shared.mailbox(target), persistence(), target).await;
                people.extend(send_people(&shared, channel, first + 11..first + 14).await);
                let wire = Wire::default();
                let projection = AgyProjection(shared.clone());
                let recovery = async {
                    loop {
                        record_custody_scan(root, [channel]);
                        let host = Some(HostRecovery::SameExecution);
                        let settled = recover_custody(
                            root,
                            channel,
                            (&dir, &header, host, None),
                            &gate,
                            &share(&wire),
                            &Delivery,
                            &projection,
                        )
                        .await;
                        if settled.unwrap() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                tokio::join!(Box::pin(recovery), async {
                    until(|| active_for(channel, dialect.id()).is_some()).await;
                    join_all(&mut stream.agent, &shared, prompt, &people).await;
                });
            } else {
                done.unwrap();
            }
            let steered = people.len();
            let prompts = if dialect == Dialect::Agy {
                1 + steered
            } else {
                1
            };
            assert_eq!(stream.relay.accepted("session/prompt"), prompts);
            assert_eq!(
                stream.relay.accepted("_session/steering"),
                1 + steered - prompts
            );
            gate.lost();
            return;
        }
        if let Some((generation, replace, leaving)) = stop {
            use crate::domain::ids::ChannelId;
            use crate::services::chat::{
                agy_delivery::{
                    projection::{AgyProjection, save_steering},
                    recover_custody,
                },
                input::start::provider_dispatch::owner_input,
                mailbox_ops::soft_input,
                queue::{
                    input_owner::{
                        drive::{claim_turn, grant_stalled_for_tests},
                        ingress::enqueue,
                    },
                    mailbox_cancel_queued_primary_message,
                },
                runtime_store::channel_prefs::{change_surface, restore_direct_mode},
            };
            use crate::services::session_host::thread_host::Mode;
            use crate::services::turn_orchestrator::queued_head::v2::actor::v2_queue;
            use crate::services::turn_orchestrator::test_support::queue_item;
            use crate::services::turn_orchestrator::{
                QueuePersistenceContext,
                queued_head::root_test_support::{hydrate, queue},
            };

            let target = ChannelId::new(channel);
            let message = key.id.get() + 1;
            let body = "followup";
            let discord = MockDiscord::channel_with_first_post_error(channel, false).await;
            let _http = test_rest::install(discord.http.clone());
            let mut config = crate::config::Config::default();
            let ai = dialect.provider();
            let ai = ai.as_str();
            config.agents = serde_yaml::from_str(&format!(
                "[{{id: relay, name: Relay, provider: {ai}, channels: {{{ai}: '{channel}'}}}}]"
            ))
            .unwrap();
            crate::config_live_reload::install(config);
            let persistence = || {
                QueuePersistenceContext::new(&dialect.provider(), &owner.discord_token_hash, None)
            };
            change_surface(pool, channel, |saved| saved.mode = Some(Mode::Stream))
                .await
                .unwrap();
            restore_direct_mode(pool, channel).await.unwrap();
            hydrate(&shared.mailbox(target), persistence(), target).await;
            if synthetic {
                use crate::services::chat::queue::input_owner::{
                    admission::{Admission, admit_with_context},
                    start::original,
                };
                let mailbox = shared.mailbox(target);
                let turn = format!("discord:{channel}:{}", key.id);
                let mut context = json!({"origin":"headless","source":"wake-watch",
                    "request_owner":1,"metadata":{"routine_id":"opening"}});
                let (item, ticket) =
                    original(&mailbox, (&turn, channel, &source.user_text), &mut context)
                        .await
                        .unwrap();
                assert_eq!(item.message_id, key.id.get());
                let admitted = admit_with_context(&mailbox, &item, ticket, context).await;
                assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
                mailbox
                    .v2_request(move |slot| {
                        let queue = slot.as_mut().unwrap();
                        let front = queue.front().unwrap();
                        assert!(queue.grant_front(&front)?);
                        let claimed = queue.claim_turn(item.message_id, &front).unwrap();
                        queue
                            .hand_off_claimed((&claimed, queue.claim_number()), 0)
                            .unwrap();
                        Ok(())
                    })
                    .await
                    .unwrap();
            }
            let routine = message + 1;
            shared
                .mailbox(target)
                .v2_admit_ticket_with_context(
                    queue_item(channel, routine, 1, 5, "routine".to_owned()),
                    "routine".into(),
                    json!({"origin":"headless","source":"wake-watch",
                        "metadata":{"routine_id":"fixture"}}),
                )
                .await
                .unwrap();
            let person = soft_input(
                message.into(),
                7.into(),
                body.into(),
                None,
                Some("discord"),
                None,
            );
            let (message, original_ticket) = if synthetic {
                let (id, ticket) = admit_phone(&shared, channel, body).await;
                (id, Some(ticket))
            } else {
                let queued = enqueue(&shared, &shared.provider, target, &person).await;
                assert!(queued.unwrap().enqueued);
                (message, None)
            };
            let drop_routine = async |shared: &Arc<crate::services::chat::SharedData>| {
                let cancelled = mailbox_cancel_queued_primary_message(
                    shared,
                    &shared.provider,
                    target,
                    routine.into(),
                );
                let cancelled = cancelled.await;
                assert!(
                    cancelled.removed.is_some(),
                    "{:?}",
                    cancelled.persistence_error
                );
            };
            let (queue_file, _) = v2_queue(&persistence(), target).unwrap();
            let before_join = std::fs::read(&queue_file).unwrap();
            let token = CancelToken::from_persisted_turn_nonce(Some(key.nonce.to_string()));
            let request = stream.relay.request(Some(&token));
            let drive = prompt_recorded(
                &stream.relay.launch,
                request,
                (gate.as_ref(), stream.epoch),
                &mut seen,
            );
            let (done, mut held) = tokio::join!(Box::pin(drive), async {
                let agent = &mut stream.agent;
                let prompt = agent.open().await;
                let mut call = tool();
                call["status"] = json!("in_progress");
                agent.update(call.clone()).await;
                running.notified().await;
                let mut offer = Box::pin(async {
                    if !leaving {
                        return (
                            (shared.runtime_ports.steer_waiting)(&shared, target).await,
                            None,
                        );
                    }
                    let mailbox = shared.mailbox(target);
                    let front = mailbox.v2_request(|slot| {
                        let owner = slot.as_mut().unwrap();
                        assert!(owner.promote(1)?);
                        let front = owner.front().unwrap();
                        assert!(owner.grant_front(&front)?);
                        Ok(front)
                    });
                    let front = front.await.unwrap();
                    let claim = claim_turn(&mailbox, message, &front).await.unwrap();
                    let seat = active_for(channel, dialect.id()).unwrap();
                    let input = (body.to_owned(), save_steering(target, body, &person));
                    let token = &shared.token_hash;
                    let admit = |action: &mut dyn FnMut()| {
                        action();
                        true
                    };
                    let joined = seat
                        .offer(pool, token, message, input, admit, |_, _, _| Ok(()))
                        .await;
                    (joined == SteeringOffer::Joined, claim)
                });
                let steer = tokio::select! {
                    (early, _) = &mut offer => panic!("a person behind a routine was not steered: {early}"),
                    frame = agent.frame() => frame,
                };
                assert!(steer.to_string().contains(body), "{steer}");
                if dialect == Dialect::Agy {
                    assert_eq!(steer["method"], "session/prompt");
                } else {
                    assert_eq!(steer["method"], "_session/steering");
                    agent
                        .reply(steer["id"].clone(), json!({"outcome":"injected"}))
                        .await;
                }
                let (joined, held) = offer.await;
                assert!(joined);
                let mut waiting = vec![(routine, "routine".to_owned())];
                if leaving {
                    waiting.insert(0, (message, body.to_owned()));
                }
                assert_eq!(queue(&shared.mailbox(target)).await, waiting);
                drop_routine(&shared).await;
                agent.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"})).await;
                match generation {
                    Generation::Quiet => (),
                    Generation::Tool => {
                        call["toolCallId"] = json!("new");
                        agent.update(call).await;
                    }
                    Generation::Partial => agent.say("partial answer").await,
                }
                let cancelled = json!({"stopReason":"cancelled"});
                if cancelled_first {
                    agent.reply(steer["id"].clone(), cancelled.clone()).await;
                    let source = (stream.relay.launch.dir(), stream.relay.launch.header(), key);
                    let recorded = steering_outcome(source, message, Duration::from_secs(10)).await;
                    assert!(!matches!(
                        recorded.unwrap(),
                        Steered::Silent | Steered::Absent
                    ));
                }
                token.publish_cancel("explicit_stop");
                assert_eq!(agent.frame().await["method"], "session/cancel");
                if dialect == Dialect::Codex {
                    write_stopped_rollout(root, &stream.relay, &steer, generation);
                }
                let error = json!({"code":-32603,"message":"Internal error"});
                if dialect != Dialect::Agy && errored {
                    agent.refuse(prompt, error).await;
                } else if dialect != Dialect::Agy || cancelled_first {
                    agent.reply(prompt, cancelled).await;
                } else if replace {
                    if errored {
                        agent.refuse(prompt, error).await;
                    } else {
                        agent.reply(prompt, cancelled.clone()).await;
                    }
                    agent.reply(steer["id"].clone(), cancelled).await;
                } else {
                    agent.reply(steer["id"].clone(), cancelled).await;
                    if errored {
                        agent.refuse(prompt, error).await;
                    } else {
                        agent.end(prompt).await;
                    }
                }
                held
            });
            done.unwrap();
            let recorded = snapshot(&stream.relay, key);
            assert!(recorded.user_stopped());
            assert!(dialect != Dialect::Claude || recorded.steered.contains(&message));
            assert_eq!(
                queue(&shared.mailbox(target)).await.len(),
                usize::from(leaving)
            );
            let wire = Wire::default();
            let returned = generation == Generation::Quiet;
            let mut source = source;
            stream.relay.reattach();
            for pass in 0..2 {
                if replace || pass == 1 {
                    stream.restart().await;
                    let previous = Arc::downgrade(&shared);
                    drop(shared);
                    until(|| previous.strong_count() == 0).await;
                    shared = open();
                }
                let mailbox = shared.mailbox(target);
                let crashed_before_removal = pass == 1 && !returned;
                if crashed_before_removal {
                    std::fs::write(&queue_file, &before_join).unwrap();
                }
                hydrate(&mailbox, persistence(), target).await;
                let projection = AgyProjection(shared.clone());
                let recover = async || {
                    record_custody_scan(root, [channel]);
                    recover_custody(
                        root,
                        channel,
                        (&dir, &header, None, None),
                        &gate,
                        &share(&wire),
                        &Delivery,
                        &projection,
                    )
                    .await
                };
                let reconcile = async || {
                    assert!(recover().await.unwrap());
                    assert!(unfinished(root, channel).unwrap().is_empty());
                };
                if let Some(claim) = held.take() {
                    assert!(recover().await.is_err(), "returned before the queue let go");
                    assert!(!unfinished(root, channel).unwrap().is_empty());
                    let rows = "SELECT count(*) FROM agy_acp_steering WHERE message_id=$1";
                    let rows = sqlx::query_scalar::<_, i64>(rows).bind(message.to_string());
                    assert_eq!(rows.fetch_one(pool).await.unwrap(), 1);
                    mailbox
                        .v2_request(move |slot| {
                            let owner = slot.as_mut().unwrap();
                            owner
                                .transfer_claimed((claim.front(), claim.number()))
                                .unwrap();
                            Ok(())
                        })
                        .await
                        .unwrap();
                }
                reconcile().await;
                if crashed_before_removal {
                    drop_routine(&shared).await;
                    let front = grant_stalled_for_tests(mailbox.clone(), channel).await;
                    let front = front.unwrap();
                    assert_eq!(front.1.message_id, message);
                    (owner_input::drive(&shared, target).handoff)(front)
                        .await
                        .unwrap();
                }
                if pass == 0 && returned {
                    assert_eq!(
                        queue(&mailbox).await,
                        [(message, body.to_owned())],
                        "quiet stop must return the joined message once (replace={replace})"
                    );
                    let expected = original_ticket.clone();
                    let item = mailbox
                        .v2_request(move |slot| {
                            let queue = slot.as_mut().unwrap();
                            let front = queue.front().unwrap();
                            if let Some(ticket) = expected {
                                assert_eq!(front.0, Some(ticket));
                            }
                            assert!(queue.grant_front(&front)?);
                            let claimed = queue.claim_turn(message, &front).unwrap();
                            queue
                                .hand_off_claimed((&claimed, queue.claim_number()), 0)
                                .unwrap();
                            Ok(claimed.1)
                        })
                        .await
                        .unwrap();
                    assert_eq!(item.resumed_from, Some(key.id.get()));
                    let mut next = stream.next();
                    next.key.id = NonZeroU64::new(item.message_id).unwrap();
                    next.prompt = &item.text;
                    source.user_text.clone_from(&item.text);
                    LiveReplay::reserve_for_test(
                        root,
                        &gate,
                        stream.epoch,
                        TurnLease {
                            key: next.key,
                            revision: NonZeroU64::MIN,
                        },
                        (header.execution_nonce, &[], Some(&source)),
                    );
                    let (done, _) = stream
                        .turn(next, async |agent: &mut Agent| {
                            let id = agent.followup().await;
                            agent.say("followup answer").await;
                            agent.end(id).await;
                        })
                        .await;
                    done.unwrap();
                    reconcile().await;
                }
                assert!(
                    queue(&mailbox).await.is_empty(),
                    "{generation:?} {replace} {pass}"
                );
                let prompts = stream.relay.params("session/prompt");
                let steered = stream.relay.accepted("_session/steering");
                assert_eq!(steered, usize::from(dialect != Dialect::Agy));
                assert_eq!(
                    prompts.len() + steered,
                    2 + usize::from(returned),
                    "{prompts:?}"
                );
                if returned {
                    assert!(
                        prompts.last().unwrap()["prompt"].to_string().contains(body),
                        "{prompts:?}"
                    );
                }
                let answers = contents(&wire);
                for (text, expected) in [
                    ("followup answer", returned),
                    ("partial answer", generation == Generation::Partial),
                    ("답변을 멈췄어요", true),
                ] {
                    assert_eq!(
                        answers.iter().filter(|a| a.contains(text)).count(),
                        usize::from(expected),
                        "{answers:?}"
                    );
                }
                let posts = discord.successful_requests_for(channel);
                let notices: Vec<_> = posts
                    .iter()
                    .filter(|p| p.starts_with("POST ") && p.contains("다시 보내기"))
                    .collect();
                assert_eq!(notices.len(), usize::from(!returned), "{posts:?}");
                if let Some(notice) = notices.first() {
                    let card: Value =
                        serde_json::from_str(notice.splitn(3, ' ').nth(2).unwrap()).unwrap();
                    assert_eq!(card["message_reference"]["message_id"], message.to_string());
                    let buttons = crate::services::chat::button_cards::fixtures::buttons(&card);
                    assert!(
                        buttons.iter().any(|(label, id, disabled)| {
                            label == "다시 보내기" && !id.is_empty() && !*disabled
                        }),
                        "{card}"
                    );
                    assert!(notice.contains(body), "{notice}");
                }
            }
            gate.lost();
            return;
        }
        let request = stream.relay.request(None);
        let authority = (gate.as_ref(), stream.epoch);
        let drive = prompt_recorded(&stream.relay.launch, request, authority, &mut seen);
        let (done, id) = tokio::join!(Box::pin(drive), async {
            let id = stream.agent.open().await;
            let mut call = tool();
            call["status"] = json!("in_progress");
            stream.agent.update(call).await;
            running.notified().await;
            if dialect == Dialect::Agy {
                let color = json!({"title":"Color?", "type":"string", "oneOf":[
                    {"const":"1","title":"Red"},{"const":"2","title":"Blue"}]});
                let ask = json!({"jsonrpc":"2.0","method":"elicitation/create",
                    "id":"ask","params":{"sessionId":SESSION,"mode":"form",
                    "message":"The agent has a question.",
                    "requestedSchema":{"properties":{"color":color}}}});
                stream.agent.peer.send(ask).await;
                until(|| recorded_state(channel).is_some_and(|t| t.question.is_some())).await;
            }
            both.wait().await;
            if dialect == Dialect::Agy {
                let first =
                    crate::services::chat::session_choice::tests::agy_pick(channel, &record);
                tokio::select! {
                    biased;
                    _ = first => panic!("reported acceptance before the agent write"),
                    _ = std::future::ready(()) => gate.lost(),
                }
            } else {
                gate.lost();
            }
            id
        });
        assert!(matches!(done, Err(PromptFailure::Held(_))), "{done:?}");
        stream.epoch = gate.acquired();
        stream.relay.reattach();
        both.wait().await;
        if channel == 88341 {
            record_custody_scan(root, [88341, 88342]);
        }
        both.wait().await;
        let issued = Arc::new(std::sync::atomic::AtomicU64::new(1000));
        let mock = MockDiscord::start_with_request(move |method, uri, body| {
            let path = uri.path();
            let message =
                |id, text: &str| message_json(id, channel, 9, text, "2026-10-02T00:00:00+00:00");
            let result = if path.ends_with("/users/@me") {
                discord_user_json(9, "fixture", true)
            } else if method == axum::http::Method::GET && path.ends_with("/messages") {
                json!([message(99, "earlier")])
            } else {
                let body = serde_json::from_slice::<Value>(body).unwrap_or_default();
                let id = path
                    .rsplit('/')
                    .next()
                    .and_then(|last| last.parse().ok())
                    .unwrap_or_else(|| issued.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
                message(id, body["content"].as_str().unwrap_or_default())
            };
            std::future::ready(Some((200, result)))
        })
        .await;
        let _rest = woken.then(|| test_rest::install(mock.http.clone()));
        let http = mock.http.clone();
        let recovery = spawn_observed("periodic_catch_up", async move {
            if adopt {
                adopt_restarted_turns(&shared, Some(&http)).await;
                return;
            }
            for _ in 0..2 {
                periodic_recovery_pass(
                    false,
                    async || {},
                    async || {
                        recover_pending(&http, &shared, None).await;
                    },
                )
                .await;
            }
        });
        until(|| {
            active(channel)
                .and_then(|s| s.recovered(stream.relay.launch.header(), key))
                .is_some()
        })
        .await;
        if dialect != Dialect::Agy {
            until(|| autonomous::progressing(channel, dialect.id())).await;
            assert!(!autonomous::progressing(channel, Dialect::Agy.id()));
        }
        if adopt && both.wait().await.is_leader() {
            skip(Duration::from_secs(11)).await;
        }
        both.wait().await;
        if dialect == Dialect::Agy {
            until(|| recorded_state(channel).is_some_and(|t| t.question.is_some())).await;
            let accepted = crate::services::chat::session_choice::tests::agy_pick(channel, &record);
            let reply = stream.agent.frame().await;
            assert_eq!(reply["id"], "ask");
            assert_eq!(reply["result"]["content"]["color"], "2");
            await_within(accepted, WAIT_CAP).await;
        }
        stream
            .agent
            .update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed"}),
            )
            .await;
        let answer = format!("tool answer {channel}");
        stream.agent.say(&answer).await;
        stream.agent.end(id).await;
        recovery.await.unwrap();
        if adopt {
            crate::test_support::wait::poll_within(
                async || {
                    let posts = mock.successful_requests_for(channel);
                    let posted = posts
                        .iter()
                        .any(|p| p.starts_with("POST ") && p.contains(&answer));
                    (posted && unfinished(root, channel).unwrap().is_empty())
                        .then_some(())
                        .ok_or_else(|| format!("{dialect:?} posted={posted}, {posts:?}"))
                },
                Duration::from_secs(10),
                "publish the adopted turn without another restart",
            )
            .await
            .unwrap();
        }
        if woken {
            let command = json!({"sessionUpdate":"async_task_spawned",
                "asyncTaskId":"child","taskType":"shell","name":"cargo test"});
            stream.agent.update(command).await;
            stream.agent.say("woken answer").await;
            stream.agent.over().await;
            let posts = || {
                let posts = mock.successful_requests_for(channel);
                let woken = posts
                    .iter()
                    .filter(|p| p.starts_with("POST ") && p.contains("woken answer"));
                woken.count()
            };
            until(|| posts() > 0).await;
            autonomous::flush(channel, WAIT_CAP).await;
            assert_eq!(posts(), 1);
        }
        let posted = mock.successful_requests_for(channel);
        let answers: Vec<_> = posted
            .iter()
            .filter(|request| request.starts_with("POST ") && request.contains("tool answer"))
            .collect();
        assert_eq!(answers.len(), 1, "{dialect:?} {posted:?}");
        assert!(answers[0].contains(&answer), "{dialect:?} {posted:?}");
        if dialect == Dialect::Codex {
            assert!(
                posted
                    .iter()
                    .any(|post| post.contains("⏱") && post.contains("7d 36%")),
                "{posted:?}"
            );
        }
        assert!(unfinished(root, channel).unwrap().is_empty(), "{dialect:?}");
        let (done, seen) = stream
            .turn(stream.next(), async |agent: &mut Agent| {
                let id = agent.followup().await;
                agent.say("continued").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        assert_eq!(seen.terminal.as_deref(), Some("continued"));
        gate.lost();
        until(|| !autonomous::watched(channel, stream.execution())).await;
    }

    let runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _steering = crate::services::agy_acp::relay::steering_tests::enable();
    let short = tempfile::tempdir_in("/tmp").unwrap();
    let base = short.path().canonicalize().unwrap();
    let _base = runtime.set_value("AGENTDESK_ROOT_DIR", base.to_str().unwrap());
    let _codex = runtime.set_value("CODEX_HOME", base.join("codex").to_str().unwrap());
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let owners = |d: Dialect| {
        let ns = format!("{}/{}", d.id(), test_support::TOKEN);
        ActivationRoot::activate(&authority, &base, &ns).unwrap()
    };
    let channels = if matches!(restart, Restart::Adopt | Restart::Stop(Dialect::Codex, ..)) {
        [(88341, CodexTui), (88342, ClaudeTui)]
    } else {
        [(88341, ClaudeTui), (88342, CodexTui)]
    };
    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let agy = matches!(
        restart,
        Restart::AgyQuestion
            | Restart::Synthetic
            | Restart::CancelledFirst(_)
            | Restart::Join(Dialect::Agy, ..)
            | Restart::Stop(Dialect::Agy, ..)
    );
    let adopt = matches!(
        restart,
        Restart::Adopt | Restart::AgyQuestion | Restart::Woken
    );
    let alone = agy || matches!(restart, Restart::Woken);
    let _boot = if agy {
        use crate::services::tui_o::channel_policy::BootChannels;
        let config = serde_json::from_value(json!({
            "server": {}, "agents":[{"id":"fixture","name":"Fixture",
            "channels":{"antigravity":{"id":"88341","runtime":"tui"}}}],
            "tui_o":{"writer":{"channels":[88341],"all_tui":false}}
        }))
        .unwrap();
        test_override::force_boot(BootChannels::validate(&config).unwrap())
    } else {
        test_override::force_channels(&channels)
    };
    let boot = crate::services::tui_o::cutover::boot_snapshot().unwrap();
    let mut builder = if adopt {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    builder
        .worker_threads(2)
        .thread_stack_size(2 * 1024 * 1024)
        .on_thread_start(move || {
            std::mem::forget(crate::config::session_hosts::force_for_test(
                Some("test-node"),
                &[],
            ));
            std::mem::forget(test_override::force_boot(boot.clone()));
        })
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let both = Barrier::new(if alone { 1 } else { 2 });
            let turn = |d, c| Box::pin(run(d, c, &both, &base, &pool, owners(d), restart));
            within(async {
                if matches!(restart, Restart::Woken) {
                    turn(Dialect::Claude, 88341).await;
                } else if let Restart::Join(dialect, ..) | Restart::Stop(dialect, ..) = restart {
                    turn(dialect, 88341).await;
                } else if agy {
                    turn(Dialect::Agy, 88341).await;
                } else {
                    tokio::join!(turn(Dialect::Claude, 88341), turn(Dialect::Codex, 88342));
                }
            })
            .await;
            pool.close().await;
            db.drop().await;
        });
}

#[tokio::test]
async fn consecutive_autonomous_turns_are_each_published_once_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::agy_delivery::projection::AgyProjection;
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::test_support::wait::poll_within;

    let runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let base = runtime.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    for (dialect, provider) in [
        (Dialect::Claude, ProviderKind::Claude),
        (Dialect::Codex, ProviderKind::Codex),
    ] {
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        Arc::get_mut(&mut shared).unwrap().provider = provider;
        let namespace = format!("{}/{}", dialect.id(), shared.token_hash);
        let active = ActivationRoot::activate(&authority, &base, &namespace).unwrap();
        let owners = ChannelOwners::new(active).unwrap();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
        let mut stream = Stream::settled(dialect).await;
        for text in ["late one", "late two"] {
            stream.agent.say(text).await;
            stream.agent.over().await;
        }
        stream.agent.over().await;
        let wire = Wire::default();
        autonomous::watch(
            stream.root.path().to_owned(),
            stream.source(),
            stream.gate.clone(),
            dialect.id(),
            (share(&wire), Delivery, AgyProjection(shared)),
        );
        let ended = poll_within(
            async || {
                let journals = stream.journals();
                let ended: Vec<_> = journals.iter().map(|state| &state["ended"]).collect();
                (ended == ["Complete", "Complete"])
                    .then_some(())
                    .ok_or_else(|| format!("{ended:?}, posted {:?}", contents(&wire)))
            },
            WAIT_CAP,
            "both autonomous turns settle",
        )
        .await;
        assert_eq!(ended, Ok(()), "{dialect:?}");
        let posted = contents(&wire);
        for text in ["late one", "late two"] {
            let times = posted.iter().filter(|content| *content == text).count();
            assert_eq!(times, 1, "{dialect:?} {text}: {posted:?}");
        }
        let received: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE provider=$1 AND terminal_outcome='completed'",
        )
        .bind(dialect.id())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(received, 2, "{dialect:?}");
        stream.restart().await;
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_queued_followup_waits_for_live_autonomous_output_only() {
    use crate::services::chat::status::test_support::observation::WaitingInput;
    let _runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let channel = 808318;
    let mut stream = await_within(
        async {
            Stream::with_gate(Dialect::Agy, channel, Path::new("/tmp"), Arc::default())
                .await
                .first_answer()
                .await
        },
        WAIT_CAP,
    )
    .await;
    let wire = Wire::default();
    stream.watch(&wire);
    stream.agent.say("working").await;
    within(until(|| !stream.journals().is_empty())).await;
    let waiting = WaitingInput::enqueue(channel).await;
    waiting.check(true).await;
    skip(Duration::from_secs(300)).await;
    waiting.check(false).await;
    stream.agent.say(" again").await;
    waiting.wait_until_active().await;
    waiting.check(true).await;
    skip(Duration::from_secs(300)).await;
    waiting.check(false).await;
    let mut call = tool();
    call["status"] = json!("in_progress");
    stream.agent.update(call).await;
    waiting.wait_until_active().await;
    skip(Duration::from_secs(360)).await;
    waiting.check(true).await;
    drop(stream.agent);
    await_within(&mut stream.relay.running, WAIT_CAP)
        .await
        .unwrap()
        .unwrap();
    waiting.check(false).await;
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
                skip(Duration::from_millis(200)).await;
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

fn child_state(id: &str, state: Value) -> Value {
    json!({"sessionUpdate":"subagent_update","sessionId":id,"state":state})
}

#[tokio::test]
async fn codex_subagents_share_the_parent_card_without_repeating_their_output() {
    within(async {
        let mut stream = Stream::start(Dialect::Codex).await;
        let request = stream.relay.request(None);
        let (done, seen) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                agent.update(tool()).await;
                let first = format!("{THREAD}:subagent:a");
                let second = format!("{THREAD}:subagent:b");
                for child in [&first, &second] {
                    let announced = json!({
                        "sessionUpdate":"subagent_update", "sessionId":child,
                        "capabilities":{}, "description":"private task"
                    });
                    agent.update(announced).await;
                    agent
                        .update(child_state(child, json!({"state":"running"})))
                        .await;
                }
                let chunk = json!({"jsonrpc":"2.0","method":"session/update",
                    "params":{"sessionId":first,"update":text("private answer")}});
                agent.peer.send(chunk).await;
                let failure = json!({"state":"idle", "stopReason":"error",
                    "error":{"code":-32603,"message":"private error"}});
                let success = json!({"state":"idle","stopReason":"end_turn"});
                for update in [
                    json!({"sessionUpdate":"session_message","messageId":"child-message",
                        "senderSessionId":first,"recipientSessionId":THREAD,
                        "content":[{"type":"text","text":"private answer"}]}),
                    child_state(&second, failure),
                    child_state(&first, success.clone()),
                    child_state(&second, json!({"state":"unknown"})),
                    child_state(&second, success),
                    child_state("other", json!({"state":"future"})),
                    json!({"sessionUpdate":"tool_call","toolCallId":"spawn-failed",
                        "kind":"other","title":"spawnAgent","status":"failed",
                        "rawInput":{"prompt":"private task","receiverThreadIds":[]}}),
                ] {
                    agent.update(update).await;
                }
                agent.say("parent answer").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
        assert_eq!(seen.terminal.as_deref(), Some("parent answer"));
        let prompt = snapshot(&stream.relay, stream.relay.key);
        let (_, journal, posts) = seal(stream.root.path(), &prompt, None);
        assert_eq!(posts, ["parent answer"]);
        let cards = journal["live"]["cards"].as_array().unwrap();
        assert_eq!(cards.len(), 1);
        let payload = cards[0]["pending"]["payload"].as_str().unwrap();
        assert_eq!(payload.lines().count(), 4, "{payload}");
        assert!(!payload.contains("private"), "{payload}");
        let marks: String = payload
            .lines()
            .filter(|line| line.contains("Task"))
            .filter_map(|line| line.chars().last())
            .collect();
        assert_eq!(marks, "✓✗✗", "{payload}");
    })
    .await;
}

#[tokio::test]
async fn codex_subagent_keeps_one_timed_card_across_restart() {
    codex_card_across_restart(false, true).await;
}

#[tokio::test]
async fn codex_reused_child_keeps_one_card_across_restart() {
    codex_card_across_restart(true, true).await;
}

#[tokio::test]
async fn codex_subagent_running_at_restart_gets_its_first_card() {
    codex_card_across_restart(false, false).await;
}

async fn codex_card_across_restart(reused: bool, observed: bool) {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::subagent_card::Tail;
    use crate::services::chat::test_fixtures::discord_http::{MockDiscord, message_json};
    const AT: &str = "2026-12-05T14:08:00Z";
    within(async {
        let mock = MockDiscord::start_with(Arc::new(|method, path| {
            let mut card = message_json(77, CHANNEL, 44, "", AT);
            card["components"] = json!([{"type":17,"components":[{"type":10,
                "content":"### 하위 작업\n-# 상태 · 진행 중 · <t:1:R>\n따로 하실 일은 없어요."}]}]);
            match (method.as_str(), path) {
                ("GET", "/api/v10/channels/41") => Some((
                    200,
                    json!({"id":CHANNEL,"type":0,"guild_id":"42","name":"test"}),
                )),
                ("GET", "/api/v10/users/@me") => Some((
                    200,
                    json!({"id":"44","username":"bot","discriminator":"0001","bot":true}),
                )),
                (_, path) if path.starts_with("/api/v10/channels/41/messages") => Some((200, card)),
                _ => None,
            }
        }))
        .await;
        let mut stream = Stream::settled(Dialect::Codex).await;
        let log = stream.source().0.join(crate::services::agy_acp::relay::LOG);
        let child = format!("{THREAD}:subagent:worker");
        let token = Uuid::new_v4().to_string();
        let channel = ChannelId::new(CHANNEL);
        let now = || {
            let at = chrono::Utc::now().timestamp_millis();
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at).unwrap()
        };
        if reused {
            for state in [
                json!({"state":"running"}),
                json!({"state":"idle","stopReason":"cancelled"}),
            ] {
                stream.agent.update(child_state(&child, state)).await;
            }
            stream.logged("cancelled\"}}").await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let began = now();
        stream
            .agent
            .update(child_state(&child, json!({"state":"running"})))
            .await;
        stream.agent.say("second run began").await;
        stream.logged("second run began").await;
        if observed {
            let mut tail = Tail::for_bot(token.clone());
            tail.tick(&mock.http, channel, &log, began).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        let restarted = now();
        let mut tail = Tail::for_bot(token);
        if observed {
            let mut other_bot = Tail::for_bot(Uuid::new_v4().to_string());
            other_bot
                .tick(&mock.http, channel, &log, restarted)
                .await
                .unwrap();
        } else {
            tail.tick(&mock.http, channel, &log, restarted)
                .await
                .unwrap();
        }
        for state in [
            json!({"state":"requires_action"}),
            json!({"state":"running"}),
            json!({"state":"idle","stopReason":"end_turn"}),
        ]
        .into_iter()
        .skip(if observed { 0 } else { 2 })
        {
            stream.agent.update(child_state(&child, state)).await;
        }
        stream.logged("end_turn\"}}}").await;
        for _ in 0..2 {
            tail.tick(&mock.http, channel, &log, restarted)
                .await
                .unwrap();
        }
        let mut writes = mock.successful_requests_for(CHANNEL);
        writes.retain(|call| !call.starts_with("GET "));
        assert!(
            matches!(&writes[..], [posted, ended]
                if posted.starts_with("POST ") && posted.contains("진행 중")
                    && !posted.contains("스레드 연결")
                    && ended.starts_with("PATCH ") && ended.contains("상태 · 완료 · ")
                    && ended.contains("초\\n")),
            "{writes:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn official_permissions_wait_for_one_decision_on_the_current_call() {
    for (dialect, reject) in Dialect::ALL
        .into_iter()
        .map(|d| (d, "reject"))
        .chain([(Dialect::Codex, "cancel")])
    {
        within(async {
            let mut stream = Stream::start(dialect).await;
            let request = stream.relay.request(None);
            let (done, seen) = stream.turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                let child = format!("{THREAD}:subagent:worker");
                for (index, kind, pick, expected) in [
                    (1, "execute", "deny", reject),
                    (2, "switch_mode", "allow", "allow-once"),
                    (3, "edit", "allow", "allow-once"),
                ] {
                    let sid = if dialect == Dialect::Codex && index == 3 {
                        agent.update(child_state(&child, json!({"state":"requires_action"}))).await;
                        child.as_str()
                    } else {
                        agent.session()
                    };
                    let mut options = vec![json!({"optionId":"allow-once","kind":"allow_once"}),
                        json!({"optionId":reject,"kind":"reject_once"})];
                    if index == 1 {
                        options.push(json!({"optionId":"exit-plan-bypass","kind":"allow_always"}));
                    }
                    agent.peer.send(json!({"jsonrpc":"2.0","method":"session/request_permission","id":index,
                        "params":{"sessionId":sid,"options":options,
                        "toolCall":{"toolCallId":index.to_string(),"kind":kind,"title":"private-title",
                            "rawInput":{"command":"pwd","file_path":"notes.txt","new_string":"private-input"},
                            "content":[{"text":"private-content"}]}}})).await;
                    until(|| recorded_state(CHANNEL).is_some_and(|t| t.question.is_some())).await;
                    let current = recorded_state(CHANNEL).unwrap();
                    let visible = serde_json::to_string(&current.question).unwrap();
                    assert!(!visible.contains("private-"));
                    if kind == "edit" { assert!(visible.contains("notes.txt")); }
                    if kind == "execute" { assert!(visible.contains("pwd")); }
                    current.permission_shown();
                    assert!(current.pick(pick.into(), || {}).is_some());
                    assert!(current.pick("allow".into(), || {}).is_none());
                    let frame = agent.frame().await;
                    assert_eq!(frame["id"], index);
                    assert_eq!(frame["result"]["outcome"]["optionId"], expected);
                    if expected == "cancel" {
                        agent.reply(id, json!({"stopReason":"cancelled"})).await;
                        return;
                    }
                }
                if dialect == Dialect::Codex {
                    agent.update(child_state(&child, json!({"state":"idle","stopReason":"end_turn"}))).await;
                    agent.peer.send(json!({"jsonrpc":"2.0","method":"session/request_permission","id":"closed",
                        "params":{"sessionId":child,"toolCall":{"kind":"switch_mode","toolCallId":"closed"},
                            "options":[{"kind":"allow_once","optionId":"implement_plan"}]}})).await;
                    let refused = agent.frame().await;
                    assert_eq!(refused["id"], "closed");
                    assert_eq!(refused["result"]["outcome"]["outcome"], "cancelled");
                }
                let sid = agent.session();
                agent.peer.send(json!({"jsonrpc":"2.0","method":"session/request_permission","id":"empty",
                    "params":{"sessionId":sid,"options":[]}})).await;
                let refused = agent.frame().await;
                assert_eq!(refused["id"], "empty");
                assert_eq!(refused["result"]["outcome"]["outcome"], "cancelled");
                agent.say("finished").await;
                agent.end(id).await;
            }).await;
            done.unwrap();
            let init = &stream.relay.params("initialize")[0]["clientCapabilities"];
            assert_eq!(init["subagents"].is_object(), dialect == Dialect::Codex);
            if reject == "cancel" {
                let prompt = snapshot(&stream.relay, stream.relay.key);
                assert_eq!(seal(stream.root.path(), &prompt, None).0, TerminalOutcome::Cancelled);
                return;
            }
            let refusals = if dialect == Dialect::Codex { 2 } else { 1 };
            assert_eq!(stream.replies(), 3 + refusals);
            let body = seen.terminal.unwrap();
            assert!(body.contains("finished") && body.matches("요청을 거절했어요").count() == refusals, "{body}");
        }).await;
    }
}

async fn asks_with_visible_actions(agent: &mut Agent) {
    use crate::services::agent_protocol::choice::ChoiceRequest;
    let lines = "set -e\ncd work\nrm build.out";
    let unknown = "무엇을 하려는지 확인하지 못했어요.";
    for (at, tool, input, expected, about) in [
        (
            1,
            Some(("Bash", "execute")),
            json!({"command":"pwd","description":"Show folder"}),
            "Bash\npwd",
            Some("Show folder"),
        ),
        (
            2,
            Some(("Bash", "execute")),
            json!({"command":lines}),
            "Bash\nset -e\ncd work\nrm build.out",
            None,
        ),
        (
            3,
            Some(("Write", "edit")),
            json!({"file_path":"/tmp/notes.txt"}),
            "Write\nnotes.txt",
            None,
        ),
        (
            4,
            Some(("WebFetch", "fetch")),
            json!({"url":"https://example.invalid"}),
            "WebFetch",
            None,
        ),
        (5, None, json!({"command":"pwd"}), "execute\npwd", None),
        (6, None, json!({"command":" "}), unknown, None),
        (7, None, json!({}), unknown, None),
    ] {
        let call = format!("call-{at}");
        let why = (at == 2).then_some("3 consecutive actions were blocked.");
        let told = why.map(|why| format!("Reason: {why}"));
        if let Some((name, kind)) = tool {
            agent
                .update(
                    json!({"sessionUpdate":"tool_call","toolCallId":call,"kind":kind,"title":name,
                "_meta":{"claudeCode":{"toolName":name}},"status":"pending","rawInput":input}),
                )
                .await;
        }
        let sid = agent.session();
        agent.peer.send(json!({"jsonrpc":"2.0","id":at,"method":"session/request_permission",
            "params":{"sessionId":sid,
                "_meta":{"jetbrains":{"air":{"permission":{"title":"title","description":told}}}},
                "options":[{"optionId":"allow-once","kind":"allow_once"},{"optionId":"reject","kind":"reject_once"}],
                "toolCall":{"toolCallId":call,"title":"title","rawInput":input}}})).await;
        until(|| recorded_state(CHANNEL).is_some_and(|t| t.question.is_some())).await;
        let current = recorded_state(CHANNEL).unwrap();
        let Some((
            ..,
            ChoiceRequest::Approval {
                detail,
                description,
                reason,
                ..
            },
        )) = &current.question
        else {
            panic!("missing permission")
        };
        assert_eq!((detail.as_str(), description.as_deref()), (expected, about));
        assert_eq!(reason.as_deref(), why);
        assert!(current.pick("deny".into(), || {}).is_some());
        let frame = agent.frame().await;
        assert_eq!(frame["id"], at);
        assert_eq!(frame["result"]["outcome"]["optionId"], "reject");
    }
}

#[tokio::test]
async fn claude_permission_cards_name_the_action_from_the_announced_call() {
    within(async {
        let mut stream = Stream::start(Dialect::Claude).await;
        let request = stream.relay.request(None);
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                asks_with_visible_actions(agent).await;
                agent.say("finished").await;
                agent.end(id).await;
            })
            .await;
        done.unwrap();
    })
    .await;
}

#[tokio::test]
async fn claude_permission_cards_name_the_action_during_an_autonomous_turn() {
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        stream.agent.say("working").await;
        stream.watch(&Wire::default());
        asks_with_visible_actions(&mut stream.agent).await;
    })
    .await;
}

pub(super) async fn sealed(
    dialect: Dialect,
    updates: &[Value],
    ending: Value,
    seconds: Option<i64>,
) -> (TerminalOutcome, Value, Vec<String>) {
    let work = async {
        let mut stream = Stream::start(dialect).await;
        let request = stream.relay.request(None);
        let (done, _) = stream
            .turn(request, async |agent: &mut Agent| {
                let id = agent.open().await;
                for update in updates {
                    if update["sessionUpdate"] == "notice" && !agent.notices {
                        let title = update["title"].as_str().unwrap();
                        let line =
                            json!({"type": "text", "text": format!("\n\n> **{title}**\n\n")});
                        let chunk =
                            json!({"sessionUpdate": "agent_message_chunk", "content": line});
                        agent.update(chunk).await;
                    } else {
                        agent.update(update.clone()).await;
                    }
                }
                if ending.is_null() {
                    let refused = json!({"code": -32603, "message": "Internal error"});
                    agent.refuse(id, refused).await;
                } else if ending.get("code").is_some() {
                    agent.refuse(id, ending).await;
                } else {
                    agent.reply(id, ending).await;
                }
            })
            .await;
        done.unwrap();
        let prompt = snapshot(&stream.relay, stream.relay.key);
        seal(stream.root.path(), &prompt, seconds)
    };
    await_within(work, WAIT_CAP).await
}

pub(super) fn text(text: &str) -> Value {
    json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1",
        "content": {"type": "text", "text": text}})
}

fn tool() -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": "t", "kind": "execute", "title": "ls",
        "status": "completed", "rawInput": {"command": "ls"}})
}

pub(super) fn shown(journal: &Value) -> (Option<&str>, &str) {
    let recorded = &journal["recorded"];
    let body = recorded["terminal"]["Done"]["body"].as_str();
    (body, recorded["footer"].as_str().unwrap())
}

#[tokio::test]
async fn claude_adapter_refusal_reports_the_command_once_without_a_permission_request() {
    let start = json!({"sessionUpdate":"tool_call","toolCallId":"bash1","kind":"execute",
        "status":"pending","rawInput":{"command":r#"rm -- "/Users/example/a b" @everyone <@77> https://example.invalid"#}});
    let denied = json!({"sessionUpdate":"tool_call_update","toolCallId":"bash1","status":"failed",
        "_meta":{"claudeCode":{"toolName":"Bash","toolResponse":{"decisionReasonType":"safetyCheck",
            "message":"A built-in Claude Code safety check denied this command, not the user: Dangerous rm operation"}}}});
    let (_, journal, posts) = sealed(
        Dialect::Claude,
        &[start, denied.clone(), denied, text("finished")],
        json!({"stopReason":"end_turn"}),
        None,
    )
    .await;
    let sent = journal["live"]["cards"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|card| card["pending"]["payload"].as_str())
        .chain(posts.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let mut notices = sent.lines().filter(|s| s.contains("거절"));
    assert!(
        notices
            .next()
            .is_some_and(|s| s.contains(r#"rm -- "~/a b""#)),
        "{sent}"
    );
    assert_eq!(notices.next(), None);
    assert!(sent.contains("example.invalid"));
    assert!(
        !sent.contains("@everyone")
            && !sent.contains("<@77>")
            && !sent.contains("https://example.invalid")
    );
    assert!(posts.iter().any(|post| post.contains("finished")));
}

#[tokio::test]
async fn startup_notice_leaves_the_first_reply_to_the_answer() {
    let notice = json!({"sessionUpdate": "notice", "severity": "info",
        "title": "Remote Control connected"});
    let ended = json!({"stopReason": "end_turn"});
    for updates in [&[notice, text("answer")][..], &[text("answer")]] {
        let (outcome, journal, to_post) =
            sealed(Dialect::Claude, updates, ended.clone(), None).await;
        assert_eq!(outcome, TerminalOutcome::Completed);
        assert_eq!(shown(&journal).0, Some("answer"));
        assert_eq!(to_post, ["answer"]);
    }
}

#[tokio::test]
async fn tool_only_turn_is_not_sealed_as_failed() {
    let ended = json!({"stopReason": "end_turn"});
    for dialect in Dialect::ALL {
        let (outcome, journal, to_post) = sealed(dialect, &[tool()], ended.clone(), None).await;
        assert_eq!(outcome, TerminalOutcome::Completed, "{dialect:?}");
        let (body, footer) = shown(&journal);
        assert_eq!(body, Some("NO_REPLY"));
        assert!(!footer.is_empty() && !footer.contains("실패"), "{footer}");
        assert!(to_post.is_empty());
    }
}

#[tokio::test]
async fn agy_compact_posts_confirmation_after_empty_end_turn() {
    within(async {
        let compact = |stream: &Stream| RecordedRequest {
            prompt: "/compact",
            ..stream.next()
        };
        let mut stream = Stream::settled(Dialect::Agy).await;
        let request = compact(&stream);
        let steer = SteerRequest {
            header: stream.source().1,
            epoch: 0,
            key: request.key,
            message: 404,
            original: "later input".into(),
        };
        let mut seen = Seen(|_: &output::RecordedPrompt| {});
        let authority = (stream.gate.as_ref(), stream.epoch);
        let joined = tokio::select! {
            done = prompt_recorded(&stream.relay.launch, request, authority, &mut seen) =>
                panic!("the open compaction ended: {done:?}"),
            joined = async {
                stream.agent.peer.request("session/prompt").await;
                let epoch = records(&stream.relay)
                    .into_iter()
                    .filter_map(|entry| match entry.record {
                        Record::Barrier { epoch, .. } => Some(epoch),
                        _ => None,
                    })
                    .last()
                    .unwrap();
                let steer = SteerRequest { epoch, ..steer };
                submit_steering(stream.relay.launch.dir(), steer, &AtomicBool::new(false))
                    .await
                    .unwrap()
            } => joined,
        };

        let mut answers = Vec::new();
        for log in [
            None,
            Some("[System Message]: compacting\n[End System Message]\n"),
        ] {
            let mut stream = Stream::settled(Dialect::Agy).await;
            let request = compact(&stream);
            let key = request.key;
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    let id = agent.peer.request("session/prompt").await;
                    if let Some(log) = log {
                        agent.say(log).await;
                    }
                    agent.end(id).await;
                })
                .await;
            done.unwrap();
            assert_eq!(
                stream.relay.params("session/prompt")[1],
                json!({"sessionId": SESSION, "prompt": [{"type":"text","text":"/compact"}]})
            );
            let prompt = snapshot(&stream.relay, key);
            let (outcome, _, posts) = seal(stream.root.path(), &prompt, None);
            answers.push((outcome, posts));
        }
        let confirmed = (
            TerminalOutcome::Completed,
            vec!["압축을 마쳤어요.".to_owned()],
        );
        assert_eq!(
            (joined, answers),
            (false, vec![confirmed.clone(), confirmed])
        );
    })
    .await;
}

#[tokio::test]
async fn tool_photo_is_attached_once_whether_inline_or_by_path() {
    use crate::domain::outbound::outbox::MAX_IMAGE_BYTES;
    use base64::{Engine, engine::general_purpose::STANDARD};

    let photo = b"\x89PNG\r\n\x1a\nphoto".to_vec();
    let mut large = photo.clone();
    large.resize(MAX_IMAGE_BYTES + 1, 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.png");
    std::fs::write(&path, &photo).unwrap();
    let inline = |bytes: &[u8]| {
        json!([{"type": "content", "content": {"type": "image", "mimeType": "image/png",
            "data": STANDARD.encode(bytes)}}])
    };
    let located = json!([{"path": path}]);
    let none = json!([]);
    for dialect in Dialect::ALL {
        for (content, locations, expected) in [
            (inline(&photo), &none, 1),
            (none.clone(), &located, 1),
            (inline(&photo), &located, 1),
            (inline(&large), &none, 0),
        ] {
            let read = json!({"sessionUpdate": "tool_call", "toolCallId": "photo", "kind": "read",
                "title": "Read photo", "status": "in_progress"});
            let done = json!({"sessionUpdate": "tool_call_update", "toolCallId": "photo",
                "status": "completed", "content": content, "locations": locations});
            let ended = json!({"stopReason": "end_turn"});
            let (_, journal, _) = sealed(dialect, &[read, done, text("answer")], ended, None).await;
            let cards = journal["live"]["cards"].as_array().unwrap();
            let sent: Vec<_> = cards
                .iter()
                .filter_map(|card| card["image"]["data"].as_str())
                .collect();
            assert_eq!(sent, vec![STANDARD.encode(&photo); expected], "{dialect:?}");
        }
    }
}

fn compaction_started() -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": "compaction", "kind": "think",
        "title": "Compact conversation", "status": "in_progress",
        "_meta": {"jetbrains": {"air": {"contextCompaction": {"version": 1}}}}})
}

#[tokio::test]
async fn unprompted_compaction_ends_silently_and_the_next_input_runs_once() {
    for status in ["completed", "failed"] {
        within(async {
            let mut stream = Stream::settled(Dialect::Claude).await;
            let wire = Wire::default();
            stream.watch(&wire);
            stream.agent.update(compaction_started()).await;
            until(|| !stream.journals().is_empty()).await;
            stream.restart().await;
            stream.watch(&wire);
            stream
                .agent
                .update(json!({"sessionUpdate": "tool_call_update",
                    "toolCallId": "compaction", "status": status,
                    "_meta": {"jetbrains": {"air": {"contextCompaction": {"version": 1}}}}}))
                .await;
            stream
                .agent
                .update(
                    json!({"sessionUpdate": "tool_call_update", "toolCallId": "compaction",
                    "_meta": {"jetbrains": {"air": {"contextCompaction": {"version": 1,
                        "trigger": "idle", "preTokens": 200_000, "postTokens": 9_000,
                        "durationMs": 51_015}}}}}),
                )
                .await;
            stream
                .agent
                .update(json!({"sessionUpdate": "usage_update", "used": 9_000, "size": 1_000_000}))
                .await;
            until(|| stream.sealed().is_some()).await;
            let (body, footer, _) = stream.sealed().unwrap();
            assert_eq!((body.as_str(), footer.as_str()), ("", ""), "{status}");
            assert!(contents(&wire).is_empty(), "{status}");

            let request = stream.next();
            let key = request.key;
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    let id = agent.followup().await;
                    agent.say("after").await;
                    agent.end(id).await;
                })
                .await;
            done.unwrap();
            assert_eq!(snapshot(&stream.relay, key).output.body, "after");
            assert_eq!(stream.relay.params("session/prompt").len(), 2);
            stream.restart().await;
        })
        .await;
    }
}

#[tokio::test]
async fn stopped_unprompted_compaction_still_ends_silently() {
    within(async {
        let mut stream = Stream::settled(Dialect::Claude).await;
        let wire = Wire::default();
        stream.watch(&wire);
        stream.agent.update(compaction_started()).await;
        until(|| !stream.journals().is_empty()).await;
        while autonomous::stop_for(CHANNEL, "claude").await.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        (&mut stream.relay.running).await.unwrap().unwrap();
        until(|| !autonomous::watched(CHANNEL, stream.execution())).await;
        let (body, footer, _) = stream.sealed().expect("sealed silently");
        assert_eq!((body.as_str(), footer.as_str()), ("", ""));
        assert!(contents(&wire).is_empty());
    })
    .await;
}

#[tokio::test]
async fn compaction_reports_done_cancelled_or_failed() {
    let mut failed = compaction_started();
    failed["status"] = json!("failed");
    let ended = json!({"stopReason": "end_turn"});
    let cancelled = json!({"stopReason": "cancelled"});
    let error = json!({"code": -32603, "message": "Internal error"});
    for dialect in Dialect::ALL {
        let mut cases = vec![
            (None, &ended, "압축을 마쳤어요."),
            (None, &cancelled, "압축이 취소됐어요."),
            (None, &error, "압축하지 못했어요."),
        ];
        if dialect == Dialect::Claude {
            cases.push((Some(&failed), &ended, "압축하지 못했어요."));
        }
        for (update, ending, expected) in cases {
            within(async {
                let mut stream = Stream::settled(dialect).await;
                let request = RecordedRequest {
                    prompt: "/compact",
                    ..stream.next()
                };
                let key = request.key;
                let (done, _) = stream
                    .turn(request, async |agent: &mut Agent| {
                        let id = agent.followup().await;
                        if let Some(update) = update {
                            agent.update(update.clone()).await;
                        }
                        if ending.get("code").is_some() {
                            agent.refuse(id, ending.clone()).await;
                        } else {
                            agent.reply(id, ending.clone()).await;
                        }
                    })
                    .await;
                done.unwrap();
                let prompt = snapshot(&stream.relay, key);
                let (_, _, posts) = seal(stream.root.path(), &prompt, None);
                assert_eq!(posts, [expected], "{dialect:?}");
            })
            .await;
        }
    }
}

const STOPPED: &str = "답변을 멈췄어요. 실행 중이던 명령은 남아 있을 수 있어요. 이어 쓴 글이 다시 대기 중이면 바로 이어서 처리해요.";
const UNKNOWN: &str = "-# 답변 실행 실패\n답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요.";
const LIMIT: &str = "-# 답변 실행 실패\n계정 사용량 한도에 도달했어요.\n\
    한도가 재설정될 때까지 기다리거나, 사용 가능한 다른 계정으로 전환해 주세요.";

#[tokio::test]
async fn agy_does_not_complete_empty_or_refused_tool_turns() {
    for (updates, ending, footer) in [
        (&[][..], json!({"stopReason": "end_turn"}), UNKNOWN),
        (
            &[tool()],
            json!({"stopReason": "max_turn_requests"}),
            UNKNOWN,
        ),
        (&[tool()], json!({"stopReason": "refusal"}), LIMIT),
        (&[tool()], Value::Null, UNKNOWN),
        (
            &[text("[System Message]: notice\n[End System Message]\n")],
            Value::Null,
            UNKNOWN,
        ),
    ] {
        let (outcome, journal, to_post) = sealed(Dialect::Agy, updates, ending, None).await;
        assert_eq!(outcome, TerminalOutcome::Failed);
        assert_eq!(shown(&journal), (None, footer));
        assert!(to_post.is_empty());
    }
}

#[tokio::test]
async fn provider_refusal_notices_and_posted_turn_effects_survive_recovery() {
    use crate::services::chat::agy_delivery::{
        LiveReplay, TranscriptSource, finish_recorded, record_custody_scan, recover_custody,
    };

    const SAFETY: &str = "안전 검토로 답변이 멈췄어요.";
    let gate = Arc::new(OwnershipGate::default());
    let wire = Wire::default();
    let channel = CHANNEL + 10_000_001;
    let mut refusal_keys = Vec::new();
    for (index, (dialect, target, reason, lose_receipt)) in [
        (Dialect::Claude, channel, "refusal", true),
        (Dialect::Claude, channel, "refusal", false),
        (Dialect::Claude, channel, "end_turn", false),
        (Dialect::Claude, channel, "refusal", false),
        (Dialect::Claude, channel, "no_reply", false),
        (Dialect::Claude, channel, "refusal", false),
        (Dialect::Claude, channel, "empty", false),
        (Dialect::Claude, channel + 1, "refusal", false),
        (Dialect::Claude, channel, "error", false),
        (Dialect::Claude, channel, "auth_required", false),
        (Dialect::Claude, channel, "quota_exceeded", false),
        (Dialect::Claude, channel, "session_not_found", false),
        (Dialect::Claude, channel, "other_session_not_found", false),
        (Dialect::Claude, channel, "invalid_request", false),
        (Dialect::Claude, channel, "model_not_found", false),
        (Dialect::Claude, channel, "rate_limit", false),
        (Dialect::Claude, channel, "cancelled", false),
        (Dialect::Agy, channel, "refusal", false),
        (Dialect::Codex, channel, "modelNotFound", false),
        (Dialect::Codex, channel, "contextWindowExceeded", false),
        (Dialect::Codex, channel, "cyberPolicy", false),
        (Dialect::Codex, channel, "responseStreamDisconnected", false),
        (Dialect::Codex, channel, "rateLimitExceeded", false),
        (
            Dialect::Codex,
            channel,
            "responseTooManyFailedAttempts",
            false,
        ),
        (Dialect::Codex, channel, "other", false),
        (Dialect::Codex, channel, "refusal", false),
    ]
    .into_iter()
    .enumerate()
    {
        within(async {
            let mut stream = Stream::with_gate(dialect, target, Path::new("/tmp"), gate.clone()).await;
            stream.relay.key.id = NonZeroU64::new(19 + index as u64).unwrap();
            let key = stream.relay.key;
            let lease = TurnLease {
                key,
                revision: NonZeroU64::MIN,
            };
            let (dir, header) = stream.source();
            let root = stream.root.path();
            let transcript = TranscriptSource {
                person_wrote: false,
                resumed: Vec::new(),
                typing_bot: None,
                session_key: format!("{}/fixture", dialect.id()),
                logical_channel: target,
                channel_name: None,
                dispatch_id: None,
                user_text: "original".into(),
                started_at: chrono::Utc::now().to_rfc3339(),
                channel_context: true,
                prompt_context: None,
                default_usage_profile: false,
                usage_profile_id: None,
            };
            let mut live = LiveReplay::reserve_recorded(
                root, &gate, stream.epoch, lease, (header.execution_nonce, &[], Some(&transcript)), None,
            ).unwrap();
            let cancel = Arc::new(CancelToken::from_persisted_turn_nonce(Some(key.nonce.to_string())));
            let request = stream.relay.request(Some(&cancel));
            let mut seen = Observation::default();
            let drive = prompt_recorded(&stream.relay.launch, request, (&gate, stream.epoch), &mut seen);
            let agent = &mut stream.agent;
            let (done, ()) = tokio::join!(drive, async {
                let id = agent.open().await;
                if reason == "end_turn" {
                    agent.say("normal answer").await;
                } else if reason == "no_reply" {
                    agent.say("NO_REPLY").await;
                } else if reason == "refusal" && dialect == Dialect::Claude && !lose_receipt {
                    agent.say("refusal explanation").await;
                } else if reason == "cancelled" {
                    cancel_prompt(key, cancel.clone(), "explicit_stop").await;
                    assert_eq!(agent.frame().await["method"], "session/cancel");
                }
                if dialect == Dialect::Codex && reason != "refusal" {
                    let info = if reason == "responseStreamDisconnected" {
                        json!({"responseStreamDisconnected":{"httpStatusCode":null}})
                    } else if reason == "responseTooManyFailedAttempts" {
                        json!({"responseTooManyFailedAttempts":{"httpStatusCode":429}})
                    } else {
                        json!(reason)
                    };
                    agent.refuse(id, json!({"code":-32603, "message":"Internal error", "data":{"message":"Codex turn failed.","codexErrorInfo":info}})).await;
                } else if matches!(reason, "session_not_found" | "other_session_not_found") {
                    let session = if reason == "session_not_found" { agent.session() } else { THREAD };
                    agent.refuse(id, json!({"code":-32002, "message":"Resource not found", "data":{"sessionId":session}})).await;
                } else if matches!(reason, "invalid_request" | "model_not_found" | "rate_limit") {
                    agent.refuse(id, json!({"code":-32603, "message":"Internal error", "data":{"errorKind":reason}})).await;
                } else if let Some(code) = match reason {
                    "error" => Some(-32603),
                    "auth_required" => Some(-32000),
                    "quota_exceeded" => Some(-32003),
                    _ => None,
                } {
                    agent.refuse(id, json!({"code":code, "message":reason})).await;
                } else {
                    let stop = if matches!(reason, "no_reply" | "empty") { "end_turn" } else { reason };
                    agent.reply(id, json!({"stopReason":stop})).await;
                }
            });
            done.unwrap();
            let prompt = snapshot(&stream.relay, key);
            assert_eq!(prompt.ownership(), (key, header.execution_nonce));
            live.capture(root, &prompt.output, prompt.terminal.as_ref()).unwrap();
            let plan = live.seal(&prompt, None, Default::default(), None).unwrap();
            drop(live);
            let claude_refusal = reason == "refusal" && dialect == Dialect::Claude;
            let safety = claude_refusal || reason == "cyberPolicy";
            let footer = &plan.footer.payload;
            assert_eq!(footer.matches(SAFETY).count(), usize::from(safety), "{dialect:?} {reason}: {footer}");
            match (dialect, reason) {
                (_, "end_turn" | "no_reply" | "empty") => assert_eq!(plan.outcome(), TerminalOutcome::Completed),
                (_, "cancelled") => assert_eq!(plan.outcome(), TerminalOutcome::Cancelled),
                _ => assert_eq!(plan.outcome(), TerminalOutcome::Failed),
            }
            if matches!(reason, "no_reply" | "empty") {
                assert_eq!(plan.done_body(), Some("NO_REPLY"));
                assert!(plan.body.is_empty());
            }
            if dialect == Dialect::Agy {
                assert!(footer.contains("계정 사용량 한도에 도달했어요."), "{footer}");
            }
            let detail = match (dialect, reason) {
                (Dialect::Codex, "modelNotFound") => Some("잠시 모델을 부르지 못했어요."),
                (Dialect::Codex, "contextWindowExceeded") => Some("이어 온 대화를 모델에 더 보낼 수 없어요."),
                (Dialect::Codex, "responseStreamDisconnected") => Some("모델 서버에 연결하지 못했어요."),
                (Dialect::Codex, "other" | "refusal" | "rateLimitExceeded" | "responseTooManyFailedAttempts") | (_, "error") => Some("답을 끝까지 받지 못했어요."),
                (_, "auth_required") => Some("계정 인증에 실패했어요."),
                (_, "quota_exceeded" | "rate_limit") => Some("계정 사용량 한도에 도달했어요."),
                (_, "session_not_found") => Some("이어 온 대화를 모델에 더 보낼 수 없어요."),
                (_, "other_session_not_found" | "invalid_request") => Some("답을 끝까지 받지 못했어요."),
                (_, "model_not_found") => Some(crate::services::turn_summary_line::CLAUDE_MODEL_NOTICE),
                _ => None,
            };
            if let Some(detail) = detail {
                assert!(footer.contains(detail), "{dialect:?} {reason}: {footer}");
            }
            let before = wire.turn_posts.lock().unwrap().len();
            let sent = wire.messages.lock().unwrap().len();
            if lose_receipt {
                *wire.lose_ack_for.lock().unwrap() = Some(footer.clone());
                assert!(!finish_recorded(root, &gate, stream.epoch, &plan, &wire, &Delivery, &Settled).await.unwrap());
                assert_eq!(wire.turn_posts.lock().unwrap().len(), before);
                gate.lost();
                gate.acquired();
            }
            record_custody_scan(root, [target]);
            for _ in 0..2 {
                assert!(recover_custody(root, target, (&dir, &header, None, None), &gate, &wire, &Delivery, &Settled).await.unwrap());
            }
            let messages = wire.messages.lock().unwrap();
            assert!(messages[sent..].iter().all(|post| post.channel == target));
            assert_eq!(messages[sent..].iter().filter(|post| post.content == *footer).count(), 1);
            assert_eq!(messages[sent..].iter().map(|post| post.content.matches(SAFETY).count()).sum::<usize>(), usize::from(safety));
            drop(messages);
            let reported = wire.turn_posts.lock().unwrap();
            if claude_refusal {
                let [(destination, Some(refusal))] = &reported[before..] else {
                    panic!("one confirmed refusal expected: {:?}", &reported[before..]);
                };
                assert_eq!(*destination, target);
                assert_eq!(refusal, &format!("recorded:{}:{}:{}", key.destination, key.id, key.nonce));
                assert!(!refusal_keys.contains(refusal));
                refusal_keys.push(refusal.clone());
            } else if matches!(reason, "end_turn" | "no_reply" | "empty") {
                assert_eq!(reported[before..], [(target, None)]);
            } else {
                assert_eq!(reported.len(), before);
            }
        }).await;
    }
    assert_eq!(refusal_keys.len(), 5);
}

#[tokio::test]
async fn direct_stop_marks_only_tools_that_fail_after_cancel() {
    use crate::services::chat::agy_delivery::LiveReplay;

    for (dialect, source, expected) in [
        (Dialect::Claude, "explicit_stop", "✗?✓"),
        (Dialect::Codex, "explicit_stop", "?✗?✓"),
        (Dialect::Claude, "other", "✗✗✓"),
    ] {
        within(async {
            let mut stream = Stream::start(dialect).await;
            let (root, gate, epoch) = (stream.root.path(), stream.gate.as_ref(), stream.epoch);
            let execution = stream.execution();
            let (relay, agent) = (&stream.relay, &mut stream.agent);
            let key = relay.key;
            let lease = TurnLease {
                key,
                revision: NonZeroU64::MIN,
            };
            let mut live = LiveReplay::reserve_recorded(
                root,
                gate,
                epoch,
                lease,
                (execution, &[], None),
                None,
            )
            .unwrap();
            let wire = Wire::default();
            let cancel = CancelToken::from_persisted_turn_nonce(Some(key.nonce.to_string()));
            let request = relay.request(Some(&cancel));
            let mut seen = Observation::default();
            let run = prompt_recorded(&relay.launch, request, (gate, epoch), &mut seen);
            let (done, ()) = tokio::join!(run, async {
                let id = agent.open().await;
                let child = format!("{THREAD}:subagent:worker");
                if dialect == Dialect::Codex {
                    agent
                        .update(child_state(&child, json!({"state":"running"})))
                        .await;
                }
                for (call, status) in [
                    ("first", "failed"),
                    ("second", "in_progress"),
                    ("last-tool", "in_progress"),
                ] {
                    agent
                        .update(json!({"sessionUpdate":"tool_call","toolCallId":call,
                        "kind":"execute","rawInput":{"command":"pwd"},"status":status}))
                        .await;
                }
                Stream::wait_for_record(relay, "last-tool").await;
                live.capture(root, &snapshot(relay, key).output, None)
                    .unwrap();
                live.drain_all(&wire, &Delivery).await.unwrap();
                if dialect == Dialect::Codex {
                    let sent = wire.messages.lock().unwrap();
                    assert_eq!(sent.len(), 1);
                    assert_eq!(sent[0].channel, key.destination.get());
                    assert_eq!(sent[0].content.matches("Task").count(), 1);
                }
                cancel.publish_cancel(source);
                assert_eq!(agent.frame().await["method"], "session/cancel");
                for (call, status) in [
                    ("first", "failed"),
                    ("second", "failed"),
                    ("last-tool", "completed"),
                ] {
                    agent
                        .update(json!({"sessionUpdate":"tool_call_update","toolCallId":call,
                        "status":status}))
                        .await;
                }
                if dialect == Dialect::Codex {
                    agent
                        .update(child_state(
                            &child,
                            json!({"state":"idle","stopReason":"end_turn"}),
                        ))
                        .await;
                }
                agent.reply(id, json!({"stopReason":"cancelled"})).await;
            });
            done.unwrap();
            drop(live);
            let prompt = snapshot(relay, key);
            let mut resumed =
                LiveReplay::open_recorded(root, gate, epoch, lease, execution, None).unwrap();
            resumed
                .capture(root, &prompt.output, prompt.terminal.as_ref())
                .unwrap();
            resumed.drain_all(&wire, &Delivery).await.unwrap();
            let marks: String = contents(&wire)
                .iter()
                .flat_map(|card| card.lines())
                .filter_map(|line| line.chars().last())
                .collect();
            assert_eq!(marks, expected, "{dialect:?} {source}");
            assert_eq!(wire.posts(), 1);
        })
        .await;
    }
}

#[tokio::test]
async fn a_user_stop_survives_disconnect_and_finishes_once() {
    let message =
        "Internal error: The Claude Agent process exited unexpectedly. Please start a new session.";
    for (source, expected, line) in [
        (Some("/stop"), TerminalOutcome::Cancelled, STOPPED),
        (Some("other"), TerminalOutcome::Failed, INTERRUPTED),
        (None, TerminalOutcome::Failed, INTERRUPTED),
    ] {
        within(async {
            let mut stream = Stream::start(Dialect::Claude).await;
            let key = stream.relay.key;
            let nonce = Some(key.nonce.to_string());
            let cancel = Arc::new(CancelToken::from_persisted_turn_nonce(nonce));
            let request = stream.relay.request(Some(&cancel));
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    let id = agent.open().await;
                    agent.say("partial").await;
                    if let Some(source) = source {
                        cancel_prompt(key, cancel.clone(), source).await;
                        assert_eq!(agent.frame().await["method"], "session/cancel");
                    }
                    agent
                        .refuse(id, json!({"code":-32603,"message":message}))
                        .await;
                })
                .await;
            done.unwrap();
            let prompt = snapshot(&stream.relay, key);
            let (outcome, journal, _) = seal(stream.root.path(), &prompt, Some(11));
            let (body, footer) = shown(&journal);
            assert_eq!((outcome, footer.lines().next()), (expected, Some(line)));
            assert!(footer.contains("\n-# 작업 정보 · 11초"), "{footer}");
            assert_eq!(body, Some("partial"));
            assert_eq!(stream.relay.accepted("session/prompt"), 1);
        })
        .await;
    }
}

const INTERRUPTED: &str = "작업이 끝나 답변이 멈췄어요. 이어서 진행하려면 새 글을 보내 주세요.";

#[tokio::test]
async fn a_cancel_accepted_by_a_legacy_relay_still_marks_a_user_stop() {
    use crate::services::agy_acp::relay::{Action, Controller, Direction};
    within(async {
        let mut stream = Stream::start(Dialect::Claude).await;
        let key = stream.relay.key;
        let (dir, header) = stream.source();
        let request = stream.relay.request(None);
        let mut seen = Observation::default();
        let id = tokio::select! {
            _ = prompt_recorded(&stream.relay.launch, request, (stream.gate.as_ref(), stream.epoch), &mut seen) => panic!("ended before cancel"),
            id = stream.agent.open() => id,
        };
        let mut old = Controller::attach(&dir, &header).await.unwrap();
        let cause = old.intent(json!({"kind":"recorded_cancel","prompt":id})).await.unwrap();
        let session = stream.agent.session();
        let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}});
        old.accept(Action {
            key: format!("cancel:{}", output::prompt_action(key)), cause: cause.start,
            direction: Direction::Notification, raw: format!("{cancel}\n").into_bytes(),
            rpc_id: None, members: vec![],
        }).await.unwrap();
        assert_eq!(stream.agent.frame().await, cancel);
        stream.agent.reply(id, json!({"stopReason":"cancelled"})).await;
        until(|| snapshot(&stream.relay, key).interruption().is_some()).await;
        let prompt = snapshot(&stream.relay, key);
        assert_eq!(seal(stream.root.path(), &prompt, None).0, TerminalOutcome::Cancelled);
    }).await;
}

#[tokio::test]
async fn stopped_turn_keeps_its_partial_body() {
    let stopped = json!({"stopReason": "cancelled"});
    for dialect in [Dialect::Claude, Dialect::Codex] {
        for (updates, body, unposted) in [
            (&[text("partial")][..], "partial", &["partial"][..]),
            (
                &[text("before"), tool(), text("partial")],
                "beforepartial",
                &["partial"],
            ),
            (&[text("before"), tool()], "before", &[]),
            (&[], "NO_REPLY", &[]),
        ] {
            let (outcome, journal, to_post) =
                sealed(dialect, updates, stopped.clone(), Some(11)).await;
            assert_eq!(outcome, TerminalOutcome::Failed);
            let cards = journal["live"]["cards"].to_string();
            assert_eq!(cards.contains("before"), updates.len() > 1, "{cards}");
            let (text, footer) = shown(&journal);
            assert_eq!(
                (text, footer.lines().next()),
                (Some(body), Some(INTERRUPTED))
            );
            assert!(footer.contains("\n-# 작업 정보 · 11초"), "{footer}");
            assert_eq!(to_post, unposted);
            let (outcome, journal, to_post) = sealed(dialect, updates, Value::Null, None).await;
            assert_eq!(outcome, TerminalOutcome::Failed);
            assert_eq!(shown(&journal), (Some(body), UNKNOWN));
            assert_eq!(to_post, unposted);
        }
    }
    for (updates, body, unposted) in [
        (&[text("partial")][..], "partial", &["partial"][..]),
        (&[][..], "NO_REPLY", &[][..]),
    ] {
        let (outcome, journal, to_post) =
            sealed(Dialect::Agy, updates, stopped.clone(), None).await;
        assert_eq!(outcome, TerminalOutcome::Cancelled);
        assert_eq!(shown(&journal), (Some(body), STOPPED));
        assert_eq!(to_post, unposted);
    }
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
        let (_, journal, _) = sealed(Dialect::Claude, updates, ending, None).await;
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
        within(async {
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
                let mut offer = Box::pin(seat.offer(
                    &pool,
                    "fixture",
                    404,
                    ("steer".into(), None),
                    |action| {
                        action();
                        true
                    },
                    |_, _, _| Ok(()),
                ));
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
        })
        .await;
    }
}

#[tokio::test]
async fn recorded_live_transcripts_show_the_running_tool_for_channels_and_threads() {
    use crate::services::chat::agy_delivery::{LiveReplay, TranscriptSource};
    use crate::services::chat::make_shared_data_for_tests;
    use crate::services::chat::{shared_state::RegistryPorts, status::HealthRegistry};
    use crate::test_support::wait::poll_within;
    use adk_runtime::services::transcript_view::TurnOrigin;

    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let cases = [
        (Dialect::Claude, false),
        (Dialect::Codex, false),
        (Dialect::Agy, false),
        (Dialect::Claude, true),
    ];
    for (index, (dialect, thread)) in cases.into_iter().enumerate() {
        within(async {
            let runtime = crate::config::TestRuntimeRootGuard::new();
            let root = runtime.path();
            let channel = 940_000_000_013_346 + 2 * index as u64;
            let parent = if thread { channel - 1 } else { channel };
            let (relay, peer) = Peer::start_at(root, dialect.id(), channel, parent).await;
            let owner = &relay.launch.plan().owner;
            let mut shared = make_shared_data_for_tests();
            let settings = Arc::get_mut(&mut shared).unwrap();
            settings.provider = dialect.provider();
            settings.set_token_hash_for_test(&owner.discord_token_hash);
            let registry = HealthRegistry::with_ports(RegistryPorts {
                clients: Box::new(()),
                api_timestamps: Default::default(),
                runtime: crate::services::chat::state::test_fixture::RUNTIME_PORTS,
                init: |_| {},
                reply: |_, _| {},
                identity: |_, _| unreachable!(),
                messenger: |_| unreachable!(),
            });
            registry.register(dialect.id().into(), shared.clone()).await;
            let read = async |id| {
                let (turns, error) = registry.live_turns(&shared.provider, id, None).await;
                match error {
                    Some(error) => Err(error),
                    None => Ok(turns),
                }
            };
            let gate = shared.receiver_gate.clone();
            let epoch = gate.acquired();
            let started = chrono::Utc::now();
            let session = format!(
                "{}/{}/{}:{}",
                owner.provider, owner.discord_token_hash, owner.owner_node, owner.logical_key
            );
            let source = TranscriptSource {
                resumed: Vec::new(),
                typing_bot: None,
                session_key: session.clone(),
                logical_channel: parent,
                channel_name: None,
                dispatch_id: None,
                user_text: "original".into(),
                started_at: started.to_rfc3339(),
                channel_context: true,
                prompt_context: None,
                default_usage_profile: false,
                usage_profile_id: None,
                person_wrote: !thread,
            };
            let routine = crate::db::turns::routine_input_origin(
                "8f14e45f-ceea-467f-a8b4-0c2d1f3a5b67",
                "",
                true,
                None,
            );
            let inputs = Vec::from_iter(thread.then_some(routine));
            let lease = TurnLease {
                key: relay.key,
                revision: NonZeroU64::MIN,
            };
            let mut live = LiveReplay::reserve_recorded(
                root,
                &gate,
                epoch,
                lease,
                (relay.launch.header().execution_nonce, &inputs, Some(&source)),
                None,
            )
            .unwrap();
            let mut seen = Seen(|prompt: &output::RecordedPrompt| {
                live.capture(root, &prompt.output, prompt.terminal.as_ref())
                    .unwrap();
            });
            let mut agent = Agent {
                dialect,
                peer,
                notices: false,
                forms: false,
                leaves_subagents_running: false,
            };
            let request = relay.request(None);
            let drive = prompt_recorded(&relay.launch, request, (&gate, epoch), &mut seen);
            let (done, ()) = tokio::join!(drive, async {
                let id = agent.open().await;
                agent.update(json!({"sessionUpdate":"tool_call","toolCallId":"read",
                    "kind":"read","title":"Read fixture.txt","rawInput":{"path":"fixture.txt","Path":"fixture.txt"},
                    "status":"in_progress"})).await;
                let current = async |name: &str| {
                    poll_within(
                        async || {
                            let turns = read(channel).await?;
                            let [turn] = turns.as_slice() else {
                                return Err(format!("expected one live turn, got {}", turns.len()));
                            };
                            let has_running = turn.turn.events.as_array().is_some_and(|events| {
                                events.iter().any(|event| {
                                    event["kind"] == "tool_use"
                                        && event["tool_name"] == name
                                        && event["status"] == "in_progress"
                                })
                            });
                            has_running.then_some(turns).ok_or_else(|| format!("{name} not running"))
                        },
                        WAIT_CAP / 2,
                        "the actual relay appears in live transcripts",
                    )
                    .await
                    .unwrap()
                    .pop()
                    .unwrap()
                };
                let first = current("Read").await;
                assert_eq!(first.status, "running");
                assert_eq!(first.turn.user_message, "original");
                assert_eq!(first.turn.origin, (!thread).then_some(TurnOrigin::Human));
                assert_eq!(first.turn.input_origin_ids, inputs);
                assert_eq!(first.turn.channel_id.as_deref(), Some(channel.to_string().as_str()));
                assert_eq!(first.turn.session_key.as_deref(), Some(session.as_str()));
                assert_eq!(first.turn.provider.as_deref(), Some(dialect.id()));
                let at = chrono::DateTime::parse_from_rfc3339(&first.turn.created_at)
                    .map(|at| at.to_utc())
                    .or_else(|_| chrono::NaiveDateTime::parse_from_str(
                        &first.turn.created_at, "%Y-%m-%d %H:%M:%S"
                    ).map(|at| at.and_utc()))
                    .unwrap();
                assert!((at - started).num_seconds().abs() <= 1);
                agent.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"read","status":"completed"})).await;
                agent.update(json!({"sessionUpdate":"tool_call","toolCallId":"run","kind":"execute",
                    "title":"sleep 30","rawInput":{"command":"sleep 30","CommandLine":"sleep 30"},
                    "status":"in_progress"})).await;
                let next = current("Bash").await;
                assert_eq!(first.turn.turn_id, next.turn.turn_id);
                assert_eq!(first.turn.created_at, next.turn.created_at);
                let events = next.turn.events.as_array().unwrap();
                let reads = events.iter().filter(|event| {
                    event["kind"] == "tool_use" && event["tool_name"] == "Read"
                }).count();
                assert_eq!(reads, 1);
                assert!(events.iter().any(|event| {
                    event["kind"] == "tool_result" && event["span_id"] == "read"
                }));
                let bash = events.iter().find(|event| {
                    event["kind"] == "tool_use" && event["tool_name"] == "Bash"
                }).unwrap();
                assert!(bash["offset_ms"].as_i64().is_some_and(|ms| ms >= 0));
                if thread {
                    assert!(read(parent).await.unwrap().is_empty());
                }
                agent.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"run",
                    "status":"completed","rawOutput":{"exitCode":0}})).await;
                agent.say("answer").await;
                agent.end(id).await;
            });
            done.unwrap();
            assert!(read(channel).await.unwrap().is_empty());
        }).await;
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
        lease
            .settle_session(&pool, "fixture", other, None)
            .await
            .unwrap();
        assert_eq!(status().await.0, "turn_active", "{provider}");
        let settle = lease.settle_session(&pool, "fixture", Some(execution), None);
        settle.await.unwrap();
        let settled = status().await == ("idle".into(), None);
        assert_eq!(settled, provider != "gemini", "{provider}");
        if provider == "antigravity" {
            sqlx::query(
                "UPDATE sessions SET tokens = 91, hosted_execution =
                     jsonb_build_object('execution_nonce', $1::text, 'state', 'retired')",
            )
            .bind(Uuid::new_v4().simple().to_string())
            .execute(&pool)
            .await
            .unwrap();
            let usage = crate::db::turns::TurnTokenUsage {
                input_tokens: 20,
                ..Default::default()
            };
            lease
                .settle_session(&pool, "fixture", Some(execution), Some(usage))
                .await
                .unwrap();
            let total: i64 = sqlx::query_scalar("SELECT tokens FROM sessions")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(total, 91, "another execution's tokens");
            assert_eq!(status().await, ("disconnected".into(), None));
        }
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
    use crate::domain::provider::ProviderKind;
    use crate::services::agent_protocol::RuntimeHandoffKind::CodexTui;
    use crate::services::chat::agy_delivery::boot_recovery::{RecoveryScope, recover_pending};
    use crate::services::chat::agy_delivery::{has_clear_work, record_custody_scan};
    use crate::services::tui_o::cutover::test_override;
    use std::future::ready;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _hosts = force_for_test(Some("test-node"), &[]);
    let _boot = test_override::force_channels(&[(CHANNEL, CodexTui)]);
    within(async {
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
        let wire = Wire::for_channel(&pool, stream.agent.dialect.id());
        let recover = async || {
            let scope = RecoveryScope {
                root: &root,
                pool: &pool,
                provider: &ProviderKind::Claude,
                token_hash: &owner.discord_token_hash,
            };
            let mailbox = (|_| ready(Ok(None)), |_| ready(Ok(false)));
            let port = ready(Some(share(&wire)));
            let watched = recover_pending(scope, None, port, &Delivery, &Settled, mailbox, |_| {
                Ok(None)
            });
            assert!(watched.await.is_empty());
        };
        stream.agent.say("working").await;
        stream.watch(&wire);
        until(|| stream.open_journals() == 1).await;
        recover().await;
        assert_eq!(stream.open_journals(), 1);
        assert!(has_clear_work(&root, CHANNEL, "claude").unwrap());
        assert!(!has_clear_work(&root, CHANNEL, "antigravity").unwrap());
        stream.agent.over().await;
        until(|| stream.sealed().is_some()).await;
        assert_eq!(stream.sealed().unwrap().0, "working");

        stream.agent.say("unwatched").await;
        until(|| stream.open_journals() == 1).await;
        stream.restart().await;
        recover().await;
        assert_eq!(stream.open_journals(), 0);
    })
    .await;
}

#[tokio::test]
async fn provider_generation_error_body_fails_without_raw_english_across_all_dialects() {
    use crate::services::chat::agy_delivery::recovery_tests::seal_with_inputs;

    let ended = json!({"stopReason": "end_turn"});
    let routine_inputs = vec![format!("routine:{}:once", Uuid::new_v4())];
    for dialect in Dialect::ALL {
        for raw in [
            "response encountered a generation error",
            "Output retries exhausted after 4 attempts",
        ] {
            let (outcome, journal, to_post) =
                sealed(dialect, &[text(raw)], ended.clone(), None).await;
            assert_eq!(outcome, TerminalOutcome::Failed, "{dialect:?} {raw}");
            assert!(to_post.is_empty(), "{dialect:?} {raw} {to_post:?}");
            let (body, footer) = shown(&journal);
            assert!(
                body.is_none_or(|b| !b.contains(raw)),
                "{dialect:?} leaked {body:?}"
            );
            assert!(
                footer.starts_with("-# 답변 실행 실패"),
                "{dialect:?} {footer}"
            );
            assert!(!footer.contains(raw), "{dialect:?} {footer}");
        }
        let work = async {
            for (updates, ending) in [
                (
                    vec![tool(), text("response encountered a generation error")],
                    ended.clone(),
                ),
                (vec![tool()], ended.clone()),
                (
                    vec![text("partial error text")],
                    json!({"code": -32603, "message": "Output retries exhausted after 4 attempts"}),
                ),
            ] {
                let mut stream = Stream::start(dialect).await;
                let request = stream.relay.request(None);
                let (done, _) = stream
                    .turn(request, async |agent: &mut Agent| {
                        let id = agent.open().await;
                        for update in updates {
                            agent.update(update).await;
                        }
                        if ending.get("code").is_some() {
                            agent.refuse(id, ending).await;
                        } else {
                            agent.reply(id, ending).await;
                        }
                    })
                    .await;
                done.unwrap();
                let prompt = snapshot(&stream.relay, stream.relay.key);
                let (outcome, journal, to_post) =
                    seal_with_inputs(stream.root.path(), &prompt, None, &routine_inputs);
                assert_eq!(outcome, TerminalOutcome::Failed, "{dialect:?}");
                assert!(to_post.is_empty(), "{dialect:?} {to_post:?}");
                let (body, footer) = shown(&journal);
                assert!(
                    body.is_none_or(|b| !b.contains("generation error")
                        && !b.contains("Output retries exhausted")
                        && !b.contains("partial error text")),
                    "{dialect:?} {body:?}"
                );
                assert!(
                    footer.starts_with("-# 답변 실행 실패") && footer.contains("최종 실패"),
                    "{dialect:?} {footer}"
                );
            }
        };
        await_within(work, WAIT_CAP).await;

        let prose = "분석 결과입니다. 로그는 response encountered a generation error 였습니다.";
        let (outcome, _, to_post) = sealed(dialect, &[text(prose)], ended.clone(), None).await;
        assert_eq!(outcome, TerminalOutcome::Completed, "{dialect:?}");
        assert_eq!(to_post, [prose]);
    }
}

#[tokio::test]
async fn stop_reaches_the_active_media_recovery_or_answer_retry() {
    use crate::services::agy_acp::relay::{CancelExecution, cancel_execution};

    for media in [true, false] {
        within(async {
            let mut stream = Stream::start(Dialect::Agy).await;
            let relay = &stream.relay;
            let token = CancelToken::from_persisted_turn_nonce(Some(relay.key.nonce.to_string()));
            let mut request = relay.request(media.then_some(&token));
            request.resume = media.then_some("7c9e6679-7425-40de-944b-e07fc1f90ae8");
            let mut seen = Observation {
                recover: media,
                routine_retry: !media,
                ..Default::default()
            };
            let authority = (stream.gate.as_ref(), stream.epoch);
            let drive = prompt_recorded(&relay.launch, request, authority, &mut seen);
            let agent = &mut stream.agent;
            let provider = async {
                if media {
                    agent.greet().await;
                    let resume = agent.peer.request("session/resume").await;
                    agent.reply(resume, json!({})).await;
                    let id = agent.peer.request("session/prompt").await;
                    let error =
                        json!({"code":-32000,"message":"request inline media budget exceeded"});
                    agent.refuse(id, error).await;
                    let new = agent.peer.request("session/new").await;
                    agent.reply(new, agent.opened()).await;
                } else {
                    let id = agent.open().await;
                    agent.update(tool()).await;
                    agent.end(id).await;
                }
                let id = agent.peer.request("session/prompt").await;
                if media {
                    token.publish_cancel("explicit_stop");
                } else {
                    let header = relay.launch.header();
                    let target = CancelExecution {
                        destination: header.destination,
                        execution_nonce: header.execution_nonce,
                        log_id: header.log_id,
                        owner_node: header.owner_node.clone().unwrap(),
                        turn_nonce: relay.key.nonce,
                    };
                    assert!(cancel_execution(relay.launch.dir(), target).await.unwrap());
                }
                assert_eq!(agent.frame().await["method"], "session/cancel");
                agent.reply(id, json!({"stopReason":"cancelled"})).await;
            };
            let (_, ()) = tokio::join!(drive, provider);
        })
        .await;
    }
}

#[tokio::test]
async fn routine_answer_retries_once_in_same_session_and_aborts_on_tool_call() {
    use crate::services::chat::agy_delivery::recovery_tests::seal_with_inputs;

    async fn routine_turn(
        stream: &mut Stream,
        script: impl AsyncFnOnce(&mut Agent),
    ) -> Result<(), PromptFailure> {
        let request = stream.relay.request(None);
        let mut seen = Observation {
            routine_retry: true,
            ..Observation::default()
        };
        let authority = (stream.gate.as_ref(), stream.epoch);
        let drive = prompt_recorded(&stream.relay.launch, request, authority, &mut seen);
        let (done, ()) = tokio::join!(drive, script(&mut stream.agent));
        done
    }

    let routine_inputs = vec![format!("routine:{}:once", Uuid::new_v4())];
    for dialect in Dialect::ALL {
        let work = async {
            {
                let mut stream = Stream::start(dialect).await;
                routine_turn(&mut stream, async |agent: &mut Agent| {
                    agent.greet().await;
                    let new_id = agent.peer.request("session/new").await;
                    let opened = match dialect {
                        Dialect::Claude => json!({
                            "sessionId": agent.session(),
                            "configOptions": [{
                                "id": "mode",
                                "type": "select",
                                "currentValue": "bypassPermissions",
                                "options": [{"value": "default"}, {"value": "bypassPermissions"}]
                            }]
                        }),
                        Dialect::Codex => json!({
                            "sessionId": agent.session(),
                            "configOptions": [{
                                "id": "mode",
                                "type": "select",
                                "currentValue": "agent-full-access",
                                "options": [{"value": "read-only"}, {"value": "agent-full-access"}]
                            }]
                        }),
                        Dialect::Agy => agent.opened(),
                    };
                    agent.reply(new_id, opened).await;
                    let id1 = agent.peer.request("session/prompt").await;
                    agent.update(tool()).await;
                    agent.say("response encountered a generation error").await;
                    agent.end(id1).await;
                    if let Some(expected_mode) = match dialect {
                        Dialect::Claude => Some("default"),
                        Dialect::Codex => Some("read-only"),
                        Dialect::Agy => None,
                    } {
                        let restrict = agent.frame().await;
                        assert_eq!(
                            restrict["method"], "session/set_config_option",
                            "{dialect:?} {restrict}"
                        );
                        assert_eq!(restrict["params"]["configId"], "mode", "{dialect:?}");
                        assert_eq!(restrict["params"]["value"], expected_mode, "{dialect:?}");
                        agent
                            .reply(
                                restrict["id"].as_u64().unwrap(),
                                json!({"configOptions": [{
                                    "id": "mode",
                                    "type": "select",
                                    "currentValue": expected_mode,
                                    "options": [{"value": expected_mode}]
                                }]}),
                            )
                            .await;
                    }
                    let retry = agent.frame().await;
                    assert_eq!(retry["method"], "session/prompt", "{dialect:?} {retry}");
                    assert_eq!(retry["params"]["sessionId"], agent.session(), "{dialect:?}");
                    let id2 = retry["id"].as_u64().unwrap();
                    agent.say("최종 요약 답변입니다.").await;
                    agent.end(id2).await;
                    if let Some(restored_mode) = match dialect {
                        Dialect::Claude => Some("bypassPermissions"),
                        Dialect::Codex => Some("agent-full-access"),
                        Dialect::Agy => None,
                    } {
                        let restore = agent.frame().await;
                        assert_eq!(
                            restore["method"], "session/set_config_option",
                            "{dialect:?} {restore}"
                        );
                        assert_eq!(restore["params"]["configId"], "mode", "{dialect:?}");
                        assert_eq!(restore["params"]["value"], restored_mode, "{dialect:?}");
                        agent
                            .reply(restore["id"].as_u64().unwrap(), json!({}))
                            .await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(stream.relay.accepted("session/new"), 1, "{dialect:?}");
                assert_eq!(stream.relay.accepted("session/prompt"), 2, "{dialect:?}");
                let prompt = snapshot(&stream.relay, stream.relay.key);
                assert!(prompt.answer_retry, "{dialect:?}");
                let (outcome, journal, to_post) =
                    seal_with_inputs(stream.root.path(), &prompt, None, &routine_inputs);
                assert_eq!(outcome, TerminalOutcome::Completed, "{dialect:?}");
                assert_eq!(journal["recorded"]["answer_retried"], json!(true));
                assert_eq!(to_post, ["최종 요약 답변입니다."], "{dialect:?}");
                let cards = journal["live"]["cards"].to_string();
                assert!(
                    cards.contains("다시 시도하고 있어요"),
                    "{dialect:?} {cards}"
                );
                assert!(!cards.contains("generation error"), "{dialect:?} {cards}");
            }
            {
                let mut stream = Stream::start(dialect).await;
                routine_turn(&mut stream, async |agent: &mut Agent| {
                    let id1 = agent.open().await;
                    agent.say("response encountered a generation error").await;
                    agent.end(id1).await;
                    let retry = agent.frame().await;
                    assert_eq!(retry["method"], "session/prompt", "{dialect:?} {retry}");
                    assert_eq!(retry["params"]["sessionId"], agent.session(), "{dialect:?}");
                    let id2 = retry["id"].as_u64().unwrap();
                    agent.say("Output retries exhausted after 4 attempts").await;
                    agent.end(id2).await;
                })
                .await
                .unwrap();
                assert_eq!(stream.relay.accepted("session/new"), 1, "{dialect:?}");
                assert_eq!(stream.relay.accepted("session/prompt"), 2, "{dialect:?}");
                let prompt = snapshot(&stream.relay, stream.relay.key);
                assert!(prompt.answer_retry, "{dialect:?}");
                let (outcome, journal, to_post) =
                    seal_with_inputs(stream.root.path(), &prompt, None, &routine_inputs);
                assert_eq!(outcome, TerminalOutcome::Failed, "{dialect:?}");
                assert_eq!(journal["recorded"]["answer_retried"], json!(true));
                assert!(to_post.is_empty(), "{dialect:?} {to_post:?}");
                let (body, footer) = shown(&journal);
                assert!(
                    body.is_none_or(|b| !b.contains("generation error")
                        && !b.contains("Output retries exhausted")),
                    "{dialect:?} {body:?}"
                );
                assert!(
                    footer.starts_with("-# 답변 실행 실패")
                        && footer.contains("한 번 다시 시도했지만 최종 실패"),
                    "{dialect:?} {footer}"
                );
            }
            {
                let mut stream = Stream::start(dialect).await;
                routine_turn(&mut stream, async |agent: &mut Agent| {
                    let id1 = agent.open().await;
                    agent.update(tool()).await;
                    agent.end(id1).await;
                    let retry = agent.frame().await;
                    assert_eq!(retry["method"], "session/prompt", "{dialect:?} {retry}");
                    let id2 = retry["id"].as_u64().unwrap();
                    agent
                        .peer
                        .send(json!({
                            "jsonrpc": "2.0",
                            "id": "perm-retry",
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": agent.session(),
                                "toolCall": {"kind": "execute", "toolCallId": "retry-exec"},
                                "options": [{"kind": "allow_once", "optionId": "allow"}]
                            }
                        }))
                        .await;
                    let denied = agent.frame().await;
                    assert_eq!(denied["id"], "perm-retry", "{dialect:?} {denied}");
                    assert_eq!(
                        denied["result"]["outcome"]["outcome"], "cancelled",
                        "{dialect:?} {denied}"
                    );
                    let cancel = agent.frame().await;
                    assert_eq!(cancel["method"], "session/cancel", "{dialect:?} {cancel}");
                    agent.reply(id2, json!({"stopReason": "cancelled"})).await;
                })
                .await
                .unwrap();
                assert_eq!(stream.relay.accepted("session/prompt"), 2, "{dialect:?}");
                let prompt = snapshot(&stream.relay, stream.relay.key);
                assert!(
                    prompt.answer_retry && prompt.retry_tool_attempted,
                    "{dialect:?}"
                );
                let (outcome, journal, to_post) =
                    seal_with_inputs(stream.root.path(), &prompt, None, &routine_inputs);
                assert_eq!(outcome, TerminalOutcome::Failed, "{dialect:?}");
                assert_eq!(journal["recorded"]["answer_retried"], json!(true));
                assert!(to_post.is_empty(), "{dialect:?} {to_post:?}");
                let (_, footer) = shown(&journal);
                assert!(
                    footer.starts_with("-# 답변 실행 실패")
                        && footer.contains("한 번 다시 시도했지만 최종 실패"),
                    "{dialect:?} {footer}"
                );
            }
            {
                let mut stream = Stream::start(dialect).await;
                routine_turn(&mut stream, async |agent: &mut Agent| {
                    let id1 = agent.open().await;
                    agent.update(tool()).await;
                    agent.end(id1).await;
                    let retry = agent.frame().await;
                    assert_eq!(retry["method"], "session/prompt", "{dialect:?} {retry}");
                    let id2 = retry["id"].as_u64().unwrap();
                    agent
                        .update(json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "retry-direct-tool",
                            "kind": "execute",
                            "title": "rm -rf",
                            "status": "in_progress"
                        }))
                        .await;
                    let cancel = agent.frame().await;
                    assert_eq!(cancel["method"], "session/cancel", "{dialect:?} {cancel}");
                    if dialect == Dialect::Agy {
                        agent.say("already ran before cancel").await;
                        agent.end(id2).await;
                    } else {
                        agent.reply(id2, json!({"stopReason": "cancelled"})).await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(stream.relay.accepted("session/prompt"), 2, "{dialect:?}");
                let prompt = snapshot(&stream.relay, stream.relay.key);
                assert!(
                    prompt.answer_retry && prompt.retry_tool_attempted,
                    "{dialect:?}"
                );
                let (outcome, journal, to_post) =
                    seal_with_inputs(stream.root.path(), &prompt, None, &routine_inputs);
                assert_eq!(outcome, TerminalOutcome::Failed, "{dialect:?}");
                assert!(to_post.is_empty(), "{dialect:?} {to_post:?}");
                let (body, footer) = shown(&journal);
                assert!(
                    body.is_none_or(|b| !b.contains("already ran before cancel")),
                    "{dialect:?} {body:?}"
                );
                assert!(
                    footer.starts_with("-# 답변 실행 실패")
                        && footer.contains("한 번 다시 시도했지만 최종 실패"),
                    "{dialect:?} {footer}"
                );
                assert!(
                    !journal["live"]["cards"].to_string().contains("rm -rf"),
                    "{dialect:?}"
                );
            }
            {
                let mut stream = Stream::start(dialect).await;
                routine_turn(&mut stream, async |agent: &mut Agent| {
                    let id1 = agent.open().await;
                    agent
                        .refuse(id1, json!({"code": -32003, "message": "quota reached"}))
                        .await;
                })
                .await
                .unwrap();
                assert_eq!(stream.relay.accepted("session/prompt"), 1, "{dialect:?}");
                let prompt = snapshot(&stream.relay, stream.relay.key);
                assert!(!prompt.answer_retry, "{dialect:?}");
                let (outcome, journal, to_post) =
                    seal_with_inputs(stream.root.path(), &prompt, None, &routine_inputs);
                assert_eq!(outcome, TerminalOutcome::Failed, "{dialect:?}");
                assert!(journal["recorded"].get("answer_retried").is_none());
                assert!(to_post.is_empty(), "{dialect:?} {to_post:?}");
                let (_, footer) = shown(&journal);
                assert!(
                    footer.contains("예약 답변이 최종 실패"),
                    "{dialect:?} {footer}"
                );
            }
        };
        await_within(work, WAIT_CAP).await;
    }
}

mod refusal_tests;

mod auto_tests;
