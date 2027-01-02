use super::Plan;
use crate::services::agy_acp::relay::{
    Prefix, Record,
    launch::recorded_fixture::{Observation, TestRelay, snapshot},
    output,
};
use crate::services::tui_o::ownership::OwnershipGate;
use std::num::NonZeroU64;
use uuid::Uuid;

#[cfg(unix)]
#[tokio::test]
async fn inline_media_recorded_recovery_replays_one_foreground_input() {
    for mode in ["recover", "repeat", "output", "tool", "usage"] {
        recorded_budget(mode).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn inline_media_recorded_trajectory_stop_replays_without_profile() {
    recorded_budget("trajectory").await;
}

#[cfg(unix)]
#[tokio::test]
async fn inline_media_recorded_planner_progress_prevents_duplicate_delivery() {
    recorded_budget("reached").await;
}

#[cfg(unix)]
#[tokio::test]
async fn inline_media_model_refusal_leaves_a_resumable_fresh_session() {
    for mode in ["config", "unavailable"] {
        recorded_budget(mode).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn first_turn_error_step_names_the_limit_and_its_kst_reset() {
    recorded_budget("quota").await;
}

#[cfg(unix)]
#[tokio::test]
async fn restarted_delivery_names_this_turns_limit_and_its_kst_reset() {
    recorded_budget("quota-restart").await;
}

#[cfg(unix)]
#[tokio::test]
async fn restarted_delivery_omits_the_previous_turns_limit() {
    recorded_budget("quota-stale").await;
}

fn limit_notice(relay: &TestRelay) -> String {
    let prompt = snapshot(relay, relay.key);
    let reset = prompt.terminal_at.unwrap() + chrono::Duration::seconds(523_000);
    reset
        .with_timezone(&chrono_tz::Asia::Seoul)
        .format("재설정 시각은 %Y-%m-%d %H:%M:%S KST이에요.")
        .to_string()
}

async fn recorded_budget(mode: &str) {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let program = root.path().join("agy");
    std::fs::write(&program, r#"#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys
sys.stdout.reconfigure(line_buffering=True)
mode = os.environ["MODE"]
folder = pathlib.Path.home() / ".gemini/antigravity-acp/conversations"
folder.mkdir(parents=True, exist_ok=True)
session = "7c9e6679-7425-40de-944b-e07fc1f90ae7"
for line in sys.stdin:
    frame = json.loads(line)
    method = frame["method"]
    response = dict(jsonrpc="2.0", id=frame["id"])
    if method == "initialize":
        result = dict(protocolVersion=1, agentCapabilities=dict(sessionCapabilities=dict(resume={})))
    elif method == "session/resume":
        assert frame["params"]["sessionId"] == session
        result = dict(configOptions=[dict(id="model", type="select", currentValue="flash", options=[dict(value="flash")])])
    elif method == "session/set_config_option":
        print(json.dumps(dict(**response, error=dict(code=-32602, message="config refused"))))
        continue
    elif method == "session/new":
        session = "7c9e6679-7425-40de-944b-e07fc1f90ae8"
        models = [dict(value="default")] if mode == "unavailable" else [dict(value="default"), dict(value="flash")]
        result = dict(sessionId=session, configOptions=[dict(id="model", type="select",
            currentValue="default", options=models)])
    else:
        assert method == "session/prompt" and frame["params"]["sessionId"] == session
        assert frame["params"]["prompt"][0]["text"] == "original"
        progress = dict(
            output=dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="partial")),
            tool=dict(sessionUpdate="tool_call_update", toolCallId="exec", kind="execute", status="in_progress"),
            usage=dict(sessionUpdate="usage_update", used=1, size=2),
        ).get(mode)
        if progress:
            print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId=session, update=progress))))
        if session.endswith("7") and mode in ("trajectory", "reached"):
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, ?, ?)", (17 if mode == "trajectory" else 15,
                    b"exceeds remaining inline media budget" if mode == "trajectory" else b"planner"))
            if mode == "trajectory":
                print(json.dumps(dict(**response, result=dict(stopReason="end_turn"))))
                continue
        if session.endswith("7") or mode == "repeat":
            print(json.dumps(dict(**response, error=dict(code=-32000, message="request inline media budget exceeded"))))
            continue
        if mode.startswith("quota") and not (folder / (session + ".db")).exists():
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, 17, ?)",
                    (b"RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 145h16m40s",))
        if mode == "safety":
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, 17, ?)",
                    (b"A response attempt was blocked by content safety filters",))
            print(json.dumps(dict(**response, result=dict(stopReason="end_turn"))))
            continue
        print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId=session,
            update=dict(sessionUpdate="tool_call", toolCallId="exec", kind="execute", title="ls", status="completed")
                if mode == "quota-tool" else
                dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="answer"))))))
        result = dict(stopReason="end_turn")
    print(json.dumps(dict(**response, result=result)))
