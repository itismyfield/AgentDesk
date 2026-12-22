use super::*;
use crate::services::agy_acp::relay::output::{Activity, RecordedTerminal, StopReason, TurnOutput};
use crate::services::tui_o::shadow::THINKING_LABEL;
use crate::services::tui_o::store::agy_delivery::{Journal, survey};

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
    root: tempfile::TempDir,
    relay_dir: PathBuf,
    header: crate::services::agy_acp::relay::Header,
    fifo: PathBuf,
    lease: TurnLease,
    gate: OwnershipGate,
    port: Wire,
    effects: Effects,
    running: tokio::task::JoinHandle<io::Result<()>>,
}

fn update(kind: &str, text: &str) -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": SESSION, "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}}},
    })
    .to_string()
}

async fn resumed_turn(translated_before_restart: bool) -> Resumed {
    use crate::services::agy_acp::relay::{Action, Controller, Direction, Header, Relay, output};
    use std::process::Stdio;

    let root = tempfile::tempdir_in("/tmp").unwrap();
    let relay_dir = root.path().join("relay");
    let fifo = root.path().join("gate");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let execution = Uuid::new_v4();
    let header = Header::new(7, execution, "fixture".into());
    let relay = Relay::create(&relay_dir, header.clone()).unwrap();
    let script = format!(
        "IFS= read -r prompt || exit 1\nprintf '%s\\n' '{}' '{}'\nIFS= read -r go < \"$1\" || exit 2\nprintf '%s\\n' '{}' '{}'\nIFS= read -r go < \"$1\" || exit 3\nprintf '%s\\n' '{}'\n",
        update("agent_thought_chunk", ENGLISH),
        update("agent_message_chunk", "Part one. "),
        update("agent_thought_chunk", SECOND),
        update("agent_message_chunk", "Part two."),
        r#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}}"#,
    );
    let child = tokio::process::Command::new("/bin/sh")
        .args(["-c", &script, "sh"])
        .arg(&fifo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let running = tokio::spawn(relay.run(child));
    let lease = TurnLease {
        revision: id(1),
        key: TurnKey {
            destination: id(7),
            id: id(100),
            nonce: Uuid::new_v4(),
        },
    };
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let port = Wire::default();
    let mut live = LiveReplay::reserve_recorded(
        root.path(),
        &gate,
        epoch,
        lease,
        (execution, &[], None),
        None,
    )
    .unwrap();
    let mut controller = Controller::attach(&relay_dir, &header).await.unwrap();
    let cause = controller
        .intent(output::prompt_intent(lease.key))
        .await
        .unwrap()
        .start;
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "session/prompt",
        "params": {"sessionId": SESSION, "prompt": [{"type": "text", "text": "original"}]},
    });
    let mut raw = serde_json::to_vec(&frame).unwrap();
    raw.push(b'\n');
    controller
        .accept(Action {
            key: output::prompt_action(lease.key),
            cause,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(1.into()),
            raw,
        })
        .await
        .unwrap();
    let mut end = controller.frontier().await.unwrap();
    let recorded = |body: &str| {
        output::recorded_prompt(&relay_dir, &header, lease.key)
            .unwrap()
            .filter(|prompt| prompt.output.body == body)
    };
    let prompt = loop {
        if let Some(prompt) = recorded("Part one. ") {
            break prompt;
        }
        end = controller.after(end).await.unwrap();
    };
    live.capture(root.path(), &prompt.output, None).unwrap();
    live.drain_all(&port, &Delivery).await.unwrap();
    if translated_before_restart {
        assert!(
            live.apply_translation(0, 0, format!("{THINKING_LABEL}{KOREAN}"))
                .unwrap()
        );
        live.drain_all(&port, &Delivery).await.unwrap();
    }
    drop(live);
    release(&fifo).await;
    while recorded("Part one. Part two.").is_none() {
        end = controller.after(end).await.unwrap();
    }
    drop(controller);
    record_custody_scan(root.path(), [7]);
    let effects = Effects::default();
    effects.session.set(Some(lease));
    effects.active.set(Some(lease));
    Resumed {
        root,
        relay_dir,
        header,
        fifo,
        lease,
        gate,
        port,
        effects,
        running,
    }
}

impl Resumed {
    async fn recover_until_settled(&self) {
        use crate::services::session_host::HostRecovery;

        while !recover_custody(
            self.root.path(),
            7,
            (
                &self.relay_dir,
                &self.header,
                Some(HostRecovery::SameExecution),
                None,
            ),
            &self.gate,
            &self.port,
            &Delivery,
            &self.effects,
        )
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    }

