use crate::services::agy_acp::relay::{
    Entry, Header, Prefix, Record, SteerRequest,
    launch::{
        PromptFailure, RecordedRequest, prompt_recorded,
        recorded_fixture::{Observation, Seen, TestRelay, response_id, snapshot},
        recorded_state, recover_prompt,
    },
    output, submit_steering,
};
use crate::services::agy_acp::{dialect::Dialect, recorded_steering::active};
use crate::services::provider::CancelToken;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::agy_delivery::TurnKey;
use crate::test_support::wait::{WAIT_CAP, await_within};
use serde_json::{Value, json};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Notify;
use tokio::time::Instant;
use uuid::Uuid;

#[tokio::test]
async fn recorded_resume_rejection_injects_previous_context_once() {
    use crate::domain::provider::ProviderKind;
    use crate::services::provider::session_prompt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const OLD: &str = "01234567-1234-4123-8123-0123456789ab";
    const FRESH: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    const SYSTEM: &str = "fixture system policy";
    const QUESTION: &str = "fixture recent channel question";
    const ANSWER: &str = "fixture recent channel answer";

    let root = tempfile::tempdir_in("/tmp").unwrap();
    for append in [false, true] {
        for (resume_reply, fallback, succeeds) in [
            (
                r#""error":{"code":-32002,"message":"session rejected"}"#,
                true,
                true,
            ),
            (r#""result":{}"#, false, true),
            (
                r#""error":{"code":-32603,"message":"unrelated RPC error"}"#,
                false,
                false,
            ),
        ] {
            let dir = tempfile::tempdir_in(root.path()).unwrap();
            let relay = TestRelay::scripted(
                dir.path(),
                r#"
while IFS= read -r frame; do
  printf '%s\n' "$frame" >> frames.jsonl
  case "$frame" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"_meta":{"antigravity":{"systemPrompt":{"append":%s}}},"sessionCapabilities":{"resume":{}}}}}\n' "$1" ;;
    *'"method":"session/resume"'*)
      printf '{"jsonrpc":"2.0","id":2,%s}\n' "$2" ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":3,"result":{"sessionId":"%s"}}\n' "$3" ;;
    *'"method":"session/prompt"'*)
      if [ "$4" = true ]; then id=4; session=$3; else id=3; session=$5; fi
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"answer"}}}}\n' "$session"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$id" ;;
  esac