"#).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut relay = TestRelay::start(
        root.path(),
        &crate::services::agy_acp::Launch {
            program,
            resolution: None,
            args: crate::services::agy_acp::ACP_ARGS
                .map(str::to_owned)
                .to_vec(),
            cwd: root.path().into(),
            env: vec![
                ("HOME".into(), root.path().to_str().unwrap().into()),
                ("MODE".into(), mode.into()),
            ],
            unset_env: vec!["GEMINI_HOME".into(), "GEMINI_CLI_HOME".into()],
        },
    );
    let answered = matches!(mode, "recover" | "trajectory" | "quota");
    let gate = OwnershipGate::default();
    let progressed = matches!(mode, "output" | "tool" | "usage" | "reached");
    let mut request = relay.request(None);
    let quota = mode.starts_with("quota");
    request.resume = (!quota && mode != "safety").then_some("7c9e6679-7425-40de-944b-e07fc1f90ae7");
    if matches!(mode, "config" | "unavailable") {
        use crate::services::agy_acp::relay::launch::{PromptFailure, prompt_recorded};
        let epoch = gate.acquired();
        let mut seen = Observation {
            recover: true,
            ..Default::default()
        };
        request.model = Some("flash");
        let failure = prompt_recorded(&relay.launch, request, (&gate, epoch), &mut seen).await;
        let expected = if mode == "config" {
            "config refused"
        } else {
            "'flash' is unavailable"
        };
        assert!(
            matches!(&failure, Err(PromptFailure::Held(why)) if why.contains(expected)),
            "{failure:?}"
        );
        relay.reattach();
        let saved = seen.bound.clone().unwrap();
        let mut next = relay.request(None);
        next.key.id = NonZeroU64::new(20).unwrap();
        next.key.nonce = Uuid::new_v4();
        next.resume = Some(&saved);
        next.model = Some("default");
        prompt_recorded(&relay.launch, next, (&gate, epoch), &mut seen)
            .await
            .unwrap();
        assert_eq!(seen.terminal.as_deref(), Some("answer"));
        return;
    }
    if matches!(mode, "quota-restart" | "quota-stale") {
        use crate::services::chat::agy_delivery::recovery_tests::restarted_footer;
        let mut seen = Observation::default();
        let limited = restarted_footer(root.path(), &relay.launch, request, &mut seen).await;
        let notice = limit_notice(&relay);
        assert!(limited.contains(&notice), "{notice}: {limited}");
        if mode == "quota-restart" {
            return;
        }
        relay.reattach();
        relay.key.id = NonZeroU64::new(20).unwrap();
        relay.key.nonce = Uuid::new_v4();
        let saved = seen.bound.clone();
        let mut next = relay.request(None);
        next.resume = saved.as_deref();
        let clean = restarted_footer(root.path(), &relay.launch, next, &mut seen).await;
        assert!(!clean.contains("오류"), "{clean}");
        return;
    }
    let dir = relay.launch.dir();
    let header = relay.launch.header();
    crate::services::chat::agy_delivery::recovery_tests::check_recovered_delivery(
        root.path(),
        &relay.launch,
        request,
        &gate,
        answered,
    )
    .await;
    if quota || mode == "safety" {
        let channel = relay.key.destination.get();
        let states =
            crate::services::tui_o::store::agy_delivery::survey(root.path(), channel).unwrap();
        let footer = Plan::restore(&states[0]).unwrap().footer.payload;
        assert!(footer.starts_with("-# 답변 실행 실패"), "{footer}");
        let notice = if quota {
            limit_notice(&relay)
        } else {
            "\n안전 검토로 답변이 멈췄어요. 요청 내용을 고쳐서 다시 보내 주세요.".to_owned()
        };
        assert!(footer.contains(&notice), "{notice}: {footer}");
        assert!(!footer.contains("clear"), "{footer}");
        assert!(!footer.contains("다시 시도"), "{footer}");
        let sealed = serde_json::to_value(&states[0]).unwrap();
        let body = sealed["recorded"]["terminal"]["Done"]["body"].as_str();
        assert_eq!(body, answered.then_some("answer"));
        return;
    }
    if mode == "trajectory" {
        std::fs::rename(root.path().join(".gemini"), root.path().join("offline")).unwrap();
    }
    let replay = output::recorded_prompt(dir, header, relay.key)
        .unwrap()
        .unwrap();
    if answered {
        assert_eq!(replay.output.body, "answer");
    } else {
        assert!(matches!(
            replay.terminal,
            Some((_, output::RecordedTerminal::Refused))
        ));
    }
    assert_eq!(
        replay.conversation.to_string(),
        if progressed {
            "7c9e6679-7425-40de-944b-e07fc1f90ae7"
        } else {
            "7c9e6679-7425-40de-944b-e07fc1f90ae8"
        }
    );
    assert_eq!(
        relay.accepted("session/prompt"),
        if progressed { 1 } else { 2 }
    );
    let mut prefix = Prefix::open(dir, header).unwrap();
    let end = prefix.durable_end().unwrap();
    let mut inputs = 0;
    while let Some(entry) = prefix.next_until(end).unwrap() {
        if matches!(entry.record, Record::Intent { body, .. } if body["kind"] == "foreground_prompt")
        {
            inputs += 1;
        }
    }
    assert_eq!(inputs, 1);
}