    fn translated_cards(&self) -> usize {
        let path = self
            .root
            .path()
            .join(format!("o_store/7/agy-delivery/{}.json", self.lease.key.id));
        std::fs::read(path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
            .and_then(|state| {
                Some(
                    state["live"]["cards"]
                        .as_array()?
                        .iter()
                        .filter(|card| card["translated_payload"].is_string())
                        .count(),
                )
            })
            .unwrap_or(0)
    }
}

async fn release(fifo: &std::path::Path) {
    let fifo = fifo.to_owned();
    tokio::task::spawn_blocking(move || std::fs::write(fifo, "go\n"))
        .await
        .unwrap()
        .unwrap();
}

async fn serve_translator(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

fn install_translator(url: &str) {
    let mut config = crate::config::Config::default();
    config.agy_acp.thinking_translate_endpoint = Some(url.to_owned());
    crate::config_live_reload::install(config);
}

#[tokio::test]
async fn resumed_turn_translates_restart_backlog_and_resumed_thought_once() {
    let _guard = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    await_within(
        async {
            let turn = resumed_turn(false).await;
            let posted = messages(&turn.port);
            assert_eq!(posted.len(), 1);
            assert_eq!(posted[0].1, format!("{THINKING_LABEL}{ENGLISH}"));
            let app = axum::Router::new().route(
                "/completion",
                axum::routing::post(
                    |axum::Json(body): axum::Json<serde_json::Value>| async move {
                        let prompt = body["prompt"].as_str().unwrap_or_default();
                        let korean = if prompt.contains(SECOND) {
                            SECOND_KO
                        } else {
                            KOREAN
                        };
                        axum::Json(serde_json::json!({ "content": korean }))
                    },
                ),
            );
            let (url, server) = serve_translator(app).await;
            install_translator(&url);
            let gate_after_translation = async {
                while turn.translated_cards() < 2 {
                    tokio::task::yield_now().await;
                }
                release(&turn.fifo).await;
            };
            tokio::join!(turn.recover_until_settled(), gate_after_translation);
            let delivered = messages(&turn.port);
            assert_eq!(
                delivered[0],
                (posted[0].0, format!("{THINKING_LABEL}{KOREAN}"))
            );
            assert_eq!(delivered[1].1, format!("{THINKING_LABEL}{SECOND_KO}"));
            assert_eq!(delivered[2].1, "Part one. Part two.");
            assert_eq!(turn.port.edits.load(Ordering::Relaxed), 2);
            assert_eq!(turn.effects.releases.get(), 1);
            turn.running.await.unwrap().unwrap();
            server.abort();
        },
        WAIT_CAP,
    )
    .await;
}

#[tokio::test]
async fn resumed_turn_settles_without_waiting_for_translation_or_reediting() {
    let _guard = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    await_within(
        async {
            let turn = resumed_turn(true).await;
            let posted = messages(&turn.port);
            assert_eq!(posted, [(posted[0].0, format!("{THINKING_LABEL}{KOREAN}"))]);
            assert_eq!(turn.port.edits.load(Ordering::Relaxed), 1);
            let (requested, mut requests) = tokio::sync::mpsc::unbounded_channel::<String>();
            let app = axum::Router::new().route(
                "/completion",
                axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
                    let requested = requested.clone();
                    async move {
                        let _ =
                            requested.send(body["prompt"].as_str().unwrap_or_default().to_owned());
                        std::future::pending::<axum::Json<serde_json::Value>>().await
                    }
                }),
            );
            let (url, server) = serve_translator(app).await;
            install_translator(&url);
            let mut seen = Vec::new();
            let gate_after_request = async {
                while !seen
                    .last()
                    .is_some_and(|prompt: &String| prompt.contains(SECOND))
                {
                    seen.push(requests.recv().await.unwrap());
                }
                release(&turn.fifo).await;
            };
            tokio::join!(turn.recover_until_settled(), gate_after_request);
            let delivered = messages(&turn.port);
            assert_eq!(delivered[0], posted[0]);
            assert_eq!(delivered[1].1, format!("{THINKING_LABEL}{SECOND}"));
            assert_eq!(delivered[2].1, "Part one. Part two.");
            assert_eq!(turn.port.edits.load(Ordering::Relaxed), 1);
            assert_eq!(turn.effects.releases.get(), 1);
            while let Ok(prompt) = requests.try_recv() {
                seen.push(prompt);
            }
            assert!(seen.iter().all(|prompt| !prompt.contains(ENGLISH)));
            turn.running.await.unwrap().unwrap();
            server.abort();
        },
        WAIT_CAP,
    )
    .await;
}
