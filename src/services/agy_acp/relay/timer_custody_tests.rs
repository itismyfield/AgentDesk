use super::super::recorded_tests::TestRelay;
use super::*;
use crate::services::agy_acp::relay::{SteerRequest, submit_steering};
use crate::test_support::wait::{WAIT_CAP, await_within};
use std::num::NonZeroU64;
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Notify;
use uuid::Uuid;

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
        let listener = UnixListener::bind(root.join("fake-acp")).unwrap();
        let mut plan = TestRelay::plan();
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

struct Seen<F>(F);

impl<F: FnMut(&output::RecordedPrompt) + Send> RecordedObserver for Seen<F> {
    fn steering_enabled(&self) -> bool {
        true
    }
    async fn discard(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    async fn bind(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    async fn observed(&mut self, prompt: &output::RecordedPrompt) -> Result<(), String> {
        (self.0)(prompt);
        Ok(())
    }
}

fn snapshot(relay: &TestRelay, key: TurnKey) -> output::RecordedPrompt {
    output::recorded_prompt(relay.launch.dir(), relay.launch.header(), key)
        .unwrap()
        .unwrap()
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
                    relay.launch.command.clear();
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
async fn a_call_after_usage_needs_a_new_body_and_usage_before_it_can_park() {
    await_within(
        async {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let (relay, mut peer) = Peer::start(root.path()).await;
            let gate = OwnershipGate::default();
            let epoch = gate.acquired();
            let call_durable = Notify::new();
            let mut obs = Seen(|p: &output::RecordedPrompt| {
                if p.output.tools.contains_key("late") {
                    call_durable.notify_one();
                }
            });
            let mut run = std::pin::pin!(prompt_recorded(
                &relay.launch,
                relay.request(None),
                (&gate, epoch),
                &mut obs
            ));
            tokio::select! {
                result = run.as_mut() => panic!("closed before later call: {result:?}"),
                () = async {
                    peer.prompt(true).await;
                    peer.schedule("early", false).await;
                    peer.answer("preamble").await;
                    peer.schedule("late", false).await;
                    call_durable.notified().await;
                } => {}
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(3300), run.as_mut())
                    .await
                    .is_err()
            );
            assert!(snapshot(&relay, relay.key).terminal.is_none());
            peer.answer("final").await;
            run.await.unwrap();
            let prompt = snapshot(&relay, relay.key);
            assert_eq!(prompt.output.body, "preamblefinal");
            assert_eq!(park_key(&relay).nonce, relay.key.nonce);
            assert_eq!(relay.accepted("session/cancel"), 0);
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
        let (tool, answered) = (Notify::new(), Notify::new());
        let mut obs = Seen(|p:&output::RecordedPrompt| {
            if p.output.tools.contains_key("timer") { tool.notify_one(); }
            if p.output.usage.is_some() { answered.notify_one(); }
        });
        let source = (relay.launch.dir(), relay.launch.header(), relay.key);
        let steering = tokio::select! {
            done = prompt_recorded(&relay.launch, relay.request(None), (&gate,epoch), &mut obs) =>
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
                if let Record::Inbound {raw} = entry.record
                    && let Some(Inbound::Response {id,..}) = rpc::parse(&raw)
                    && id == steering {break 'offline;}
            }
            end = monitor.after(end).await.unwrap();
        }
        drop(monitor);
        let recovered = snapshot(&relay,key);
        assert_eq!(recovered.output.body,expected_body);
        assert!(matches!(recovered.terminal, Some((_,output::RecordedTerminal::Stop(output::StopReason::EndTurn)))));
        assert_eq!(snapshot(&relay,relay.key).output.body, "parent answer");
        assert_eq!(relay.launch.inspect_resident_setup(Some(SESSION)).await.unwrap_err(), "timer_woken");
        assert_eq!(relay.accepted("session/prompt"),2);
        crate::services::tui_o::writer::agy_delivery::recovery_tests::check_timer_settlement(
            root.path(), &recovered, expected_body
        ).await;
        relay.launch.inspect_resident_setup(Some(SESSION)).await.unwrap();
        relay.launch.command.clear();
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