#[cfg(unix)]
#[tokio::test]
async fn steered_inputs_appear_in_live_and_saved_transcripts_with_immediate_origin_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::agy_acp::dialect::Dialect;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let runtime = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(8).await;
    sqlx::raw_sql(
        r#"CREATE FUNCTION require_agy_result() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
               IF (SELECT count(*) FROM session_transcripts, jsonb_array_elements(events_json) e
                   WHERE turn_id = NEW.turn_id AND e @> '{"kind":"result","is_error":false}') <> 1
               THEN RAISE EXCEPTION 'expected one result before completing %', NEW.turn_id; END IF;
               RETURN NEW;
           END $$;
           CREATE TRIGGER require_agy_result BEFORE INSERT OR UPDATE ON turns
           FOR EACH ROW WHEN (NEW.terminal_outcome = 'completed') EXECUTE FUNCTION require_agy_result()"#,
    )
    .execute(&pool)
    .await
    .unwrap();

    for (dialect, channel, thread) in [
        (Dialect::Claude, 940_000_000_013_323, false),
        (Dialect::Agy, 940_000_000_013_350, true),
        (Dialect::Codex, 940_000_000_013_370, false),
    ] {
        await_within(
            verify_steered_transcript_case(&pool, runtime.path(), dialect, channel, thread),
            WAIT_CAP,
        )
        .await;
    }

    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
struct SteerPeer {
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
    session: &'static str,
}