done"#,
                [
                    append.to_string(),
                    resume_reply.into(),
                    FRESH.into(),
                    fallback.to_string(),
                    OLD.into(),
                ],
            );
            let cancel = CancelToken::new();
            let provider = ProviderKind::Antigravity;
            session_prompt::arm(
                &cancel,
                None,
                &provider,
                relay.key.destination.get(),
                "fixture-turn",
                vec![],
            );
            let renders = Arc::new(AtomicUsize::new(0));
            let render_calls = renders.clone();
            session_prompt::arm_fallback_with_pairs(&cancel, move |previous| {
                render_calls.fetch_add(1, Ordering::Relaxed);
                let previous = previous.expect("missing rejected session");
                assert_eq!(previous.provider, ProviderKind::Antigravity.as_str());
                assert_eq!(previous.session_id, OLD);
                assert!(previous.path.is_none());
                (
                    format!(
                        "previousSession={}\nUser: {QUESTION}\nAssistant: {ANSWER}",
                        previous.session_id
                    ),
                    1,
                )
            });
            let channel = relay.key.destination.get();
            for (wrong_provider, wrong_channel) in [
                (ProviderKind::Claude, channel),
                (ProviderKind::Antigravity, channel + 1),
            ] {
                assert!(
                    cancel
                        .fallback_instructions_with_pairs(
                            wrong_provider,
                            Some(SYSTEM),
                            wrong_channel,
                            Some((OLD, None)),
                        )
                        .is_none()
                );
            }
            let (captured, mut fresh_launch) = tokio::sync::oneshot::channel();
            session_prompt::on_fresh_launch_with_recovery(
                &cancel,
                move |instructions, recovery_pairs| {
                    captured
                        .send((instructions.to_owned(), recovery_pairs))
                        .unwrap();
                },
            );

            let gate = OwnershipGate::default();
            let mut observation = Observation {
                bound: Some(OLD.into()),
                ..Default::default()
            };
            let request = relay.request(Some(&cancel));
            let user = request.prompt;
            let result = await_within(
                prompt_recorded(
                    &relay.launch,
                    RecordedRequest {
                        resume: Some(OLD),
                        system: Some(SYSTEM),
                        ..request
                    },
                    (&gate, gate.acquired()),
                    &mut observation,
                ),
                WAIT_CAP,
            )
            .await;
            let frames: Vec<Value> = std::fs::read_to_string(dir.path().join("frames.jsonl"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            let methods: Vec<_> = frames
                .iter()
                .map(|frame| frame["method"].as_str().unwrap())
                .collect();
            let mut expected = vec!["initialize", "session/resume"];
            if fallback {
                expected.push("session/new");
            }
            if succeeds {
                expected.push("session/prompt");
            }
            assert_eq!(methods, expected);
            let path = "/_meta/antigravity/systemPrompt/append";
            let resume = &frames[1]["params"];
            assert_eq!(resume["sessionId"], OLD);
            assert_eq!(
                resume.pointer(path).and_then(Value::as_str),
                append.then_some(SYSTEM)
            );
            assert_eq!(renders.load(Ordering::Relaxed), usize::from(fallback));

            let recorded =
                output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
                    .unwrap();
            if !succeeds {
                assert!(
                    matches!(result, Err(PromptFailure::Unsent(error)) if error.contains("unrelated RPC error"))
                );
                assert_eq!(observation.bound.as_deref(), Some(OLD));
                assert!(recorded.is_none());
                assert!(session_prompt::observed_binding(&cancel).is_none());
                assert!(fresh_launch.try_recv().is_err());
                continue;
            }

            result.unwrap();
            let session = if fallback { FRESH } else { OLD };
            let prompt = &frames.last().unwrap()["params"];
            let text = prompt["prompt"][0]["text"].as_str().unwrap();
            assert_eq!(relay.params("session/prompt"), vec![prompt.clone()]);
            assert_eq!(prompt["sessionId"], session);
            assert_eq!(observation.bound.as_deref(), Some(session));
            assert_eq!(
                session_prompt::observed_binding(&cancel),
                Some((provider, session.into()))
            );
            let receipt = recorded.unwrap();
            assert_eq!(receipt.session, session);
            assert_eq!(receipt.context_lost, fallback);
            assert_eq!(receipt.recovery_pairs, usize::from(fallback));
            assert!(receipt.terminal.is_some());
            crate::services::chat::agy_delivery::recovery_tests::check_resume_footer(
                dir.path(),
                &gate,
                &receipt,
                (fallback, usize::from(fallback)),
            )
            .await;

            let sent_system = if append {
                assert_eq!(text, user);
                if fallback {
                    frames[2]["params"].pointer(path).unwrap().as_str().unwrap()
                } else {
                    resume.pointer(path).unwrap().as_str().unwrap()
                }
            } else {
                if fallback {
                    assert!(frames[2]["params"].pointer(path).is_none());
                }
                let (header, rest) = text.split_once("\nSYSTEM:\n").unwrap();
                let (instructions, payload) = rest.split_once("\nEND_SYSTEM\nUSER:\n").unwrap();
                assert_eq!(header, format!("SYSTEM_LEN={}", instructions.len()));
                assert_eq!(payload, format!("{user}\nEND_USER\n"));
                instructions
            };
            if fallback {
                assert_eq!(
                    sent_system,
                    format!(
                        "{SYSTEM}\n\npreviousSession={OLD}\nUser: {QUESTION}\nAssistant: {ANSWER}"
                    )
                );
                assert_eq!(
                    fresh_launch.try_recv().unwrap(),
                    (sent_system.to_owned(), Some(receipt.recovery_pairs))
                );
            } else {
                assert_eq!(sent_system, SYSTEM);
                assert!(fresh_launch.try_recv().is_err());
            }
        }
    }
}

