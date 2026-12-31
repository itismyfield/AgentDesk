use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::db::turns::TerminalOutcome;
use crate::services::agy_acp::recorded_steering::{SteeringOffer, cancel_recovered};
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
            (share(wire), Delivery, Settled),
        );
    }

    async fn restart(&mut self) {
        self.gate.lost();
        self.epoch = self.gate.acquired();
        until(|| !autonomous::watched(CHANNEL, self.execution())).await;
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
            assert_eq!(matches!(done, Err(PromptFailure::Refused(_))), refused);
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
                        assert!(refused["error"].is_object());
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
        assert_eq!(footer, format!("{STOPPED}\n-# 백그라운드 작업도 끝났어요."));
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
    })
    .await;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StopGeneration {
    Quiet,
    Tool,
    Partial,
    Unknown,
}

fn stop_rollout(
    home: &Path,
    prompt: &output::RecordedPrompt,
    mode: StopGeneration,
    original: &str,
) -> std::path::PathBuf {
    let started =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(prompt.accepted_ms.unwrap())
            .unwrap();
    let turn = prompt.ownership().0.nonce.to_string();
    assert!(prompt.unproven.values().any(|text| text == original));
    let event = |payload: Value| json!({"type":"event_msg","payload":payload});
    let user = |text: &str| {
        event(
            json!({"type":"item_completed","turn_id":turn,"item":{"type":"UserMessage","content":[{"type":"text","text":text}]}}),
        )
    };
    let call =
        |kind: &str, id: &str| json!({"type":"response_item","payload":{"type":kind,"call_id":id}});
    let mut rows = vec![
        json!({"type":"session_meta","payload":{"id":prompt.conversation.to_string(),"cwd":home}}),
        json!({"type":"event_msg","timestamp":started.to_rfc3339(),"payload":{"type":"task_started","turn_id":turn,"root_turn_id":turn}}),
        user(&prompt.text),
        call("function_call", "old"),
        user(original),
        call("function_call_output", "old"),
    ];
    match mode {
        StopGeneration::Quiet => {}
        StopGeneration::Tool => rows.push(call("function_call", "new")),
        StopGeneration::Partial => rows.push(event(
            json!({"type":"agent_message_delta","turn_id":turn,"delta":"partial"}),
        )),
        StopGeneration::Unknown => rows.push(call("function_call_output", "unknown")),
    }
    rows.push(event(json!({"type":"turn_aborted","turn_id":turn})));
    let dir = home
        .join("sessions")
        .join(started.format("%Y/%m/%d").to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!(
        "rollout-{}-{}.jsonl",
        started.format("%Y-%m-%dT%H-%M-%S"),
        prompt.conversation
    ));
    let mut content = String::new();
    for row in rows {
        content.push_str(&row.to_string());
        content.push('\n');
    }
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn concurrent_tool_turns_finish_once_and_continue_across_restart_pg() {
    crate::config::snapshot_reader_support::isolated(|| {
        restarted_turns(Restart::Sweep);
        stopped_restore_matrix();
    });
}

fn stopped_restore_matrix() {
    use crate::db::dispatched_sessions::hosted_execution::test_support;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests as boot;
    use crate::services::tui_o::cutover::test_override;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;

    let runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let short = tempfile::tempdir_in("/tmp").unwrap();
    let root = short.path().canonicalize().unwrap();
    let _base = runtime.set_value("AGENTDESK_ROOT_DIR", root.to_str().unwrap());
    let home = root.join("fixture-home");
    std::fs::create_dir_all(&home).unwrap();
    let _home = runtime.set_value("HOME", home.to_str().unwrap());
    let _claude_home = runtime.set_value("CLAUDE_CONFIG_DIR", home.to_str().unwrap());
    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let _booted = boot(true);
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let mut cases = Vec::new();
    for dialect in [Dialect::Claude, Dialect::Codex] {
        for restart in [false, true] {
            for generation in [StopGeneration::Quiet; 5].into_iter().chain([
                StopGeneration::Tool,
                StopGeneration::Partial,
                StopGeneration::Unknown,
            ]) {
                let channel = 99341 + cases.len() as u64;
                cases.push((dialect, restart, generation, channel));
            }
        }
    }
    let channels: Vec<_> = cases
        .iter()
        .map(|(dialect, _, _, channel)| {
            (
                *channel,
                if *dialect == Dialect::Claude {
                    ClaudeTui
                } else {
                    CodexTui
                },
            )
        })
        .collect();
    let _channels = test_override::force_channels(&channels);
    let mut config = crate::config::Config::default();
    let agents: Vec<_> = cases.iter().map(|(dialect, _, _, channel)| {
        let mut binding = serde_json::Map::new();
        binding.insert(dialect.id().into(), json!(channel.to_string()));
        json!({"id":format!("fixture-{channel}"),"name":"Fixture","provider":dialect.id(),"channels":binding})
    }).collect();
    config.agents = serde_json::from_value(json!(agents)).unwrap();
    crate::config_live_reload::install(config);
    let roots = [Dialect::Claude, Dialect::Codex].map(|dialect| {
        let ns = format!("{}/{}", dialect.id(), test_support::TOKEN);
        ActivationRoot::activate(&authority, &root, &ns).unwrap()
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            for (dialect, restart, generation, channel) in cases {
                let home = root.join(format!("codex-{channel}"));
                std::fs::create_dir_all(&home).unwrap();
                let _codex_home = runtime.set_value("CODEX_HOME", home.to_str().unwrap());
                let activation = &roots[usize::from(dialect == Dialect::Codex)];
                within(Box::pin(stopped_restore_case(
                    dialect, restart, generation, channel, &root, &home, &pool, activation,
                )))
                .await;
            }
            pool.close().await;
            db.drop().await;
        });
}

fn capture_stopped_launch(
    channel: crate::domain::ids::ChannelId,
    launches: tokio::sync::mpsc::UnboundedSender<(
        crate::services::chat::input::start::provider_dispatch::OwnerTurn,
        String,
    )>,
) -> Box<
    dyn FnOnce(
        crate::services::chat::input::start::provider_dispatch::OwnerTurn,
        &str,
    ) -> Result<(), String>,
> {
    Box::new(move |owner, text| {
        std::mem::forget(
            crate::services::chat::input::start::install_root_recovery_launch(
                channel,
                capture_stopped_launch(channel, launches.clone()),
            ),
        );
        launches
            .send((owner, text.to_owned()))
            .map_err(|_| "unexpected owner handoff".to_owned())
    })
}

async fn stopped_restore_case(
    dialect: Dialect,
    restart: bool,
    generation: StopGeneration,
    channel: u64,
    root: &Path,
    codex_home: &Path,
    pool: &sqlx::PgPool,
    activation: &crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedState, ProcessStamp, test_support,
    };
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::chat::{
        agy_delivery::{
            LiveReplay, TranscriptSource, projection::AgyProjection, record_custody_scan,
            recover_custody, unfinished,
        },
        increment_global_active,
        input::{
            receive::busy_inject::acp_steer,
            start::{install_root_recovery_launch, test_support::replay_start::OwnedEnd},
        },
        mailbox_try_start_turn, make_shared_data_for_tests_with_storage,
        queue::{
            input_owner::{drive, ingress},
            mailbox_try_start_turn_behind_queue,
        },
        runtime_store::allocate_and_publish_process_generation_for_tests as boot,
        shared_state::ChannelOwners,
        status::test_support::gateway_ready_for_tests,
        test_fixtures::{
            discord_http::{MockDiscord, message_json},
            discord_user_json,
        },
    };
    use crate::utils::process_image::provenance::{StartIdentity, process_start_for_test};

    let id = ChannelId::new(channel);
    crate::services::session_host::thread_host::saved_mode_for_test(
        channel,
        Some(crate::services::session_host::thread_host::Mode::Stream),
    );
    let mut stream = Stream::start_on(dialect, channel, root).await;
    let original = 100_000_000_000_000 + channel * 10;
    let joined = original + 1;
    let old = "old command once".to_owned();
    let new = "joined question".to_owned();
    let frame = crate::services::tui_input::human_frame::plain_inject(
        "discord", "7", "Fixture", "00000001", &new,
    );
    stream.relay.key.id = NonZeroU64::new(original).unwrap();
    let (dir, header) = stream.source();
    let key = stream.relay.key;
    let mut owner = stream.relay.launch.plan().owner.clone();
    owner.runtime_root = root.display().to_string();
    owner.logical_key = format!("AgentDesk-{}-{channel}-hosted", dialect.id());
    let fixture = || {
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let inner = Arc::get_mut(&mut shared).unwrap();
        inner.provider = dialect.provider();
        inner.set_token_hash_for_test(&owner.discord_token_hash);
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(activation.clone()).unwrap())
                .is_ok()
        );
        shared
    };
    let setup = async |shared: &Arc<crate::services::chat::SharedData>| {
        let mut settings = shared.settings.write().await;
        settings.provider = dialect.provider();
        settings.owner_user_id = Some(7);
        settings.allowed_channel_ids = vec![channel];
        drop(settings);
        assert_eq!(
            ingress::adopt(shared, &dialect.provider(), id).await,
            Ok(true)
        );
        gateway_ready_for_tests(shared, &[channel]).await
    };
    let mut shared = fixture();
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
    sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,discord_token_hash,channel_id,instance_id,hosted_execution,active_turn_nonce)
        VALUES($1,$2,'turn_active','discord_channel',$3,$4,$5,$6,$7)")
        .bind(&session_key).bind(&owner.provider).bind(&owner.discord_token_hash)
        .bind(channel.to_string()).bind(&owner.owner_node).bind(test_support::wire(&record)).bind(key.nonce.to_string())
        .execute(pool).await.unwrap();
    let mut gateway = setup(&shared).await;
    let cancel = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        key.nonce.to_string(),
    )));
    assert!(
        mailbox_try_start_turn(
            &shared,
            id,
            cancel.clone(),
            UserId::new(7),
            MessageId::new(original)
        )
        .await
    );
    increment_global_active(&shared, "stop restore fixture");
    let source = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: Some("fixture".into()),
        session_key,
        logical_channel: channel,
        channel_name: None,
        dispatch_id: None,
        user_text: old.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        channel_context: false,
        prompt_context: None,
        default_usage_profile: false,
        usage_profile_id: None,
    };
    let gate = stream.gate.clone();
    LiveReplay::reserve_for_test(
        root,
        &gate,
        stream.epoch,
        TurnLease {
            key,
            revision: NonZeroU64::MIN,
        },
        (header.execution_nonce, &[], Some(&source)),
    );
    record_custody_scan(root, [channel]);

    let issued = Arc::new(std::sync::atomic::AtomicU64::new(3000));
    let mock = MockDiscord::start_with_request(move |method, uri, body| {
        let path = uri.path();
        let message = |number, text: &str| {
            message_json(number, channel, 9, text, "2026-10-02T00:00:00+00:00")
        };
        let result = if path.ends_with("/users/@me") {
            discord_user_json(9, "fixture", true)
        } else if method == axum::http::Method::GET && path.ends_with("/messages") {
            json!([message(99, "earlier")])
        } else if method == axum::http::Method::GET
            && path.ends_with(&format!("/channels/{channel}"))
        {
            json!({"id":channel.to_string(),"type":0,"name":"fixture","guild_id":"12"})
        } else {
            let body = serde_json::from_slice::<Value>(body).unwrap_or_default();
            let number = path
                .rsplit('/')
                .next()
                .and_then(|last| last.parse().ok())
                .unwrap_or_else(|| issued.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
            message(number, body["content"].as_str().unwrap_or_default())
        };
        std::future::ready(Some((200, result)))
    })
    .await;
    let _rest = crate::services::chat::outbound::test_rest::install(mock.http.clone());
    let wire = Wire::default();
    let running = Notify::new();
    let mut seen = Seen(|prompt: &output::RecordedPrompt| {
        if prompt.output.tools.contains_key("old") {
            running.notify_one();
        }
    });
    let relay = &stream.relay;
    let agent = &mut stream.agent;
    let request = RecordedRequest {
        prompt: &old,
        ..relay.request(Some(&cancel))
    };
    let drive = prompt_recorded(&relay.launch, request, (&gate, stream.epoch), &mut seen);
    let (done, prompt_id) = tokio::join!(drive, async {
        let prompt_id = agent.open().await;
        agent.update(json!({"sessionUpdate":"tool_call","toolCallId":"old","kind":"execute","status":"in_progress","title":old})).await;
        running.notified().await;
        let input = crate::services::chat::mailbox_ops::soft_input(
            MessageId::new(joined),
            UserId::new(7),
            new.clone(),
            None,
            None,
            None,
        );
        let offer = acp_steer::offer_body(
            &shared,
            channel,
            joined,
            &new,
            std::future::ready(Some((frame.clone(), input))),
        );
        let mut offer = Box::pin(offer);
        let asked = tokio::select! {
            answer=&mut offer=>panic!("steering not sent: {answer:?}"),
            asked=agent.frame()=>asked,
        };
        assert_eq!(asked["method"], "_session/steering");
        agent
            .reply(asked["id"].as_u64().unwrap(), json!({"outcome":"injected"}))
            .await;
        assert_eq!(offer.await, Some(SteeringOffer::Joined));
        agent
            .update(
                json!({"sessionUpdate":"tool_call_update","toolCallId":"old","status":"completed"}),
            )
            .await;
        Stream::wait_for_record(relay, "completed").await;
        match generation {
            StopGeneration::Quiet => {}
            StopGeneration::Tool => {
                agent.update(json!({"sessionUpdate":"tool_call","toolCallId":"new","kind":"execute","status":"in_progress","title":"new tool"})).await;
                Stream::wait_for_record(relay, "new tool").await;
            }
            StopGeneration::Partial => {
                agent.say("partial").await;
                Stream::wait_for_record(relay, "partial").await;
            }
            StopGeneration::Unknown => {
                agent.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"unknown","status":"completed"})).await;
                Stream::wait_for_record(relay, "unknown").await;
            }
        }
        cancel.publish_cancel("explicit_stop");
        assert_eq!(agent.frame().await["method"], "session/cancel");
        let log = records(relay);
        let intended = log
            .iter()
            .find_map(|entry| match &entry.record {
                Record::Intent { epoch, body }
                    if body["kind"] == "recorded_cancel"
                        && body["prompt"] == prompt_id
                        && body["explicit"] == true =>
                {
                    Some((*epoch, entry.span.start))
                }
                _ => None,
            })
            .expect("persisted explicit stop intent");
        assert!(log.iter().any(|entry| matches!(&entry.record,Record::Accepted {epoch,action}
            if (*epoch,action.cause)==intended && action.key==format!("cancel:{}",output::prompt_action(key)))));
        if restart {
            gate.lost();
        } else {
            agent
                .reply(prompt_id, json!({"stopReason":"cancelled"}))
                .await;
        }
        prompt_id
    });
    let _replacement = restart.then(|| {
        assert!(matches!(&done, Err(PromptFailure::Held(_))), "{done:?}");
        boot(true)
    });
    if restart {
        stream.epoch = gate.acquired();
        stream.relay.reattach();
        stream
            .agent
            .reply(prompt_id, json!({"stopReason":"cancelled"}))
            .await;
        stream.logged("cancelled").await;
        drop(gateway);
        shared = fixture();
        gateway = setup(&shared).await;
    } else {
        done.unwrap();
    }
    let prompt = snapshot(&stream.relay, key);
    assert!(prompt.user_stopped());
    assert_eq!(
        prompt.stopped_inputs.contains(&joined),
        generation == StopGeneration::Quiet
    );
    if dialect == Dialect::Codex {
        let path = stop_rollout(codex_home, &prompt, generation, &frame);
        assert_eq!(
            crate::services::chat::previous_provider_session::channel_transcript(
                &dialect.provider(),
                channel,
                &prompt.conversation.to_string(),
                None
            ),
            Some(path.canonicalize().unwrap())
        );
    }
    let (launch, mut claimed) = tokio::sync::mpsc::unbounded_channel();
    let _launch = install_root_recovery_launch(id, capture_stopped_launch(id, launch));
    let projection = AgyProjection(shared.clone());
    for _ in 0..2 {
        assert!(
            recover_custody(
                root,
                channel,
                (&dir, &header, None, None),
                &gate,
                &wire,
                &Delivery,
                &projection
            )
            .await
            .unwrap()
        );
    }
    assert!(unfinished(root, channel).unwrap().is_empty());
    let joined_origin = crate::db::turns::discord_delivery_origin(channel, joined);
    let old_receipt: Vec<String> =
        sqlx::query_scalar("SELECT consumed_origin_ids FROM turns WHERE turn_id=$1")
            .bind(crate::db::turns::discord_turn_id(channel, original))
            .fetch_one(pool)
            .await
            .unwrap();
    let quiet = generation == StopGeneration::Quiet;
    assert_eq!(
        old_receipt.contains(&joined_origin),
        !quiet,
        "{dialect:?} {restart} {generation:?}"
    );
    let notices = || {
        mock.successful_requests_for(channel)
            .into_iter()
            .filter(|post| {
                post.starts_with("POST ")
                    && post.contains("다시 보내기")
                    && post.contains(&joined.to_string())
            })
            .count()
    };
    if quiet {
        let (owner, text) = await_within(claimed.recv(), WAIT_CAP).await.unwrap();
        let front = owner.claim().front().clone();
        assert_eq!(front.1.message_id, joined);
        assert!(owner.claim().followers().is_empty());
        assert_eq!(front.1.resumed_from, Some(original));
        assert_eq!(text, new);
        assert!(!text.contains(&old));
        let next_cancel = Arc::new(CancelToken::new());
        assert!(
            mailbox_try_start_turn_behind_queue(
                &shared,
                id,
                next_cancel.clone(),
                UserId::new(7),
                MessageId::new(joined),
                Some(front)
            )
            .await
        );
        increment_global_active(&shared, "returned input fixture");
        owner.settle(OwnedEnd::HandOff).await;
        let mut next = Stream::start_on(dialect, channel, root).await;
        next.relay.key.id = NonZeroU64::new(joined).unwrap();
        next.relay.key.nonce = next_cancel.turn_nonce().unwrap().parse().unwrap();
        let (next_dir, next_header) = next.source();
        let next_key = next.relay.key;
        LiveReplay::reserve_for_test(
            root,
            &next.gate,
            next.epoch,
            TurnLease {
                key: next_key,
                revision: NonZeroU64::MIN,
            },
            (next_header.execution_nonce, &[], None),
        );
        let answer = format!("answer to {joined}");
        let request = RecordedRequest {
            prompt: &text,
            ..next.relay.request(None)
        };
        let (done, _) = next
            .turn(request, async |agent: &mut Agent| {
                let turn = agent.open().await;
                agent.say(&answer).await;
                agent.end(turn).await;
            })
            .await;
        done.unwrap();
        let calls = next.relay.params("session/prompt");
        assert_eq!(calls.len(), 1);
        assert!(calls[0].to_string().contains(&new));
        assert!(!calls[0].to_string().contains(&old));
        for _ in 0..2 {
            assert!(
                recover_custody(
                    root,
                    channel,
                    (&next_dir, &next_header, None, None),
                    &next.gate,
                    &wire,
                    &Delivery,
                    &projection
                )
                .await
                .unwrap()
            );
        }
        assert_eq!(
            contents(&wire)
                .iter()
                .filter(|item| *item == &answer)
                .count(),
            1
        );
        let receipt: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
        )
        .bind(crate::db::turns::discord_turn_id(channel, joined))
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(receipt, 1);
        assert_eq!(notices(), 0);
    } else {
        assert_eq!(notices(), 1, "{dialect:?} {restart} {generation:?}");
        let cards:i64=sqlx::query_scalar("SELECT count(*) FROM discord_chat_cards WHERE channel_id=$1 AND snapshot#>>'{createSurface,surfaceId}'='resend'")
            .bind(channel as i64).fetch_one(pool).await.unwrap();
        assert_eq!(cards, 1);
        let returned: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM turns WHERE turn_id=$1 AND terminal_outcome='completed'",
        )
        .bind(crate::db::turns::discord_turn_id(channel, joined))
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(returned, 0);
    }
    until(|| {
        assert!(
            matches!(
                claimed.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ),
            "unexpected second or manual launch {dialect:?} {restart} {generation:?}"
        );
        !drive::running_for_test(channel)
    })
    .await;
    let waiting = shared
        .mailbox(id)
        .v2_request(|slot| {
            let owner = slot.as_ref().ok_or("queue owner missing")?;
            Ok(owner
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert!(waiting.is_empty(), "{waiting:?}");
    assert_eq!(stream.relay.accepted("session/prompt"), 1);
    assert_eq!(stream.relay.accepted("_session/steering"), 1);
    assert!(unfinished(root, channel).unwrap().is_empty());
    gate.lost();
    drop(gateway);
    crate::services::session_host::thread_host::saved_mode_for_test(channel, None);
}

#[test]
fn adopted_tool_turns_publish_without_a_periodic_sweep_pg() {
    restarted_turns(Restart::Adopt);
}

#[test]
fn agy_answer_after_restart_reaches_discord_once_pg() {
    restarted_turns(Restart::AgyQuestion);
}

enum Restart {
    Sweep,
    Adopt,
    AgyQuestion,
}

fn restarted_turns(restart: Restart) {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedState, ProcessStamp, test_support,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::chat::{
        agy_delivery::{LiveReplay, TranscriptSource, record_custody_scan, unfinished},
        connect::spawns::periodic_recovery_pass,
        make_shared_data_for_tests_with_storage,
        outbound::answer_port::agy::recovery::{adopt_restarted_turns, recover_pending},
        shared_state::ChannelOwners,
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
        owners: ChannelOwners,
        adopt: bool,
    ) {
        let mut stream = Stream::start_on(dialect, channel, root).await;
        let (dir, header) = stream.source();
        let mut owner = stream.relay.launch.plan().owner.clone();
        owner.runtime_root = root.display().to_string();
        owner.logical_key = format!("AgentDesk-{}-hosted", dialect.id());
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let inner = Arc::get_mut(&mut shared).unwrap();
        inner.provider = dialect.provider();
        inner.set_token_hash_for_test(&owner.discord_token_hash);
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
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
    let short = tempfile::tempdir_in("/tmp").unwrap();
    let base = short.path().canonicalize().unwrap();
    let _base = runtime.set_value("AGENTDESK_ROOT_DIR", base.to_str().unwrap());
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let owners = |d: Dialect| {
        let ns = format!("{}/{}", d.id(), test_support::TOKEN);
        ChannelOwners::new(ActivationRoot::activate(&authority, &base, &ns).unwrap()).unwrap()
    };
    let channels = [(88341, ClaudeTui), (88342, CodexTui)];
    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let agy = matches!(restart, Restart::AgyQuestion);
    let adopt = !matches!(restart, Restart::Sweep);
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
            let both = Barrier::new(if agy { 1 } else { 2 });
            let turn = |d, c| Box::pin(run(d, c, &both, &base, &pool, owners(d), adopt));
            within(async {
                if agy {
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
    use crate::services::chat;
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
        let mut shared = chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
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
        let wire = Wire::default();
        autonomous::watch(
            stream.root.path().to_owned(),
            stream.source(),
            stream.gate.clone(),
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
    use crate::services::chat::agy_delivery::boot_recovery::{RecoveryScope, recover_pending};
    use crate::services::chat::agy_delivery::record_custody_scan;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};
    use std::future::ready;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let _hosts = force_for_test(Some("test-node"), &[]);
    let config = serde_json::from_value(json!({"server": {}})).unwrap();
    let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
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