#[cfg(unix)]
impl SteerPeer {
    async fn start(
        root: &std::path::Path,
        relay_dir: &std::path::Path,
        dialect: crate::services::agy_acp::dialect::Dialect,
        channel: u64,
        parent: u64,
    ) -> (TestRelay, Self) {
        use crate::services::agy_acp::dialect::Dialect;
        const PIPE: &str = "import socket,sys,threading\ns=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)\ns.connect('fake-acp')\ndef f():\n for l in sys.stdin.buffer:s.sendall(l)\n s.shutdown(socket.SHUT_WR)\nthreading.Thread(target=f,daemon=True).start()\nfor r in s.makefile('rb'):sys.stdout.buffer.write(r);sys.stdout.buffer.flush()\n";
        let listener = tokio::net::UnixListener::bind(relay_dir.join("fake-acp")).unwrap();
        let mut plan = TestRelay::plan();
        plan.logical_channel = parent;
        plan.owner.channel_id = channel.to_string();
        plan.owner.provider = dialect.id().into();
        plan.owner.logical_key = format!("AgentDesk-{}-{channel}", dialect.id());
        plan.owner.runtime_root = root.display().to_string();
        let mut relay = TestRelay::start_approved(
            relay_dir,
            &crate::services::agy_acp::Launch {
                program: "python3".into(),
                args: vec!["-u".into(), "-c".into(), PIPE.into()],
                resolution: None,
                cwd: relay_dir.into(),
                env: Vec::new(),
                unset_env: Vec::new(),
            },
            plan,
            None,
        );
        relay.key.id = NonZeroU64::new(channel + 100).unwrap();
        let (input, write) = listener.accept().await.unwrap().0.into_split();
        let session = if dialect == Dialect::Codex {
            "019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77"
        } else {
            "7c9e6679-7425-40de-944b-e07fc1f90ae7"
        };
        (
            relay,
            Self {
                lines: tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(input)),
                write,
                session,
            },
        )
    }

    async fn next_frame(&mut self) -> serde_json::Value {
        serde_json::from_str(&self.lines.next_line().await.unwrap().unwrap()).unwrap()
    }

    async fn send(&mut self, frame: serde_json::Value) {
        use tokio::io::AsyncWriteExt;
        let mut bytes = serde_json::to_vec(&frame).unwrap();
        bytes.push(b'\n');
        self.write.write_all(&bytes).await.unwrap();
    }

    async fn open(&mut self, dialect: crate::services::agy_acp::dialect::Dialect) -> u64 {
        use crate::services::agy_acp::dialect::Dialect;
        use serde_json::json;
        let init = self.next_frame().await;
        assert_eq!(init["method"], "initialize");
        let (name, mode) = match dialect {
            Dialect::Agy => ("antigravity", "default"),
            Dialect::Claude => ("@agentclientprotocol/claude-agent-acp", "bypassPermissions"),
            Dialect::Codex => ("@agentclientprotocol/codex-acp", "agent-full-access"),
        };
        self.send(
            json!({"jsonrpc":"2.0","id":init["id"],"result":{"protocolVersion":1,
            "agentInfo":{"name":name},
            "agentCapabilities":{"sessionCapabilities":{"resume":{},"systemPrompt":{}}}}}),
        )
        .await;
        let opened = self.next_frame().await;
        assert_eq!(opened["method"], "session/new");
        self.send(
            json!({"jsonrpc":"2.0","id":opened["id"],"result":{"sessionId":self.session,
            "configOptions":[{"id":"mode","currentValue":mode}]}}),
        )
        .await;
        let prompt = self.next_frame().await;
        assert_eq!(prompt["method"], "session/prompt");
        prompt["id"].as_u64().unwrap()
    }

    async fn reply(&mut self, id: impl Into<serde_json::Value>, result: serde_json::Value) {
        self.send(serde_json::json!({"jsonrpc":"2.0","id":id.into(),"result":result}))
            .await;
    }

    async fn refuse(&mut self, id: impl Into<serde_json::Value>) {
        self.send(serde_json::json!({"jsonrpc":"2.0","id":id.into(),
            "error":{"code":-32002,"message":"refused"}}))
            .await;
    }

    async fn say(&mut self, text: &str) {
        self.send(
            serde_json::json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":self.session,"update":{"sessionUpdate":"agent_message_chunk",
            "messageId":"m1","content":{"type":"text","text":text}}}}),
        )
        .await;
    }

    async fn end(&mut self, id: u64) {
        self.reply(id, serde_json::json!({"stopReason": "end_turn"}))
            .await;
    }
}