#[tokio::test]
async fn only_a_new_session_reports_the_recent_pairs_it_was_given() {
    const OLD: &str = "01234567-1234-4123-8123-0123456789ab";
    const FRESH: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
    for (resume, planned, stop, reported) in [
        (None, Some(3), "end_turn", 3),
        (None, Some(3), "refusal", 3),
        (None, None, "end_turn", 0),
        (Some(OLD), Some(3), "end_turn", 0),
    ] {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let relay = TestRelay::scripted(
            root.path(),
            r#"
while IFS= read -r frame; do
  case "$frame" in
    *'"method":"initialize"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}' ;;
    *'"method":"session/resume"'*)
      printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{}}' ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"%s"}}\n' "$1" ;;
    *'"method":"session/prompt"'*)
      [ "$2" = refusal ] || printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"answer"}}}}\n' "$1"
      printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"%s"}}\n' "$2" ;;
  esac
done"#,
            [resume.unwrap_or(FRESH).to_owned(), stop.to_owned()],
        );
        let cancel = CancelToken::new();
        crate::services::provider::session_prompt::arm(
            &cancel,
            None,
            &crate::domain::provider::ProviderKind::Antigravity,
            relay.key.destination.get(),
            "fixture-turn",
            vec![],
        );
        if let Some(pairs) = planned {
            cancel.plan_recent_pairs(pairs);
        }
        let gate = OwnershipGate::default();
        let mut seen = Observation {
            bound: resume.map(str::to_owned),
            ..Observation::default()
        };
        await_within(
            prompt_recorded(
                &relay.launch,
                RecordedRequest {
                    resume,
                    ..relay.request(Some(&cancel))
                },
                (&gate, gate.acquired()),
                &mut seen,
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
        let receipt = output::recorded_prompt(relay.launch.dir(), relay.launch.header(), relay.key)
            .unwrap()
            .unwrap();
        crate::services::chat::agy_delivery::recovery_tests::check_resume_footer(
            root.path(),
            &gate,
            &receipt,
            (false, reported),
        )
        .await;
    }
}

pub(crate) mod streams;

async fn cancel_prompt(key: TurnKey, token: Arc<CancelToken>, source: &str) {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::{
        mailbox_try_start_turn, make_shared_data_for_tests,
        stop::judged_stop::{CommandStop, begin_slash_stop},
    };

    if source != "/stop" {
        return token.publish_cancel(source);
    }
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(key.destination.get());
    let input = MessageId::new(key.id.get());
    assert!(mailbox_try_start_turn(&shared, channel, token, UserId::new(7), input).await);
    let (stop, _) = begin_slash_stop(&shared, &ProviderKind::Claude, channel, 7).await;
    assert!(matches!(stop, CommandStop::Stop(_)));
}

#[tokio::test]
async fn only_a_confirmed_process_exit_reports_an_interruption() {
    use crate::services::chat::finish::test_support::native_turn::assert_interrupted;
    use Dialect::{Claude, Codex};
    let exit = json!({"code":-32603,
        "message":"Internal error: The Claude Agent process exited unexpectedly. Please start a new session."});
    let codex = |data: Value| {
        json!({"code":1001,
        "message":"The Codex app-server was killed by SIGKILL.","data":data})
    };
    let mut with_data = exit.clone();
    with_data["data"] = Value::Null;
    let killed = json!({"restartable":true,"signal":"SIGKILL","exitCode":null});
    let unconfirmed = json!({"restartable":false,"signal":"SIGKILL"});
    for (dialect, error, interrupted) in [
        (Claude, with_data, false),
        (Claude, exit, true),
        (Codex, codex(json!({"restartable":true})), false),
        (Codex, codex(unconfirmed), false),
        (Codex, codex(killed), true),
    ] {
        let claude = dialect == Claude;
        let model = if claude {
            "claude-sonnet-4-6"
        } else {
            "gpt-6.2-sol"
        };
        let mut updates = vec![
            json!({"sessionUpdate":"config_option_update","configOptions":[
                {"id":"model","type":"select","currentValue":model}]}),
            json!({"sessionUpdate":"tool_call","toolCallId":"run","kind":"execute",
                "rawInput":{"command":"sleep 90"},"status":"cancelled"}),
        ];
        if claude {
            updates.push(json!({"sessionUpdate":"usage_update","used":28,"size":100}));
        }
        let (outcome, journal, _) = streams::sealed(dialect, &updates, error, Some(11)).await;
        assert_eq!(outcome, crate::db::turns::TerminalOutcome::Failed);
        let footer = streams::shown(&journal).1;
        let stopped = footer.contains("작업이 끝나 답변이 멈췄어요.");
        assert_eq!(stopped, interrupted, "{footer}");
        assert_eq!(footer.contains("답변 실행 실패"), !interrupted, "{footer}");
        if interrupted {
            let card = &journal["live"]["cards"][0]["pending"]["payload"];
            assert_interrupted(claude, footer, card.as_str().unwrap());
        }
    }
}