#[cfg(unix)]
fn framed_steering_input(channel: u64, message: u64, body: &str) -> (String, Option<String>) {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    let frame =
        crate::services::chat::input::input_payload::steering_frame("discord", 77, "Alice", body);
    let item = crate::services::chat::mailbox_ops::soft_input(
        MessageId::new(message),
        UserId::new(77),
        body.into(),
        None,
        Some("discord"),
        None,
    );
    let saved = super::projection::save_steering(ChannelId::new(channel), &frame, &item);
    (frame, saved)
}

#[cfg(unix)]
async fn offer_streaming(
    seat: &crate::services::agy_acp::recorded_steering::Active,
    peer: &mut SteerPeer,
    pool: &sqlx::PgPool,
    (token, channel, msg, body): (&str, u64, u64, &str),
    outcome: Option<&str>,
    expected: crate::services::agy_acp::recorded_steering::SteeringOffer,
) {
    let (input, saved) = framed_steering_input(channel, msg, body);
    let mut offer = Box::pin(seat.offer(
        pool,
        token,
        msg,
        (input.clone(), saved),
        |action| {
            action();
            true
        },
        |_, _, _| Ok(()),
    ));
    let frame = tokio::select! {
        early = &mut offer => panic!("{body} steer not sent: {early:?}"),
        frame = peer.next_frame() => frame,
    };
    assert_eq!(frame["method"], "_session/steering");
    assert_eq!(frame["params"]["sessionId"], peer.session);
    assert_eq!(frame["params"]["prompt"][0]["text"], input);
    match outcome {
        Some(value) => {
            peer.reply(frame["id"].clone(), serde_json::json!({"outcome": value}))
                .await
        }
        None => peer.refuse(frame["id"].clone()).await,
    }
    assert_eq!(offer.await, expected);
}

#[cfg(unix)]
async fn wait_write_results(relay: &TestRelay, min_accepted: usize) {
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    poll_within(
        async || {
            let mut prefix = Prefix::open(relay.launch.dir(), relay.launch.header())
                .map_err(|e| e.to_string())?;
            let end = prefix.durable_end().map_err(|e| e.to_string())?;
            let mut pending = std::collections::BTreeSet::new();
            let mut accepted = 0usize;
            while let Some(entry) = prefix.next_until(end).map_err(|e| e.to_string())? {
                match entry.record {
                    Record::Accepted { .. } => {
                        accepted += 1;
                        pending.insert(entry.span.start);
                    }
                    Record::WriteResult { accepted_start, .. } => {
                        pending.remove(&accepted_start);
                    }
                    _ => {}
                }
            }
            (accepted >= min_accepted && pending.is_empty())
                .then_some(())
                .ok_or_else(|| "relay write results pending".into())
        },
        WAIT_CAP / 2,
        "relay write results durable",
    )
    .await
    .unwrap();
}