#[tokio::test]
async fn only_claude_model_not_found_offers_continuation() {
    for dialect in Dialect::ALL {
        let error = json!({"code":-32603,"message":"Internal error","data":{"errorKind":"model_not_found"}});
        let chunk = streams::text("API Error");
        let (outcome, journal, _) = streams::sealed(dialect, &[chunk], error, None).await;
        assert_eq!(outcome, crate::db::turns::TerminalOutcome::Failed);
        let offered = streams::shown(&journal).1.contains("모델을 찾지 못했어요.");
        assert_eq!(offered, dialect == Dialect::Claude);
        if offered {
            let state = serde_json::from_value(journal).unwrap();
            let plan = super::Plan::restore(&state).unwrap();
            assert_eq!(plan.footer.reply_to, Some(plan.key.id.get()));
        }
    }
}

const SESSION: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
const PIPE: &str = r#"import socket, sys, threading
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect("fake-acp")
def forward():
    for line in sys.stdin.buffer:
        s.sendall(line)
    s.shutdown(socket.SHUT_WR)
threading.Thread(target=forward, daemon=True).start()
for frame in s.makefile("rb"):
    sys.stdout.buffer.write(frame)
    sys.stdout.buffer.flush()
"#;

struct Peer(Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf);

impl Peer {
    async fn start(root: &Path) -> (TestRelay, Self) {
        Self::start_as(root, Dialect::Agy.id(), 41).await
    }

    async fn start_as(root: &Path, provider: &str, channel: u64) -> (TestRelay, Self) {
        Self::start_at(root, provider, channel, channel).await
    }

    async fn start_at(
        root: &Path,
        provider: &str,
        channel: u64,
        logical_channel: u64,
    ) -> (TestRelay, Self) {
        let listener = UnixListener::bind(root.join("fake-acp")).unwrap();
        let mut plan = TestRelay::plan();
        plan.logical_channel = logical_channel;
        plan.owner.channel_id = channel.to_string();
        plan.owner.provider = provider.into();
        plan.owner.runtime_root = root.display().to_string();
        let relay = TestRelay::start_approved(
            root,
            &crate::services::agy_acp::Launch {
                program: "python3".into(),
                args: vec!["-u".into(), "-c".into(), PIPE.into()],
                resolution: None,
                cwd: root.into(),
                env: Vec::new(),
                unset_env: Vec::new(),
            },
            plan,
            None,
        );
        let (input, output) = listener.accept().await.unwrap().0.into_split();
        (relay, Self(BufReader::new(input).lines(), output))
    }

    async fn send(&mut self, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).unwrap();
        bytes.push(b'\n');
        self.1.write_all(&bytes).await.unwrap();
    }

    async fn request(&mut self, method: &str) -> u64 {
        let line = self.0.next_line().await.unwrap().unwrap();
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["method"], method);
        frame["id"].as_u64().unwrap()
    }

    async fn prompt(&mut self, first: bool) -> u64 {
        if first {
            let id = self.request("initialize").await;
            self.send(json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":1,"agentCapabilities":{}}})).await;
            let id = self.request("session/new").await;
            self.send(json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":SESSION}}))
                .await;
        }
        self.request("session/prompt").await
    }

    async fn end(&mut self, id: u64) {
        self.send(json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}}))
            .await;
    }

    async fn update(&mut self, update: Value) {
        self.send(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":SESSION,"update":update}})).await;
    }

    async fn schedule(&mut self, id: &str, completed: bool) {
        self.update(json!({"sessionUpdate":if completed {"tool_call_update"} else {"tool_call"},
                "toolCallId":id,"title":"schedule","name":"schedule","status":if completed {"completed"} else {"in_progress"}})).await;
    }

    async fn answer(&mut self, body: &str) {
        self.update(
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":body}}),
        )
        .await;
        self.update(json!({"sessionUpdate":"usage_update","size":100,"used":1}))
            .await;
    }
}

fn records(relay: &TestRelay) -> Vec<Entry> {
    let mut prefix = Prefix::open(relay.launch.dir(), relay.launch.header()).unwrap();
    let end = prefix.durable_end().unwrap();
    std::iter::from_fn(|| prefix.next_until(end).unwrap()).collect()
}

fn park_key(relay: &TestRelay) -> TurnKey {
    let next: Vec<_> = records(relay)
        .into_iter()
        .filter_map(|e| match e.record {
            Record::Intent { body, .. } if body["kind"] == "timer_parked" => body["next"].as_u64(),
            _ => None,
        })
        .collect();
    assert_eq!(next.len(), 1);
    TurnKey {
        id: NonZeroU64::new(next[0]).unwrap(),
        ..relay.key
    }
}

#[tokio::test]
async fn parked_answer_is_once_and_a_carried_timer_survives_two_more_inputs_without_cancel() {
    await_within(
        async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let (mut relay, mut peer) = Peer::start(root.path()).await;
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let mut previous = None;
            for n in 0..3 {
                let first = n == 0;
                let key = if first {
                    relay.key
                } else {
                    TurnKey {
                        id: NonZeroU64::new(relay.key.id.get() + n).unwrap(),
                        nonce: Uuid::new_v4(),
                        ..relay.key
                    }
                };
                if !first {
                    relay.reattach();
                    relay
                        .launch
                        .inspect_resident_setup(Some(SESSION))
                        .await
                        .unwrap();
                }
                let body = format!("answer-{n}");
                let mut outputs = Vec::new();
                let mut seen = Seen(|p: &output::RecordedPrompt| {
                    if p.terminal.is_some() {
                        outputs.push(p.output.body.clone());
                    }
                });
                let request = RecordedRequest {
                    key,
                    resume: (!first).then_some(SESSION),
                    ..relay.request(None)
                };
                let (done, id) = tokio::join!(
                    prompt_recorded(&relay.launch, request, (&gate, epoch), &mut seen),
                    async {
                        let id = peer.prompt(first).await;
                        if let Some(prev) = previous {
                            peer.end(prev).await;
                        } else {
                            peer.schedule("timer", false).await;
                        }
                        if n == 2 {
                            peer.schedule("timer", true).await;
                        }
                        peer.answer(&body).await;
                        if n == 2 {
                            peer.end(id).await;
                        }
                        id
                    }
                );
                done.unwrap();
                assert_eq!(outputs, [body]);
                assert!(matches!(
                    snapshot(&relay, key).terminal,
                    Some((
                        _,
                        output::RecordedTerminal::Stop(output::StopReason::EndTurn)
                    ))
                ));
                previous = Some(id);
            }
            assert_eq!(relay.accepted("session/cancel"), 0);
            assert_eq!(relay.accepted("session/prompt"), 3);
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn parked_steering_recovers_then_its_own_reply_seals_unpublished_offline_timer_output() {
    recover_and_settle("timer fired").await;
}

#[tokio::test]
async fn ended_thought_only_timer_segment_settles_without_an_error_before_the_waiting_input() {
    recover_and_settle("").await;
}

async fn recover_and_settle(expected_body: &str) {
    await_within(async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let (mut relay, mut peer) = Peer::start(root.path()).await;
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let cancel = CancelToken::new();
            crate::services::provider::session_prompt::arm(
                &cancel, None, &crate::domain::provider::ProviderKind::Antigravity,
                relay.key.destination.get(), "fixture-turn", vec![],
            );
            cancel.plan_recent_pairs(3);
            let (tool, answered) = (Notify::new(), Notify::new());
            let mut obs = Seen(|p:&output::RecordedPrompt| {
                if p.output.tools.contains_key("timer") { tool.notify_one(); }
                if p.output.usage.is_some() { answered.notify_one(); }
            });
            let source = (relay.launch.dir(), relay.launch.header(), relay.key);
            let steering = tokio::select! {
                done = prompt_recorded(&relay.launch, relay.request(Some(&cancel)), (&gate,epoch), &mut obs) =>
                    panic!("lost the open steering turn before restart: {done:?}"),
                id = async {
                    let f = peer.prompt(true).await;
                    peer.schedule("timer",false).await;
                    tool.notified().await;
                    let barrier = records(&relay).into_iter().filter_map(|e| match e.record {
                        Record::Barrier{epoch,..} => Some(epoch), _=>None
                    }).last().unwrap();
                    assert!(submit_steering(source.0, SteerRequest {header: source.1.clone(), epoch:barrier, key:relay.key, message:404, original:"steer".into()},&AtomicBool::new(false)).await.unwrap());
                    let s = peer.prompt(false).await;
                    peer.end(f).await;
                    peer.answer("parent answer").await;
                    answered.notified().await;
                    s
                } => id
            };
            let open = snapshot(&relay, relay.key);
            assert!(open.terminal.is_none());
            let done = loop {
                if let Some(done) = recover_prompt(source,&open,None,(&gate,epoch), &mut obs).await.unwrap() {break done;}
                tokio::task::yield_now().await;
            };
            assert_eq!(done.output.body, "parent answer");
            assert!(matches!(done.terminal,Some((_,output::RecordedTerminal::Stop(output::StopReason::EndTurn)))));
            let key = park_key(&relay);
            let mut monitor = relay.launch.attach(WAIT_CAP).await.unwrap();
            let mut end = monitor.barrier().end;
            peer.schedule("timer",true).await;
            if expected_body.is_empty() {
                peer.update(json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"timer tick"}})).await;
            } else {
                peer.answer(expected_body).await;
            }
            peer.end(steering).await;
            let mut prefix = Prefix::open(source.0,source.1).unwrap();
            'offline: loop {
                while let Some(entry) = prefix.next_until(end).unwrap() {
                    if let Record::Inbound { raw, .. } = entry.record
                        && response_id(&raw) == Some(steering) {break 'offline;}
                }
                end = monitor.after(end).await.unwrap();
            }
            drop(monitor);
            let recovered = snapshot(&relay,key);
            assert_eq!(recovered.output.body,expected_body);
            assert!(matches!(recovered.terminal, Some((_,output::RecordedTerminal::Stop(output::StopReason::EndTurn)))));
            let parent = snapshot(&relay,relay.key);
            assert_eq!((parent.output.body.as_str(), parent.recovery_pairs), ("parent answer", 3));
            assert!(matches!(relay.launch.inspect_resident_setup(Some(SESSION)).await, Err(PromptFailure::TimerWoken)));
            assert_eq!(relay.accepted("session/prompt"),2);
            crate::services::chat::agy_delivery::recovery_tests::check_timer_settlement(
                root.path(), &recovered, expected_body
            ).await;
            relay.launch.inspect_resident_setup(Some(SESSION)).await.unwrap();
            relay.reattach();
            let next = TurnKey {id: NonZeroU64::new(405).unwrap(), nonce:Uuid::new_v4(), ..relay.key};
            let request = RecordedRequest {key:next, resume:Some(SESSION), ..relay.request(None)};
            let (result, ()) = tokio::join!(
                prompt_recorded(&relay.launch,request,(&gate,epoch),&mut obs),
                async {
                    let id = peer.prompt(false).await;
                    peer.answer("waiting input").await;
                    peer.end(id).await;
                }
            );
            result.unwrap();
            assert_eq!(snapshot(&relay,next).output.body,"waiting input");
            assert_eq!(relay.accepted("session/prompt"),3);
            assert_eq!(relay.accepted("session/cancel"),0);
        }, WAIT_CAP).await;
}