#[cfg(unix)]
async fn verify_steered_transcript_case(
    pool: &sqlx::PgPool,
    root: &std::path::Path,
    dialect: crate::services::agy_acp::dialect::Dialect,
    channel: u64,
    thread: bool,
) {
    use super::{
        LiveReplay, Projection, TranscriptMetadata, TranscriptSource, TurnLease, finish_recorded,
        projection::AgyProjection,
        recovery_tests::{Delivery, Wire},
    };
    use crate::services::agy_acp::dialect::Dialect;
    use crate::services::agy_acp::recorded_steering::{SteeringOffer, active_for};
    use crate::services::agy_acp::relay::launch::{
        prompt_recorded,
        recorded_fixture::{Seen, snapshot},
    };
    use crate::services::agy_acp::steering;
    use crate::services::chat::{
        make_shared_data_for_tests_with_storage, shared_state::RegistryPorts,
        status::HealthRegistry,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use adk_runtime::services::transcript_view::{
        TranscriptEventsMode, TranscriptListOptions, TurnOrigin, list_transcripts_page_pg,
    };
    use std::sync::Arc;

    let relay_dir = tempfile::tempdir_in(root).unwrap();
    let _agy_steering =
        (!dialect.streams()).then(crate::services::agy_acp::relay::steering_tests::enable);
    let parent = if thread { channel - 1 } else { channel };
    let (relay, mut peer) =
        SteerPeer::start(root, relay_dir.path(), dialect, channel, parent).await;
    let owner = &relay.launch.plan().owner;
    let header = relay.launch.header();
    let session = format!(
        "{}/{}/{}:{}",
        owner.provider, owner.discord_token_hash, owner.owner_node, owner.logical_key
    );
    let channel_text = channel.to_string();
    let agent_id = format!("worker-{}-{channel}", dialect.id());
    crate::db::agents::insert_agent_channels_for_tests(pool, &agent_id, Some(&channel_text), None)
        .await;
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, status, identity_kind, channel_id,
                 discord_token_hash, instance_id, active_turn_nonce, hosted_execution)
         VALUES ($1, $2, $3, 'turn_active', 'discord_channel', $4, $5, $6, $7,
                 jsonb_build_object('execution_nonce', $8::text))",
    )
    .bind(&session)
    .bind(&agent_id)
    .bind(dialect.id())
    .bind(&channel_text)
    .bind(&owner.discord_token_hash)
    .bind(header.owner_node.as_deref())
    .bind(relay.key.nonce.to_string())
    .bind(header.execution_nonce.simple().to_string())
    .execute(pool)
    .await
    .unwrap();

    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = dialect.provider();
    data.set_token_hash_for_test(&owner.discord_token_hash);
    data.receiver_gate = crate::services::tui_o::ownership::gate(dialect.id());
    let gate = data.receiver_gate.clone();
    let epoch = gate.acquired();
    crate::services::chat::finish::native_prepare::fixtures::activate(&shared, root);
    let projection = AgyProjection(shared.clone());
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

    let started = chrono::Utc::now();
    let initial_text = if thread {
        "thread start"
    } else {
        "first question"
    };
    let joined_text = if thread {
        "thread follow-up"
    } else {
        "added detail"
    };
    let expected_user = format!("{initial_text}\n\n{joined_text}");
    let source = TranscriptSource {
        resumed: Vec::new(),
        typing_bot: None,
        session_key: session,
        logical_channel: parent,
        channel_name: None,
        dispatch_id: None,
        user_text: initial_text.into(),
        started_at: started.to_rfc3339(),
        channel_context: true,
        prompt_context: None,
        default_usage_profile: false,
        usage_profile_id: None,
        person_wrote: true,
    };
    let execution = header.execution_nonce;
    let lease = TurnLease {
        key: relay.key,
        revision: NonZeroU64::MIN,
    };
    let mut live = LiveReplay::reserve_recorded(
        root,
        &gate,
        epoch,
        lease,
        (execution, &[], Some(&source)),
        None,
    )
    .unwrap();
    {
        let mut seen = Seen(|prompt: &output::RecordedPrompt| {
            live.capture(root, &prompt.output, prompt.terminal.as_ref())
                .unwrap();
        });
        let drive = prompt_recorded(
            &relay.launch,
            relay.request(None),
            (&gate, epoch),
            &mut seen,
        );
        let (done, ()) = tokio::join!(drive, async {
            let prompt_id = peer.open(dialect).await;
            let seat = poll_within(
                async || {
                    let ready = output::recorded_prompt(
                        relay.launch.dir(),
                        relay.launch.header(),
                        relay.key,
                    )
                    .map_err(|e| e.to_string())?
                    .is_some();
                    active_for(channel, dialect.id())
                        .filter(|_| ready)
                        .ok_or_else(|| "seat or foreground write result pending".into())
                },
                WAIT_CAP / 2,
                "steering seat and foreground prompt durable",
            )
            .await
            .unwrap();
            let token = owner.discord_token_hash.as_str();
            match dialect {
                Dialect::Claude => {
                    offer_streaming(
                        &seat,
                        &mut peer,
                        pool,
                        (token, channel, channel + 101, joined_text),
                        Some("injected"),
                        SteeringOffer::Joined,
                    )
                    .await;
                    offer_streaming(
                        &seat,
                        &mut peer,
                        pool,
                        (token, channel, channel + 102, "declined text"),
                        Some("promptRequired"),
                        SteeringOffer::Queue,
                    )
                    .await;
                    offer_streaming(
                        &seat,
                        &mut peer,
                        pool,
                        (token, channel, channel + 103, "refused text"),
                        None,
                        SteeringOffer::Joined,
                    )
                    .await;
                }
                Dialect::Codex => {
                    offer_streaming(
                        &seat,
                        &mut peer,
                        pool,
                        (token, channel, channel + 101, "unproven text"),
                        Some("injected"),
                        SteeringOffer::Joined,
                    )
                    .await;
                    offer_streaming(
                        &seat,
                        &mut peer,
                        pool,
                        (token, channel, channel + 102, joined_text),
                        Some("startedNewTurn"),
                        SteeringOffer::Joined,
                    )
                    .await;
                }
                Dialect::Agy => {
                    let allow = |action: &mut dyn FnMut()| {
                        action();
                        true
                    };
                    assert_eq!(
                        seat.offer(
                            pool,
                            token,
                            channel + 101,
                            framed_steering_input(channel, channel + 101, joined_text),
                            allow,
                            |_, _, _| Ok(())
                        )
                        .await,
                        SteeringOffer::Joined
                    );
                    let joined_frame = peer.next_frame().await;
                    assert_eq!(joined_frame["method"], "session/prompt");
                    assert_eq!(
                        seat.offer(
                            pool,
                            token,
                            channel + 102,
                            framed_steering_input(channel, channel + 102, "refused text"),
                            allow,
                            |_, _, _| Ok(())
                        )
                        .await,
                        SteeringOffer::Joined
                    );
                    let refused_frame = peer.next_frame().await;
                    peer.reply(
                        joined_frame["id"].clone(),
                        serde_json::json!({"stopReason": "end_turn"}),
                    )
                    .await;
                    peer.refuse(refused_frame["id"].clone()).await;
                }
            }
            let expected_accepted = 3 + match dialect {
                Dialect::Claude => 3,
                Dialect::Agy | Dialect::Codex => 2,
            };
            wait_write_results(&relay, expected_accepted).await;
            peer.say("working").await;
            let current = poll_within(
                async || {
                    let (turns, err) = registry.live_turns(&shared.provider, channel, None).await;
                    if let Some(err) = err {
                        return Err(err);
                    }
                    let [turn] = turns.as_slice() else {
                        return Err(format!("expected 1 live turn, got {}", turns.len()));
                    };
                    turn.turn
                        .assistant_message
                        .contains("working")
                        .then_some(turns)
                        .ok_or_else(|| "live progress pending".into())
                },
                WAIT_CAP / 2,
                "live transcript catches up past steered responses",
            )
            .await
            .unwrap()
            .pop()
            .unwrap();
            assert_eq!(current.turn.user_message, expected_user);
            assert_eq!(current.turn.user_message.matches(joined_text).count(), 1);
            for forbidden in ["[User:", "declined text", "refused text", "unproven text"] {
                assert!(
                    !current.turn.user_message.contains(forbidden),
                    "{forbidden}"
                );
            }
            assert_eq!(current.turn.origin, Some(TurnOrigin::Human));
            if thread {
                assert!(
                    registry
                        .live_turns(&shared.provider, parent, None)
                        .await
                        .0
                        .is_empty()
                );
            }
            peer.say(" final").await;
            peer.end(prompt_id).await;
        });
        done.unwrap();
    }

    if dialect == Dialect::Codex {
        return;
    }
    let recorded = snapshot(&relay, relay.key);
    let steered = projection.steering(&recorded).await.unwrap();
    let plan = live
        .seal(
            &recorded,
            Some((started, chrono::Utc::now())),
            steered,
            None,
        )
        .unwrap();
    drop(live);
    let turn_id = crate::db::turns::discord_turn_id(channel, relay.key.id.get());
    let list_opts = || TranscriptListOptions {
        limit: 8,
        channel_id: Some(&channel_text),
        q: None,
        before: None,
        events: TranscriptEventsMode::Full,
    };

    let mut blocker = pool.begin().await.unwrap();
    steering::input_fence(&mut blocker, &channel_text)
        .await
        .unwrap();
    let mut notices = sqlx::postgres::PgListener::connect_with(pool)
        .await
        .unwrap();
    notices.listen("adk_dashboard").await.unwrap();
    let wire = Wire::default();
    let (finished, ()) = tokio::join!(
        finish_recorded(root, &gate, epoch, &plan, &wire, &Delivery, &projection),
        async {
            poll_within(
                async || {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
                    )
                    .fetch_one(pool)
                    .await
                    .map_err(|e| e.to_string())?;
                    waiting
                        .then_some(())
                        .ok_or_else(|| "confirm_delivery waiting on input_fence".into())
                },
                WAIT_CAP / 2,
                "confirm_delivery reaches input_fence",
            )
            .await
            .unwrap();
            let before = list_transcripts_page_pg(pool, &agent_id, list_opts())
                .await
                .unwrap();
            assert!(
                before.transcripts.is_empty(),
                "transcript exposed before turns.consumed_origin_ids committed"
            );
            blocker.commit().await.unwrap();
        }
    );
    assert!(finished.unwrap());
    await_within(
        async {
            loop {
                let payload: serde_json::Value =
                    serde_json::from_str(notices.recv().await.unwrap().payload()).unwrap();
                if payload["topic"] == "turn"
                    && payload["id"] == turn_id
                    && payload["hint"]["running"] == false
                {
                    break;
                }
            }
        },
        WAIT_CAP / 2,
    )
    .await;

    let first_read = list_transcripts_page_pg(pool, &agent_id, list_opts())
        .await
        .unwrap();
    assert_eq!(first_read.transcripts.len(), 1);
    let stored = &first_read.transcripts[0];
    assert_eq!(stored.turn_id, turn_id);
    assert_eq!(stored.origin, Some(TurnOrigin::Human));
    assert_eq!(stored.user_message, expected_user);
    assert_eq!(stored.user_message.matches(joined_text).count(), 1);
    for forbidden in ["[User:", "declined text", "refused text"] {
        assert!(!stored.user_message.contains(forbidden), "{forbidden}");
    }
    assert_eq!(stored.assistant_message, "working final");
    let (remaining, live_err) = registry.live_turns(&shared.provider, channel, None).await;
    assert_eq!(live_err, None);
    assert!(remaining.is_empty());

    if dialect == Dialect::Agy {
        let stamp = plan.stamp().recorded;
        projection
            .confirm_delivery(
                lease,
                (execution, &[], Some(&source)),
                plan.outcome(),
                plan.done_body(),
                (&stamp.steered, plan.fingerprint),
                (stamp.usage, TranscriptMetadata::recorded(stamp)),
            )
            .await
            .unwrap();
        let after_retry = list_transcripts_page_pg(pool, &agent_id, list_opts())
            .await
            .unwrap();
        assert_eq!(after_retry.transcripts.len(), 1);
        assert_eq!(after_retry.transcripts[0].user_message, expected_user);
        assert_eq!(after_retry.transcripts[0].origin, Some(TurnOrigin::Human));
    }
}
