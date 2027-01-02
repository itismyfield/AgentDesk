use super::super::*;
use super::*;
use crate::config::session_hosts::{ForcedSessionHosts, force_config_for_test};
use crate::db::dispatched_sessions::hosted_execution::http_force::clear_after_retirement_pg;
use crate::services::agy_acp::dialect::Dialect;
use crate::services::agy_acp::lifecycle_tests::{alive, pid_file};
use crate::services::agy_acp::relay::{
    Header, Prefix, Record,
    launch::{
        RecordedObserver, RecordedRequest, Screen, prompt_on,
        recorded_fixture::{Seen, TestRelay},
        recorded_state, serve,
    },
    output::{RecordedPrompt, RecordedTerminal, StopReason, recorded_prompt},
    retire_quiet, steering_tests,
};
use crate::services::agy_acp::{ProviderTurnRequest, ToolPolicy};
use crate::services::chat::agy_delivery::producer::hosted_screen;
use crate::services::chat::agy_delivery::projection::AgyProjection;
use crate::services::chat::agy_delivery::relay_tests::streams::{
    Busy, send_people, switch_ai, wait_behind,
};
use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
use crate::services::chat::runtime_store::channel_prefs::{change_surface, restore_direct_mode};
use crate::services::claude_command::ClaudeBinary;
use crate::services::hosted_launch::retire;
use crate::services::provider::CancelToken;
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::session_host::registry::{
    self,
    session_core_rig_tests::{CoreSession, FakeCore, World, boot_config},
};
use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
use crate::services::session_host::terminal_choice::{Mode, end_switch, note_live};
use crate::services::session_host::thread_host::{DIRECT_FOR_TEST, begin_move};
use crate::services::tui_o::store::agy_delivery::survey;
use crate::services::tui_o::store::tool_card_switch::Level;
use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override, ownership};
use std::os::unix::fs::PermissionsExt;
use tokio::task::AbortHandle;

const CHANNEL: u64 = 1_479_671_299_176_000_000;

const AGY: &str = r#"#!/bin/sh
[ "$1" = acp ] || { echo 1.0.0; exit 0; }
sid=7c9e6679-7425-40de-944b-e07fc1f90ae7
say() {
  printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$sid" "$1"
}
done_with() {
  printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"end_turn"}}\n' "$1"
}
IFS= read -r line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"resume":{}}}}}'
IFS= read -r line
if test -S "${0%/*}/needs-login"; then
  exec python3 -c 'import json, socket, sys
with socket.socket(socket.AF_UNIX) as gate:
    gate.connect(sys.argv[1])
    error = {"code": -32000, "message": "Authentication required"}
    print(json.dumps({"jsonrpc": "2.0", "id": 2, "error": error}), flush=True)
    gate.recv(1)' "${0%/*}/needs-login"
fi
if test -f "${0%/*}/resume-id"; then
  sid=$(cat "${0%/*}/resume-id")
  exec 3<"${0%/*}/.gemini/antigravity-cli/brain/$sid"
fi
printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"%s"}}\n' "$sid"
IFS= read -r line
say initial
done_with 3
case "$line" in
  *asks-later*) printf '{"jsonrpc":"2.0","id":"late","method":"session/request_permission","params":{"sessionId":"%s","toolCall":{"kind":"switch_mode","toolCallId":"exit"},"options":[{"kind":"allow_once","optionId":"implement_plan"}]}}\n' "$sid" ;;
  *talks-later*) say 'on its own' ;;
  *leaves-tool*) sleep 600 >/dev/null 2>&1 & echo $! > "${0%/*}/tool.pid" ;;
  *exits-first*)
    sleep 600 </dev/null >/dev/null 2>&1 &
    echo $! > "${0%/*}/tool.pid"
    exit 0 ;;
  *leaves-server*)
    python3 -c 'import os,socket,sys,time,pathlib; os.setsid(); s=socket.socket(); s.bind(("127.0.0.1",0)); s.listen(); pathlib.Path(sys.argv[1]).write_text(str(os.getpid())+"\n"); time.sleep(600)' "${0%/*}/tool.pid" </dev/null >/dev/null 2>&1 & ;;
esac
while IFS= read -r line; do
  case "$line" in
    *session/prompt*)
      case "$line" in
        *stop-at-permission*)
          printf '{"jsonrpc":"2.0","id":"subagent","method":"session/request_permission","params":{"sessionId":"%s","toolCall":{"kind":"execute","toolCallId":"child"},"options":[{"kind":"allow_once","optionId":"allow"}]}}\n' "$sid"
          while IFS= read -r next; do
            case "$next" in *session/cancel*) break ;; esac
          done
          printf '{"jsonrpc":"2.0","id":%s,"result":{"stopReason":"cancelled"}}\n' "$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
          continue ;;
        *footer-line*)
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"config_option_update","configOptions":[{"id":"model","type":"select","currentValue":"gemini-3.8-pro","options":[{"value":"gemini-3.8-pro","name":"Gemini 3.8 Pro"}]}]}}}\n' "$sid"
          say 'asked for'
          done_with "$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
          say 'on its own'
          continue ;;
        *runs-silently*)
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"tool_call","toolCallId":"call","title":"pwd","kind":"execute","status":"in_progress"}}}\n' "$sid"
          while [ -s "${0%/*}/hold" ]; do sleep 0.01; done
          printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed"}}}\n' "$sid"
          say 'after the command' ;;
        *pauses*)
          say 'before the pause'
          while [ -s "${0%/*}/hold" ]; do sleep 0.01; done
          say 'after the pause' ;;
        *) say delivered ;;
      esac
      done_with "$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')" ;;
  esac
done
"#;

const CLI: &str = "#!/bin/sh\necho 9.9.9\n";

const ADAPTER: &str = r#"#!/usr/bin/env python3
import json, os, sys, time

root = os.path.abspath(__file__).split("/acp-agents/")[0]
codex = sys.argv[0].endswith("codex-acp")
name = "@agentclientprotocol/" + ("codex-acp" if codex else "claude-agent-acp")
access = "agent-full-access" if codex else "bypassPermissions"
stdin = open(0, "rb", buffering=0, closefd=False)

def at(name):
    return os.path.join(root, name)

def order(name):
    try:
        with open(at(name)) as kept:
            return kept.read()
    except FileNotFoundError:
        return ""

def send(**frame):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **frame}) + "\n")
    sys.stdout.flush()

def update(sessionUpdate, **fields):
    change = {"sessionUpdate": sessionUpdate, **fields}
    send(method="session/update", params={"sessionId": session, "update": change})

def say(text, kind="agent_message_chunk"):
    update(kind, content={"type": "text", "text": text})

def answer(text):
    if text.startswith("recall"):
        say("previous: " + (order(session) or "empty"))
    elif text == "runs-silently":
        update("tool_call", toolCallId="call", title="pwd", kind="execute", status="in_progress")
        while order("hold"):
            time.sleep(0.01)
        update("tool_call_update", toolCallId="call", status="completed")
        say("after the command")
    elif text.startswith("pauses"):
        if text == "pauses until hangup":
            import signal
            def close(*_):
                send(id=frame["id"], result={"stopReason": "cancelled"})
                sys.exit(0)
            signal.signal(signal.SIGTERM, close)
        say("before the pause")
        update("tool_call", toolCallId="call", title="pwd", kind="execute", status="in_progress")
        while order("hold"):
            time.sleep(0.01)
        update("tool_call_update", toolCallId="call", status="completed")
        say("after the pause")
    elif text == "footer-line":
        model = {"value": "gpt-5", "name": "GPT-5"} if codex else {
            "value": "default", "name": "Default (recommended)", "description": "Opus 5.6"}
        update("config_option_update", configOptions=[
            {"id": "model", "type": "select", "currentValue": model["value"], "options": [model]}])
        if not codex:
            reset = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 172800))
            send(method="quota/status_update", params={"pools": [{"poolId": "plan", "meters": [
                {"meterId": "seven_day", "usedPercent": 37, "resetsAt": reset}]}]})
        say("asked for")
    elif text.startswith("{"):
        update(**json.loads(text))
        say("noted")
    elif text.startswith("indents"):
        say("pondering", "agent_thought_chunk")
        say("x" * 1900 + "\n    " + "y" * 300)
    else:
        say("answer to " + text)

while line := stdin.readline():
    frame = json.loads(line)
    method, params = frame.get("method"), frame.get("params") or {}
    result, fault = {}, ""
    if method == "initialize":
        support = {"sessionCapabilities": {"resume": {}, "systemPrompt": {}}}
        agent = {"name": name, "version": "1.0.0"}
        result = {"protocolVersion": 1, "agentInfo": agent, "agentCapabilities": support}
    elif method in ("session/new", "session/resume"):
        refused = order("refuse") if method == "session/resume" else ""
        if refused:
            send(id=frame["id"], error=json.loads(refused))
            continue
        result = {"configOptions": [{"id": "mode", "currentValue": access}]}
        session = params.get("sessionId")
        if method == "session/new":
            with open(at("opened"), "a") as opened:
                opened.write(".")
            version = "7c11" if codex else "4c11"
            session = "019b0a2c-7a3e-%s-8b52-3f1e0d9c4a%02d" % (version, len(order("opened")))
            result["sessionId"] = session
        fault = order("fault")
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        with open(at("prompts"), "a") as prompts:
            prompts.write(text[:20] + "\n")
        rejected = {"expired-login": (-32000, "Authentication required"),
                    "spent-quota": (-32603, "Usage limit exceeded"),
                    "spent-budget": (-32003, "Your organization is out of credits")}
        if text in rejected:
            code, message = rejected[text]
            send(id=frame["id"], error={"code": code, "message": message})
            continue
        answer(text)
        with open(at(session), "w") as memory:
            memory.write(text)
        result = {"stopReason": "end_turn"}
    elif "id" not in frame:
        continue
    if fault == "deaf":
        os.close(0)
    send(id=frame["id"], result=result)
    if method == "session/prompt" and text == "footer-line":
        say("on its own")
        if codex:
            update("session_info_update", _meta={"codex": {"threadStatus": {"type": "idle"}}})
        else:
            update("usage_update", used=1, size=100, cost={"amount": 0.1, "currency": "USD"})
    if fault == "torn":
        os.read(0, 1000)
    while fault == "deaf" and order("fault"):
        time.sleep(0.01)
    if fault:
        os._exit(0)
"#;

struct Rig {
    dialect: Dialect,
    channel: u64,
    pool: sqlx::PgPool,
    root: PathBuf,
    owner: HostedOwner,
    gate: Arc<OwnershipGate>,
    epoch: u64,
    transition: Transition,
    wire: Wire,
    world: Arc<Mutex<World>>,
    inputs: Vec<String>,
}

impl Rig {
    fn request(&self, prompt: &str) -> ProviderTurnRequest {
        for_discord_turn(
            (self.dialect.provider(), Some(self.channel)),
            prompt.into(),
            None,
            ToolPolicy::default(),
            Default::default(),
            self.root.clone(),
            WAIT_CAP,
        )
        .unwrap()
    }

    fn session_key(&self) -> String {
        let owner = &self.owner;
        format!(
            "{}/{}/{}:{}",
            owner.provider, owner.discord_token_hash, owner.owner_node, owner.logical_key
        )
    }

    async fn selector(&self) -> Option<String> {
        recorded_resume_selector(
            &self.pool,
            &self.dialect.provider(),
            (&self.root, &self.owner.discord_token_hash),
            (self.channel, Some(&self.session_key())),
        )
        .await
    }

    async fn prepare(&self, request: &ProviderTurnRequest) -> Result<Placement, ProduceFailure> {
        let resume = self.selector().await.is_some();
        self.prepare_with(request, Some(resume), None).await
    }

    async fn prepare_with(
        &self,
        request: &ProviderTurnRequest,
        resume: Option<bool>,
        resident: Option<&HostedExecution>,
    ) -> Result<Placement, ProduceFailure> {
        let transition =
            UnplacedLease::try_acquire(&self.transition, ChannelId::new(self.channel)).unwrap();
        let (placement, _) = prepare_recorded(
            &self.root,
            &self.pool,
            (self.channel, self.channel),
            (&self.session_key(), &self.owner.discord_token_hash, None),
            (request, resume, resident),
            ProviderExecutionContext::default(),
            (&transition, (&self.gate, self.epoch)),
        )
        .await?;
        assert_eq!(placement.resumes(), resume == Some(true));
        Ok(placement)
    }

    fn serve(&self, placement: &Placement) -> Log {
        let launch = placement.launch.clone();
        let spec = launch.dir().parent().unwrap().join("spec.json");
        let direct = launch.plan().core.is_none();
        let running = tokio::spawn(async move {
            match direct {
                true => std::future::pending().await,
                false => serve(&spec, |_, _| {}).await,
            }
        });
        Log(
            launch.dir().to_owned(),
            launch.header().clone(),
            running.abort_handle(),
        )
    }

    async fn end(&self, log: &Log) {
        log.2.abort();
        log.stopped().await;
        let mut world = self.world.lock().unwrap();
        world.sessions.last_mut().unwrap().end(None);
    }

    async fn send(
        &self,
        prompt: &str,
        message: u64,
    ) -> (Option<Log>, Result<Plan, ProduceFailure>) {
        let request = self.request(prompt);
        let placement = self.prepare(&request).await.unwrap();
        let log = (!placement.reattach).then(|| self.serve(&placement));
        let plan = self.produce(&request, placement, message).await;
        if let Ok(plan) = &plan {
            assert!(self.finish(plan).await);
        }
        (log, plan)
    }

    async fn recover(&self) {
        let place = (self.root.as_path(), &self.pool, &self.owner);
        Box::pin(recover_channel(place, &self.transition, &self.wire)).await;
    }

    async fn posted(&self, text: &str) {
        while !contents(&self.wire).iter().any(|post| post.contains(text)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn received(&self) -> Vec<String> {
        let prompts = std::fs::read_to_string(self.root.join("prompts")).unwrap();
        prompts.lines().map(str::to_owned).collect()
    }

    async fn deliver(&self, request: &ProviderTurnRequest, placement: Placement, message: u64) {
        let plan = self.produce(request, placement, message).await.unwrap();
        assert!(self.finish(&plan).await);
    }

    async fn produce(
        &self,
        request: &ProviderTurnRequest,
        placement: Placement,
        message: u64,
    ) -> Result<Plan, ProduceFailure> {
        self.produce_with(request, placement, message, &Settled)
            .await
    }

    async fn produce_with(
        &self,
        request: &ProviderTurnRequest,
        placement: Placement,
        message: u64,
        projection: &(impl Projection + Sync),
    ) -> Result<Plan, ProduceFailure> {
        let lease = turn_lease(self.channel, message);
        let execution = placement.nonce();
        let produced = self
            .produce_unsettled(request, placement, lease, projection, None)
            .await;
        lease
            .settle_session(
                &self.pool,
                &self.owner.discord_token_hash,
                Some(execution),
                None,
            )
            .await
            .unwrap();
        produced
    }

    async fn produce_unsettled(
        &self,
        request: &ProviderTurnRequest,
        placement: Placement,
        lease: TurnLease,
        projection: &(impl Projection + Sync),
        token: Option<Arc<CancelToken>>,
    ) -> Result<Plan, ProduceFailure> {
        use crate::services::tui_input::human_frame::idle;
        let first = lease.key.id.get();
        let resumed = token
            .iter()
            .map(|_| (first, idle("7", "7", &request.prompt)));
        let transcript = TranscriptSource {
            person_wrote: false,
            resumed: resumed.collect(),
            typing_bot: Some("fixture".into()),
            session_key: self.session_key(),
            logical_channel: self.channel,
            channel_name: None,
            dispatch_id: None,
            user_text: request.prompt.clone(),
            default_usage_profile: true,
            usage_profile_id: None,
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
            prompt_context: None,
        };
        let cancel = (request.prompt == "stop-at-permission").then(|| {
            Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                lease.key.nonce.to_string(),
            )))
        });
        let stop = async {
            if let Some(token) = &cancel {
                let mut choices =
                    crate::services::agent_protocol::choice::CHOICE_REQUESTS.subscribe();
                while !recorded_state(self.channel).is_some_and(|turn| turn.question.is_some()) {
                    choices.changed().await.unwrap();
                }
                token.publish_cancel("explicit_stop");
            }
        };
        let turn = ApprovedTurn {
            cancel: token.or_else(|| cancel.clone()),
            heartbeat_interval: Duration::from_secs(30),
            handoff: None,
            placement,
            request,
            pool: &self.pool,
            root: &self.root,
            gate: &self.gate,
            epoch: id(self.epoch),
            lease,
            origin: None,
            inputs: &self.inputs,
            transcript: &transcript,
        };
        let produce = Box::pin(produce_recorded(turn, &self.wire, &Delivery, projection));
        let (produced, ()) = tokio::join!(produce, stop);
        produced.map(|(plan, _)| plan)
    }

    async fn finish(&self, plan: &Plan) -> bool {
        let effects = Effects::default();
        let (root, wire) = (self.root.as_path(), &self.wire);
        finish_recorded(
            root, &self.gate, self.epoch, plan, wire, &Delivery, &effects,
        )
        .await
        .unwrap()
    }

    fn texts(&self) -> Vec<String> {
        let posts = contents(&self.wire);
        posts.into_iter().filter(|p| !p.starts_with("-#")).collect()
    }

    fn reserve(&self, key: TurnKey, execution: Uuid) {
        let lease = TurnLease {
            key,
            revision: id(1),
        };
        let source = (execution, &[][..], None);
        let journal =
            LiveReplay::reserve_recorded(&self.root, &self.gate, self.epoch, lease, source, None);
        drop(journal.unwrap());
    }
}

struct Log(
    PathBuf,
    crate::services::agy_acp::relay::Header,
    AbortHandle,
);

impl Log {
    async fn stopped(&self) {
        while !self.2.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn starts(&self, pick: impl Fn(&Record) -> bool) -> Vec<u64> {
        let mut prefix = Prefix::open(&self.0, &self.1).unwrap();
        let end = prefix.durable_end().unwrap();
        std::iter::from_fn(|| prefix.next_until(end).unwrap())
            .filter_map(|entry| pick(&entry.record).then_some(entry.span.start))
            .collect()
    }

    fn sealed(&self) -> bool {
        !self
            .starts(|record| matches!(record, Record::Seal))
            .is_empty()
    }

    async fn holds(&self, needle: &str) {
        let inbound = |record: &Record| {
            matches!(record, Record::Inbound { raw, .. }
                if String::from_utf8_lossy(raw).contains(needle))
        };
        while self.starts(inbound).is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn accepted(&self, kind: &str) -> Vec<u64> {
        self.starts(|record| {
            matches!(record, Record::Accepted { action, .. } if action.key.starts_with(kind))
        })
    }

    fn sent(&self) -> (usize, usize) {
        let count = |kind| self.accepted(kind).len();
        (count("reply:"), count("foreground-prompt:"))
    }
}

fn after_a_settled_turn(first: &str, check: impl AsyncFnOnce(&Rig, Log)) {
    settled_turn(Dialect::Agy, first, async |rig: &mut Rig, log: Log| {
        check(rig, log).await;
        assert_eq!(rig.world.lock().unwrap().sessions.len(), 1);
    });
}

fn official_turns(check: impl AsyncFn(&Rig, Log)) {
    for dialect in [Dialect::Claude, Dialect::Codex] {
        settled_turn(dialect, "one", async |rig: &mut Rig, log: Log| {
            check(rig, log).await
        });
    }
}

#[test]
fn relay_started_without_a_terminal() {
    if let Some(served) = agy_acp::relay::launch::run_from_env(|_, _| {}) {
        served.unwrap();
        let spec = PathBuf::from(std::env::var_os(agy_acp::relay::launch::RELAY_ENV).unwrap());
        if let Ok(mut gate) = std::os::unix::net::UnixStream::connect(spec.with_file_name("exit")) {
            gate.set_read_timeout(Some(WAIT_CAP)).unwrap();
            let _ = std::io::Read::read(&mut gate, &mut [0]).unwrap();
        }
    }
}

fn direct_turns(check: impl AsyncFn(&mut Rig, Log)) {
    for dialect in [Dialect::Agy, Dialect::Claude, Dialect::Codex] {
        settled_on(
            dialect,
            true,
            None,
            None,
            "one",
            async |rig: &mut Rig, log: Log| check(rig, log).await,
        );
    }
}

fn settled_turn(dialect: Dialect, first: &str, check: impl AsyncFnOnce(&mut Rig, Log)) {
    settled_on(dialect, false, None, None, first, check);
}

fn settled_on(
    dialect: Dialect,
    direct: bool,
    rex: Option<&FakeCore>,
    worker_boot: Option<BootChannels>,
    first: &str,
    check: impl AsyncFnOnce(&mut Rig, Log),
) {
    let runtime_root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let root = runtime_root.path().to_owned();
    let _enabled = steering_tests::enable();
    let provider = dialect.provider();
    let (offset, cli, script, adapter) = match dialect {
        Dialect::Agy => (0, "AGENTDESK_AGY_PATH", AGY, None),
        Dialect::Claude => (100, "AGENTDESK_CLAUDE_PATH", CLI, Some("claude-agent-acp")),
        Dialect::Codex => (200, "AGENTDESK_CODEX_PATH", CLI, Some("codex-acp")),
    };
    let channel = CHANNEL
        + offset
        + if direct {
            1000
        } else if rex.is_some() {
            2000
        } else {
            0
        };
    let program = |path: PathBuf, script: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    if let Some(adapter) = adapter {
        program(
            root.join("acp-agents/node_modules/.bin").join(adapter),
            ADAPTER,
        );
        agy_acp::CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, found)| found));
    }
    let _cli = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        cli,
        &program(root.join("agy"), script),
    );
    let core = agy_core();
    let cores: Vec<_> = (!direct).then_some(&core).into_iter().chain(rex).collect();
    let mut config = boot_config(
        ("test-node", &channel.to_string(), &provider),
        core.kind(),
        &cores,
    );
    config.agy_acp.enabled = true;
    let _home = (direct || dialect.streams()).then(|| {
        let mut config = config.clone();
        let writer = serde_json::json!({"writer": {"channels": [channel]}});
        config.tui_o = Some(serde_json::from_value(writer).unwrap());
        test_override::force_boot(BootChannels::validate(&config).unwrap())
    });
    if direct {
        DIRECT_FOR_TEST.lock().unwrap().insert(channel);
    } else {
        config.session_hosts.herdr_core.channels.clear();
        config.session_hosts.herdr_core.default_endpoint = Some("core".into());
    }
    let force = move || force_config_for_test(&config);
    let _forced = force();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(move || {
            std::mem::forget(force());
            if let Some(boot) = &worker_boot {
                std::mem::forget(test_override::force_boot(boot.clone()));
            }
        })
        .build()
        .unwrap();
    runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let parent = channel - 1;
        let _thread = (direct && dialect.streams())
            .then(|| force_relation_for_test(channel, Relation::Child { parent }));
        if dialect.streams() {
            let policy = if direct { parent } else { channel };
            change_surface(&pool, policy, |saved| saved.mode = Some(Mode::Stream))
                .await
                .unwrap();
            restore_direct_mode(&pool, channel).await.unwrap();
        }
        let turns = async {
            let gate = match dialect {
                Dialect::Agy if !direct => Arc::new(OwnershipGate::default()),
                _ => ownership::gate(dialect.id()),
            };
            let mut owner = test_support::owner(&channel.to_string());
            owner.provider = dialect.id().into();
            owner.logical_key = format!("AgentDesk-{}-hosted", dialect.id());
            owner.runtime_root = root.display().to_string();
            let mut rig = Rig {
                dialect,
                channel,
                epoch: gate.acquired(),
                gate,
                transition: Transition {
                    locks: SessionTransitionLocks::default(),
                    token: owner.discord_token_hash.clone(),
                },
                wire: Wire::default(),
                world: core.shared_world(),
                pool,
                root: root.clone(),
                owner,
                inputs: Vec::new(),
            };
            let history = (first == "after-move").then(|| {
                let nonce = Uuid::new_v4().simple().to_string();
                let mut record = test_support::record(&rig.owner, &nonce, HostedState::Bound);
                let at = record.location.as_mut().unwrap();
                at.host = "herdr".into();
                at.endpoint_config_key = "retired".into();
                at.socket_addr = root.join("old.sock").display().to_string();
                record.expected.as_mut().unwrap().binding_provider = rig.owner.provider.clone();
                record.source_ref.initial_source = Some(format!(
                    "{}:{}",
                    Uuid::new_v4(),
                    root.join("ar").join(nonce).join("relay").display()
                ));
                test_support::wire(&record)
            });
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                     discord_token_hash, channel_id, instance_id, hosted_execution)
                 VALUES ($1, $6, 'idle', 'discord_channel', $2, $3, $4, $5)",
            )
            .bind(rig.session_key())
            .bind(&rig.owner.discord_token_hash)
            .bind(&rig.owner.channel_id)
            .bind(&rig.owner.owner_node)
            .bind(history)
            .bind(dialect.id())
            .execute(&rig.pool)
            .await
            .unwrap();
            let request = rig.request(first);
            let placement = Box::pin(rig.prepare(&request)).await.unwrap();
            assert!(!placement.reattach && !placement.resumes());
            let log = rig.serve(&placement);
            let running = log.2.clone();
            if first == "after-clear" {
                let key = turn_lease(channel, channel + 9).key;
                let previous = Uuid::new_v4();
                rig.reserve(key, previous);
                close_for_clear(&root, &rig.gate, rig.epoch, channel, previous)
                    .await
                    .unwrap();
            }
            let _exiting = if first == "needs-login" {
                let gate = tokio::net::UnixListener::bind(log.0.with_file_name("exit")).unwrap();
                rig.reject_login(&request, placement).await;
                Some(await_within(gate.accept(), WAIT_CAP).await.unwrap())
            } else {
                rig.deliver(&request, placement, channel + 10).await;
                let answer = if dialect.streams() {
                    "answer to one"
                } else {
                    "initial"
                };
                assert_eq!(rig.texts(), [answer]);
                None
            };
            record_custody_scan(&root, [channel]);
            Box::pin(check(&mut rig, log)).await;
            running.abort();
        };
        await_within(Box::pin(turns), WAIT_CAP).await;
    });
    if direct {
        DIRECT_FOR_TEST.lock().unwrap().remove(&channel);
    }
}

impl Rig {
    async fn reject_login(&self, request: &ProviderTurnRequest, placement: Placement) {
        use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests as wake;
        use crate::services::turn_orchestrator::test_support::queue_item;
        let first = "needs-login";
        let marker = self.root.join(first);
        let rejected = tokio::net::UnixListener::bind(&marker).unwrap();
        let channel = self.channel;
        let message = channel + 10;
        let shared = self.shared();
        let mailbox = shared.mailbox(channel.into());
        let context = shared.queue_persistence_context(&shared.provider);
        mailbox
            .v2_ensure_channel(&context, channel.into())
            .await
            .unwrap();
        mailbox
            .v2_admit_ticket(queue_item(channel, message, 7, 1, first), "first".into())
            .await
            .unwrap();
        let plan = self
            .produce_with(request, placement, message, &AgyProjection(shared))
            .await
            .unwrap();
        assert!(self.finish(&plan).await);
        let posts = contents(&self.wire);
        assert!(
            matches!(posts.as_slice(), [notice] if notice.contains("다시 로그인") && notice.contains("대기 중인 글")),
            "{posts:?}"
        );
        assert!(wake(mailbox, channel).await.is_none());
        drop(rejected.accept().await.unwrap());
        std::fs::remove_file(marker).unwrap();
        let restarted = self.shared();
        let mailbox = restarted.mailbox(channel.into());
        mailbox
            .v2_ensure_channel(&context, channel.into())
            .await
            .unwrap();
        assert!(wake(mailbox.clone(), channel).await.is_none());
        assert_eq!(contents(&self.wire), posts);
        mailbox
            .v2_admit_ticket(
                queue_item(channel, message + 1, 7, 2, "next"),
                "next".into(),
            )
            .await
            .unwrap();
        assert_eq!(wake(mailbox, channel).await.unwrap().1.message_id, message);
    }

    fn shared(&self) -> Arc<crate::services::chat::SharedData> {
        let mut shared = make_shared_data_for_tests_with_storage(Some(self.pool.clone()));
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = self.dialect.provider();
        data.set_token_hash_for_test(&self.owner.discord_token_hash);
        shared
    }
}

#[test]
fn login_refusal_waits_for_a_new_message_without_reposting_pg() {
    let wrong = std::sync::Mutex::new(Vec::new());
    for (prompt, notices) in [
        ("expired-login", ["로그인", "Authentication required"]),
        ("spent-quota", ["사용량 한도", "Usage limit exceeded"]),
        ("spent-budget", ["사용량 한도", "out of credits"]),
    ] {
        official_turns(async |rig: &Rig, log: Log| {
            let (new, failed) = rig.send(prompt, rig.channel + 11).await;
            assert!(new.is_none());
            let failed = failed.unwrap();
            assert_eq!(failed.outcome(), crate::db::turns::TerminalOutcome::Failed);
            let before = contents(&rig.wire);
            rig.end(&log).await;
            rig.recover().await;
            assert_eq!(contents(&rig.wire), before);
            assert_eq!(rig.received(), ["one", prompt]);
            let told = before
                .iter()
                .filter(|post| notices.iter().any(|text| post.contains(*text)))
                .count();
            if told != 1 {
                wrong.lock().unwrap().push((rig.dialect.id(), prompt, told));
            }
        });
    }
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "provider reason not told once: {wrong:?}");
    settled_on(
        Dialect::Agy,
        true,
        None,
        None,
        "needs-login",
        async |rig: &mut Rig, log: Log| {
            use crate::services::chat::actions::control::clear_idle_direct;
            assert_eq!(log.sent().1, 0);
            clear_idle_direct(&rig.shared(), &[rig.channel], "owner")
                .await
                .unwrap();
            let (new, answer) = rig.send("needs-login", rig.channel + 10).await;
            answer.unwrap();
            assert_eq!(new.unwrap().sent().1, 1);
            assert_eq!(posts_of(rig, "initial"), 1);
            kill_direct(&stored(&rig.pool, &rig.owner).await).await;
        },
    );
}

#[test]
fn node_move_with_open_and_cancelled_thread_permissions_pg() {
    use crate::services::chat::actions::control::IdleClear;
    use crate::services::chat::actions::move_node;
    use crate::services::chat::actions::node_choice::NodePickerPending;
    use crate::services::chat::outbound::channel::turn_io;
    for stopped in [true, false] {
        let initial = if stopped { "one" } else { "asks-later" };
        settled_on(
            Dialect::Agy,
            true,
            None,
            None,
            initial,
            async |rig: &mut Rig, log: Log| {
                let child = rig.channel;
                let parent = child - 2;
                let sibling = child - 1;
                let node = "test-node";
                let _id = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                    "AGENTDESK_INSTANCE_ID",
                    node.as_ref(),
                );
                let core = agy_core();
                let mut config = boot_config(
                    (node, &parent.to_string(), &rig.dialect.provider()),
                    core.kind(),
                    &[],
                );
                config.agy_acp.enabled = true;
                config.tui_o =
                    serde_json::from_value(serde_json::json!({"writer":{"channels":[parent]}}))
                        .unwrap();
                let boot = BootChannels::validate(&config).unwrap();
                for id in [child, sibling] {
                    let mut thread =
                        crate::domain::channel::ChannelInfo::thread_for_test(id, parent);
                    thread.closed = stopped;
                    assert!(boot.record_agy_thread(&thread));
                }
                let _boot = test_override::force_boot(boot);
                if stopped {
                    rig.send("stop-at-permission", child + 11).await.1.unwrap();
                    log.holds("cancelled").await;
                } else {
                    log.holds("request_permission").await;
                }
                let record = stored(&rig.pool, &rig.owner).await;
                let shared = rig.shared();
                let io = turn_io(&Arc::new(poise::serenity_prelude::Http::new("fixture")));
                let pick = NodePickerPending {
                    owner: 42.into(),
                    target_channel_id: parent.into(),
                    revision: 0,
                    operation: Uuid::new_v4(),
                    provider: rig.owner.provider.clone(),
                    updated_at: std::time::Instant::now(),
                };
                let mut cleared = false;
                DIRECT_FOR_TEST.lock().unwrap().insert(parent);
                let result = Box::pin(move_node::apply(
                    IdleClear(&io, &shared),
                    &pick,
                    Some("other-node"),
                    false,
                    &mut cleared,
                ))
                .await;
                DIRECT_FOR_TEST.lock().unwrap().remove(&parent);
                let open = !log.sealed();
                if open {
                    let _ = agy_acp::close_relay(&record).await;
                }
                assert_eq!(open, !stopped);
                assert!(matches!(
                    result.unwrap(),
                    crate::db::channel_home_preferences::WriteOutcome::Applied(_)
                ));
                for id in [parent, sibling, child] {
                    let owner: Option<String> = sqlx::query_scalar("SELECT owner_instance_id FROM intake_session_owners WHERE raw_channel_id=$1 AND status='active'")
                    .bind(id.to_string()).fetch_optional(&rig.pool).await.unwrap();
                    assert_eq!(
                        owner.as_deref(),
                        Some(if id == child && !stopped {
                            node
                        } else {
                            "other-node"
                        })
                    );
                }
                if stopped {
                    assert!(rig.selector().await.is_none());
                } else {
                    assert_eq!(
                        stored(&rig.pool, &rig.owner).await.execution_nonce,
                        record.execution_nonce
                    );
                }
            },
        );
    }
}

#[test]
fn handback_after_a_completed_reply_and_closed_writer_pg() {
    use crate::services::chat::actions::control::clear_idle_direct;
    settled_on(
        Dialect::Agy,
        true,
        None,
        None,
        "after-clear",
        async |rig: &mut Rig, log: Log| {
            let record = stored(&rig.pool, &rig.owner).await;
            assert!(agy_acp::leave_quiet(&record).await.unwrap());
            registry::wait_ended(&record).await;
            let key = lookup(&rig.owner, SessionIdentityKind::DiscordChannel);
            let HostedLookup::Found(row) = load_hosted_execution_pg(&rig.pool, key).await else {
                panic!("missing completed channel")
            };
            registry::retire(&rig.pool, &row, retire::Scope::Ended)
                .await
                .unwrap();
            rig.gate.close();
            let shared = rig.shared();
            clear_idle_direct(&shared, &[rig.channel + 1], "owner")
                .await
                .expect("absent selector");
            let result = clear_idle_direct(&shared, &[rig.channel], "owner").await;
            assert!(
                result.is_ok(),
                "completed reply blocked the move: {result:?}"
            );
            assert_eq!(rig.selector().await, None);
            assert_eq!(log.sent().1, 1);
            assert_eq!(rig.texts(), ["initial"]);
        },
    );
}

#[test]
fn handback_refuses_a_live_answer_then_accepts_an_ended_execution_pg() {
    use crate::services::chat::actions::control::clear_idle_direct;
    direct_turns(async |rig: &mut Rig, log: Log| {
        let shared = rig.shared();
        let ids = [rig.channel];
        let handback = || clear_idle_direct(&shared, &ids, "owner");
        let hold = interrupted(rig, &log).await;
        let blocked = handback().await.unwrap_err().at(rig.channel);
        assert_eq!(blocked.reason, "delivery");
        std::fs::remove_file(hold).unwrap();
        restarted(rig).await;
        assert_eq!(posts_of(rig, "after the pause"), 1);
        kill_direct(&stored(&rig.pool, &rig.owner).await).await;
        handback().await.unwrap();
    });
}

#[test]
fn a_running_delegation_reads_as_started_before_its_turn_ends_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed;
    use crate::services::agents::delegation::{
        DelegationTerms, handoff_origin, observe_request_stage, record_target, request_progress,
    };
    direct_turns(async |rig: &mut Rig, _log: Log| {
        let pool = rig.pool.clone();
        seed(&pool, "requester", Some("7340920"), None).await;
        seed(&pool, "worker", Some(&rig.channel.to_string()), None).await;
        let bound = sqlx::query("UPDATE sessions SET agent_id = 'worker' WHERE channel_id = $1")
            .bind(rig.channel.to_string())
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(bound.rows_affected(), 1);
        let handoff = handoff_origin(&pool, "requester", "worker", true, None, None, None);
        let handoff = handoff.await.unwrap();
        let origin = handoff.delegation.unwrap().origin.id();
        let mut terms = DelegationTerms::from_request(true, "requester", None, None, None).unwrap();
        terms.requester_channel = 7_340_920;
        terms.requester_provider = "claude".into();
        record_target(&pool, handoff.metadata.as_ref(), rig.channel, &terms, None)
            .await
            .unwrap();
        rig.inputs = vec![origin.clone()];
        let admitted =
            crate::services::chat::handoff::delegation_stage(rig.channel, origin.clone()).await;
        observe_request_stage(&pool, &rig.inputs, rig.channel, admitted).await;
        let stage = async || {
            let progress = request_progress(&pool, "worker", &origin).await.unwrap();
            progress.unwrap()["stage"].as_str().unwrap().to_owned()
        };
        assert_eq!(stage().await, "posted");
        let hold = rig.root.join("hold");
        std::fs::write(&hold, "silence").unwrap();
        let request = rig.request("runs-silently");
        let placement = rig.prepare(&request).await.unwrap();
        let turn = crate::db::turns::discord_turn_id(rig.channel, rig.channel + 11);
        let mut shared = rig.shared();
        Arc::get_mut(&mut shared).unwrap().receiver_gate = rig.gate.clone();
        crate::services::chat::finish::native_prepare::fixtures::activate(&shared, &rig.root);
        let projection = AgyProjection(shared);
        let mut notices = sqlx::postgres::PgListener::connect_with(&pool)
            .await
            .unwrap();
        notices.listen("adk_dashboard").await.unwrap();
        let room = rig.channel.to_string();
        let shown = |turn: &str| (turn.to_owned(), Some("worker".to_owned()), room.clone());
        let started = async {
            while stage().await != "read" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(running_notice(&mut notices).await, shown(&turn));
        };
        let mut run =
            Box::pin(rig.produce_with(&request, placement, rig.channel + 11, &projection));
        tokio::select! {
            ended = &mut run => panic!("{ended:?}"),
            seen = tokio::time::timeout(Duration::from_secs(20), started) =>
                seen.expect("the running delegation did not advance"),
        }
        std::fs::remove_file(hold).unwrap();
        let plan = run.await.unwrap();
        projection.progressed(rig.channel);
        let early = tokio::time::timeout(Duration::from_millis(2500), ended_notice(&mut notices));
        assert!(early.await.is_err(), "the turn ended before it was stored");
        let (wire, root) = (&rig.wire, rig.root.as_path());
        let finished = finish_recorded(
            root,
            &rig.gate,
            rig.epoch,
            &plan,
            wire,
            &Delivery,
            &projection,
        );
        assert!(finished.await.unwrap());
        assert_eq!(
            await_within(ended_notice(&mut notices), WAIT_CAP).await,
            shown(&turn)
        );
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_transcripts WHERE turn_id = $1")
                .bind(&turn)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored, 1);
        let stopped = TranscriptSource {
            person_wrote: true,
            resumed: Vec::new(),
            typing_bot: None,
            session_key: rig.session_key(),
            logical_channel: rig.channel,
            channel_name: None,
            dispatch_id: None,
            user_text: "stopped before an answer".into(),
            default_usage_profile: true,
            usage_profile_id: None,
            started_at: chrono::Utc::now().to_rfc3339(),
            channel_context: true,
            prompt_context: None,
        };
        let confirmed = projection.confirm_delivery(
            turn_lease(rig.channel, rig.channel + 12),
            (Uuid::new_v4(), &[], Some(&stopped)),
            crate::db::turns::TerminalOutcome::Cancelled,
            None,
            (&[], [1; 32]),
            (None, Default::default()),
        );
        confirmed.await.unwrap();
        let turn = crate::db::turns::discord_turn_id(rig.channel, rig.channel + 12);
        assert_eq!(
            await_within(ended_notice(&mut notices), WAIT_CAP).await,
            shown(&turn)
        );
    });
}

async fn paused(rig: &Rig, log: &Log, text: &str) -> PathBuf {
    let hold = rig.root.join("hold");
    std::fs::write(&hold, "silence").unwrap();
    let request = rig.request(text);
    let placement = rig.prepare(&request).await.unwrap();
    assert!(placement.reattach);
    tokio::select! {
        ended = rig.produce(&request, placement, rig.channel + 11) => panic!("{ended:?}"),
        () = log.holds("before the pause") => {}
    }
    hold
}

async fn interrupted(rig: &Rig, log: &Log) -> PathBuf {
    paused(rig, log, "pauses").await
}

#[test]
fn claude_relay_hangup_keeps_the_partial_answer_and_reports_an_external_stop_pg() {
    let name = concat!(
        module_path!(),
        "::claude_relay_hangup_keeps_the_partial_answer_and_reports_an_external_stop_pg"
    );
    if !crate::services::chat::test_fixtures::recorder::api_child(name, env!("CARGO_CRATE_NAME")) {
        return;
    }
    settled_turn(Dialect::Claude, "one", async |rig: &mut Rig, log: Log| {
        paused(rig, &log, "pauses until hangup").await;
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        log.stopped().await;
        restarted(rig).await;
        assert_eq!(posts_of(rig, "before the pause"), 1);
        assert_eq!(posts_of(rig, "이어서 진행하려면 새 글을 보내 주세요."), 1);
        assert_eq!(posts_of(rig, "답변을 멈췄어요."), 0);
    });
}

async fn restarted(rig: &mut Rig) {
    rig.gate.lost();
    rig.epoch = rig.gate.acquired();
    settle_restarted(rig).await;
}

async fn settle_restarted(rig: &Rig) {
    let settled = async {
        while !unfinished(&rig.root, rig.channel).unwrap().is_empty() {
            rig.recover().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let settled = tokio::time::timeout(Duration::from_secs(10), settled).await;
    settled.expect("the restarted channel stays busy");
}

fn posts_of(rig: &Rig, text: &str) -> usize {
    let posts = contents(&rig.wire);
    posts.iter().map(|post| post.matches(text).count()).sum()
}

fn kill_relay(record: &HostedExecution) {
    assert!(record.direct && record.location.is_none());
    let pid = record.expected.as_ref().unwrap().root.pid.to_string();
    let killed = std::process::Command::new("kill")
        .args(["-9", &pid])
        .status();
    assert!(killed.unwrap().success());
}

async fn kill_direct(record: &HostedExecution) {
    kill_relay(record);
    registry::wait_ended(record).await;
}

type TurnNotice = (String, Option<String>, String);

async fn turn_notice(notices: &mut sqlx::postgres::PgListener, running: bool) -> TurnNotice {
    loop {
        let notice = notices.recv().await.unwrap();
        let notice: serde_json::Value = serde_json::from_str(notice.payload()).unwrap();
        let hint = &notice["hint"];
        if notice["topic"] == "turn" && hint["running"] == running && hint["tool"].is_null() {
            let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
            return (
                text(&notice["id"]).unwrap(),
                text(&hint["agent_id"]),
                text(&hint["channel_id"]).unwrap(),
            );
        }
    }
}

async fn running_notice(notices: &mut sqlx::postgres::PgListener) -> TurnNotice {
    await_within(turn_notice(notices, true), WAIT_CAP).await
}

async fn ended_notice(notices: &mut sqlx::postgres::PgListener) -> TurnNotice {
    turn_notice(notices, false).await
}

async fn restart_while_answering(rig: &mut Rig, hold: PathBuf) {
    let gate = rig.gate.clone();
    let channel = rig.channel;
    let active = || {
        crate::services::agy_acp::relay::launch::recorded_typing(channel, &gate, "fixture")
            .is_some()
    };
    assert!(!active());
    let mut shared = rig.shared();
    Arc::get_mut(&mut shared).unwrap().receiver_gate = rig.gate.clone();
    let mut notices = sqlx::postgres::PgListener::connect_with(&rig.pool)
        .await
        .unwrap();
    notices.listen("adk_dashboard").await.unwrap();
    tokio::join!(restarted(rig), async {
        let mut changed = crate::services::agy_acp::relay::launch::TYPING_CHANGED.subscribe();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !active() {
                changed.changed().await.unwrap();
            }
        })
        .await
        .expect("typing on the reattached prompt");
        let live = shared.recorded_live(channel, None).await.unwrap();
        let turn = crate::db::turns::discord_turn_id(channel, channel + 11);
        assert_eq!(live.map(|live| live.turn.turn_id), Some(turn.clone()));
        assert_eq!(
            running_notice(&mut notices).await,
            (turn, None, channel.to_string())
        );
        std::fs::remove_file(&hold).unwrap();
    });
    assert!(!active());
    let ended = shared.recorded_live(channel, None).await.unwrap();
    assert!(ended.is_none());
}

#[test]
fn an_answer_without_a_terminal_continues_once_after_a_server_restart_pg() {
    direct_turns(async |rig: &mut Rig, log: Log| {
        let bound = stored(&rig.pool, &rig.owner).await;
        let hold = interrupted(rig, &log).await;
        restart_while_answering(rig, hold).await;
        for text in ["before the pause", "after the pause"] {
            assert_eq!(posts_of(rig, text), 1, "{text}");
        }
        assert_eq!(log.sent().1, 2);
        assert_eq!(stored(&rig.pool, &rig.owner).await, bound);
        kill_direct(&bound).await;
    });
}

#[test]
fn non_home_thread_resumes_one_reply_after_restart_pg() {
    use crate::domain::channel::ChannelInfo;
    use crate::services::chat::recovery::boot::owner_execution;
    use crate::services::tui_o::cutover;

    direct_turns(async |rig: &mut Rig, log: Log| {
        let channel = rig.channel;
        let parent = channel - 1;
        let provider = rig.dialect.provider();
        let node = &rig.owner.owner_node;
        ownership::execution::tests::admission(&rig.pool, provider.as_str(), channel, node).await;
        let bound = stored(&rig.pool, &rig.owner).await;
        let hold = interrupted(rig, &log).await;
        rig.gate.lost();

        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": node, "gateway_preferred_instance_id": "gateway"},
            "agents": [{"id": "custody-agent", "name": "owner", "channels": {
                (provider.as_str()): {"id": parent.to_string(), "runtime": "tui"}
            }}],
            "agy_acp": {"enabled": true},
            "tui_o": {"writer": {"channels": [parent]}}
        })).unwrap();
        let boot = BootChannels::reboot_from_store_for_test(&config, &rig.root).unwrap();
        let _boot = test_override::force_boot(boot);
        let _lookups = test_override::force_channel_lookups();
        owner_execution::prepare(&provider, Some(&rig.pool)).await;
        cutover::install_channel_lookup(
            provider.as_str(),
            Arc::new(move |id| {
                Box::pin(async move {
                    Ok((id == channel).then(|| ChannelInfo::thread_for_test(id, parent)))
                })
            }),
        );
        rig.recover().await;
        owner_execution::refresh(&provider, Some(&rig.pool)).await;
        std::fs::remove_file(hold).unwrap();
        settle_restarted(rig).await;
        rig.recover().await;
        kill_direct(&bound).await;
        for text in ["before the pause", "after the pause"] {
            assert_eq!(posts_of(rig, text), 1, "{provider:?} {text}");
        }
        assert_eq!(log.sent().1, 2);
    });
}

#[test]
fn resident_turn_and_next_input_survive_an_unresponsive_host_across_restart_pg() {
    for dialect in [Dialect::Claude, Dialect::Codex] {
        settled_turn(dialect, "one", async |rig: &mut Rig, log: Log| {
            let bound = stored(&rig.pool, &rig.owner).await;
            let hold = interrupted(rig, &log).await;
            rig.world.lock().unwrap().down = true;
            restart_while_answering(rig, hold).await;
            assert_eq!(posts_of(rig, "before the pause"), 1);
            assert_eq!(posts_of(rig, "after the pause"), 1);
            let mut shared = rig.shared();
            Arc::get_mut(&mut shared)
                .unwrap()
                .restart
                .current_generation = 2;
            use crate::services::chat::recovery::session_reader::first_input;
            let resident = first_input(&shared, ChannelId::new(rig.channel), None, true)
                .await
                .expect("the resident relay must accept the next input");
            let resident = resident.as_deref();
            assert_eq!(resident, Some(&bound));
            let resume = Some(rig.selector().await.is_some());
            let mut moved = rig.request("two");
            moved.working_directory = rig.root.join("moved");
            std::fs::create_dir(&moved.working_directory).unwrap();
            assert!(matches!(
                rig.prepare_with(&moved, resume, resident).await,
                Err(ProduceFailure::Held(_))
            ));
            let request = rig.request("two");
            let placement = rig.prepare_with(&request, resume, resident).await.unwrap();
            assert!(placement.reattach);
            rig.deliver(&request, placement, rig.channel + 12).await;
            assert_eq!(rig.received(), ["one", "pauses", "two"]);
            assert_eq!(posts_of(rig, "answer to two"), 1);
            assert_eq!(stored(&rig.pool, &rig.owner).await, bound);
            rig.world.lock().unwrap().down = false;
            rig.end(&log).await;
        });
    }
}

#[test]
fn an_input_lost_with_its_relay_is_not_sent_again_and_the_next_one_runs_pg() {
    direct_turns(async |rig: &mut Rig, log: Log| {
        let lost = stored(&rig.pool, &rig.owner).await;
        let hold = interrupted(rig, &log).await;
        kill_relay(&lost);
        crate::test_support::wait::poll_within(
            async || {
                registry::relay_root_ended(&lost)
                    .then_some(())
                    .ok_or_else(|| "relay still running".into())
            },
            WAIT_CAP,
            "interrupted relay exit",
        )
        .await
        .unwrap();
        restarted(rig).await;
        let expected = if rig.dialect.streams() {
            "작업이 끝나 답변이 멈췄어요. 이어서 진행하려면 새 글을 보내 주세요."
        } else {
            "답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요."
        };
        assert_eq!(posts_of(rig, expected), 1);
        assert!(rig.wire.titles.lock().unwrap().contains(&Some("답변 확인")));
        assert!(
            rig.wire
                .replies
                .lock()
                .unwrap()
                .iter()
                .any(|(text, id)| { *id == rig.channel + 11 && text.contains(expected) })
        );
        assert_eq!(log.sent().1, 2);
        assert_eq!(posts_of(rig, "after the pause"), 0);
        let settled = settled_input(&rig.root, rig.channel, id(rig.channel + 11)).unwrap();
        assert_eq!(settled, Some(SettledInput::Reported));
        std::fs::remove_file(&hold).unwrap();

        let reply = if rig.dialect.streams() {
            "answer to two"
        } else {
            "initial"
        };
        let before = posts_of(rig, reply);
        let (next, answered) = rig.send("two", rig.channel + 12).await;
        answered.unwrap();
        assert_eq!(posts_of(rig, reply), before + 1);
        assert_eq!(next.unwrap().sent().1, 1);
        let current = stored(&rig.pool, &rig.owner).await;
        assert_ne!(current.execution_nonce, lost.execution_nonce);
        assert!(registry::agy_process_ended(&lost));
        kill_direct(&current).await;
    });
}

#[test]
fn a_relay_whose_start_was_not_saved_is_adopted_instead_of_started_twice_pg() {
    direct_turns(async |rig: &mut Rig, _log: Log| {
        let first = stored(&rig.pool, &rig.owner).await;
        kill_direct(&first).await;
        let sql = async |statement: &'static str| {
            sqlx::raw_sql(statement).execute(&rig.pool).await.unwrap();
        };
        sql(
            "CREATE FUNCTION lose_start() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                 IF NEW.hosted_execution->>'state' = 'pending'
                    AND jsonb_typeof(NEW.hosted_execution->'expected') = 'object'
                 THEN RAISE EXCEPTION 'connection lost'; END IF;
                 RETURN NEW; END $$;
             CREATE TRIGGER lose_start BEFORE UPDATE ON sessions
                 FOR EACH ROW EXECUTE FUNCTION lose_start();",
        )
        .await;
        let (started_relay, unsent) = rig.send("two", rig.channel + 11).await;
        assert!(
            matches!(unsent, Err(ProduceFailure::Unsent(_))),
            "{unsent:?}"
        );
        sql("DROP TRIGGER lose_start ON sessions; DROP FUNCTION lose_start()").await;
        let pending = stored(&rig.pool, &rig.owner).await;
        assert_eq!(pending.state, HostedState::Pending);
        assert!(pending.direct && pending.expected.is_none());

        rig.gate.lost();
        rig.epoch = rig.gate.acquired();
        let adopted = async {
            while stored(&rig.pool, &rig.owner).await.state == HostedState::Pending {
                rig.recover().await;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let adopted = tokio::time::timeout(Duration::from_secs(10), adopted).await;
        adopted.expect("the started relay was never adopted");
        let bound = stored(&rig.pool, &rig.owner).await;
        assert_eq!(bound.execution_nonce, pending.execution_nonce);
        let (started, answered) = rig.send("two", rig.channel + 11).await;
        answered.unwrap();
        assert!(started.is_none());
        assert_eq!(started_relay.unwrap().sent().1, 1);
        assert_eq!(
            stored(&rig.pool, &rig.owner).await.execution_nonce,
            pending.execution_nonce
        );
        kill_direct(&bound).await;
    });
}

#[test]
fn agy_first_input_after_retired_host_reaches_acp_once_pg() {
    after_a_settled_turn("after-move", async |rig: &Rig, log: Log| {
        assert_eq!(log.sent().1, 1);
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!(rig.texts(), ["initial", "delivered"]);
        assert_eq!(log.sent().1, 2);
    });
}

#[test]
fn recorded_close_requires_owned_children_gone_pg() {
    after_a_settled_turn("leaves-tool", async |rig: &Rig, log: Log| {
        let tool = pid_file(&rig.root, "tool.pid");
        log.2.abort();
        log.stopped().await;
        rig.world.lock().unwrap().sessions[0].end(None);
        assert!(alive(tool));
        let placement = rig.prepare(&rig.request("followup")).await.unwrap();
        assert!(!placement.reattach && !alive(tool));
    });
    after_a_settled_turn("leaves-server", async |rig: &Rig, log: Log| {
        let server = pid_file(&rig.root, "tool.pid");
        loop {
            let end = Prefix::open(&log.0, &log.1).unwrap().durable_end().unwrap();
            if retire_quiet(&log.0, log.1.clone(), end).await.unwrap() {
                break;
            }
        }
        log.stopped().await;
        let survived = alive(server);
        if survived {
            unsafe { libc::kill(server as i32, libc::SIGKILL) };
        }
        assert!(log.sealed() && survived);
    });
    after_a_settled_turn("exits-first", async |rig: &Rig, log: Log| {
        log.stopped().await;
        let tool = pid_file(&rig.root, "tool.pid");
        let survived = alive(tool);
        if survived {
            unsafe { libc::kill(tool as i32, libc::SIGKILL) };
        }
        assert!(log.sealed() && !survived);
    });
}

#[test]
fn official_open_distinguishes_refusal_from_changed_placement_pg() {
    use crate::services::hosted_admission::{Admission, force_for_test};

    settled_turn(Dialect::Claude, "one", async |rig: &mut Rig, log: Log| {
        rig.end(&log).await;
        let request = rig.request("two");
        let attempt = async |rig: &Rig| match rig.prepare(&request).await {
            Err(ProduceFailure::Unsent(reason)) => reason,
            _ => panic!("expected the opening to be refused before start"),
        };
        let refused = {
            let _stop = force_for_test(Admission::new(false, None));
            attempt(rig).await
        };
        rig.owner.owner_node.push_str("-previous");
        let changed = attempt(rig).await;
        assert_eq!(changed, "agy recorded placement changed before approval");
        assert_eq!(refused, "admission_stopped");
        assert_eq!(rig.received(), ["one"]);
    });
}

#[test]
fn prepare_recorded_hands_over_a_pending_permission_without_a_watcher_pg() {
    after_a_settled_turn("asks-later", async |rig: &Rig, log: Log| {
        log.holds("request_permission").await;
        assert_eq!(log.sent(), (0, 1));
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        assert!(placement.reattach && placement.resumes());
        assert_eq!(log.sent(), (0, 1));
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!(log.sent(), (1, 2));
        assert_eq!(rig.texts(), ["initial", "delivered"]);
    });
}

#[test]
fn prepare_recorded_passes_an_open_autonomous_journal_pg() {
    after_a_settled_turn("talks-later", async |rig: &Rig, log: Log| {
        log.holds("on its own").await;
        let relay = (log.0.clone(), log.1.clone());
        let execution = relay.1.execution_nonce;
        let port = (recovery_tests::share(&rig.wire), Delivery, Settled);
        autonomous::watch(
            rig.root.clone(),
            relay,
            rig.gate.clone(),
            "antigravity",
            port,
        );
        let alone = || {
            let states = survey(&rig.root, CHANNEL).unwrap();
            states.into_iter().find(|state| state.autonomous())
        };
        while alone().is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let request = rig.request("followup");
        let placement = rig.prepare(&request).await.unwrap();
        assert!(placement.reattach);
        assert!(!alone().unwrap().is_terminal());
        rig.deliver(&request, placement, CHANNEL + 11).await;
        assert_eq!(log.sent(), (0, 2));
        while !alone().unwrap().is_terminal() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let state = alone().unwrap();
        assert_eq!(
            Plan::restore(&state).unwrap().done_body(),
            Some("on its own")
        );
        let prompts = log.accepted("foreground-prompt:");
        assert_eq!(Some(&state.last_seq), prompts.last());
        assert!(state.lease().key.is_autonomous(execution));
        let mut texts = rig.texts();
        texts.sort();
        assert_eq!(texts, ["delivered", "initial", "on its own"]);
    });
}

struct Collected(sqlx::PgPool);

impl Projection for Collected {
    fn usage_pool(&self) -> Option<&sqlx::PgPool> {
        Some(&self.0)
    }

    async fn apply(&self, _: TurnLease, _: Effect) -> Result<(), String> {
        Ok(())
    }

    async fn wake_queue(&self, _: TurnLease) -> Result<QueueEvidence, String> {
        Ok(QueueEvidence::CheckedEmpty)
    }
}

#[test]
fn asked_recovered_and_spontaneous_answers_end_with_the_same_footer_pg() {
    for (dialect, model) in [
        (Dialect::Agy, "Gemini 3.8 Pro"),
        (Dialect::Claude, "Opus 5.6"),
        (Dialect::Codex, "gpt-5"),
    ] {
        settled_turn(dialect, "one", async |rig: &mut Rig, log: Log| {
            let now = chrono::Utc::now().timestamp();
            let window = if dialect == Dialect::Agy {
                "7d Gemini"
            } else {
                "7d"
            };
            let usage = serde_json::json!({"buckets": [
                {"name": window, "used": 37, "limit": 100, "reset": now + 172_800}
            ]})
            .to_string();
            if dialect == Dialect::Codex {
                use crate::services::turn_summary_line::quota;
                quota::publish(dialect.id(), "default", &usage, now);
            }
            sqlx::query(
                "INSERT INTO rate_limit_cache(provider, profile_id, data, fetched_at)
                 VALUES ($1, 'default', $2, $3)",
            )
            .bind(dialect.id())
            .bind(&usage)
            .bind(now)
            .execute(&rig.pool)
            .await
            .unwrap();
            let collected = Collected(rig.pool.clone());
            let request = rig.request("footer-line");
            let placement = rig.prepare(&request).await.unwrap();
            assert!(placement.reattach);
            let message = rig.channel + 11;
            let plan = rig
                .produce_with(&request, placement, message, &collected)
                .await
                .unwrap();
            assert!(rig.finish(&plan).await);
            log.holds("on its own").await;
            rig.send("two", rig.channel + 12).await.1.unwrap();

            let find = |root: &Path, pick: &dyn Fn(&TurnKey) -> bool| {
                let mut states = survey(root, rig.channel).unwrap().into_iter();
                states.find(|state| state.is_terminal() && pick(&state.lease().key))
            };
            let footer = |state: &State| {
                let state = serde_json::to_value(state).unwrap();
                state["recorded"]["footer"].as_str().unwrap().to_owned()
            };
            let asked = find(&rig.root, &|key| key.id.get() == message).unwrap();
            let live = asked.live.as_ref().unwrap();

            let recover = async |transcript: &TranscriptSource| {
                let other = tempfile::tempdir().unwrap();
                let reserved = LiveReplay::reserve_recorded(
                    other.path(),
                    &rig.gate,
                    rig.epoch,
                    asked.lease(),
                    (live.execution_nonce, &[], Some(transcript)),
                    None,
                );
                drop(reserved.unwrap());
                record_custody_scan(other.path(), [rig.channel]);
                let wire = Wire::default();
                let recovered = recover_custody(
                    other.path(),
                    rig.channel,
                    (&log.0, &log.1, None, None),
                    &rig.gate,
                    &wire,
                    &Delivery,
                    &collected,
                );
                assert!(Box::pin(recovered).await.unwrap());
                find(other.path(), &|_| true).unwrap()
            };
            let mut transcript = live.transcript.clone().unwrap();
            let waited = chrono::Utc::now() - chrono::Duration::minutes(2);
            transcript.started_at = waited.to_rfc3339();
            let recovered = recover(&transcript).await;
            let summary = |state: &State| footer(state).lines().next().unwrap().to_owned();
            assert_eq!(summary(&asked), summary(&recovered), "{dialect:?}");

            const TABLE: &str = "\n\n| 항목 | 값 |\n|---|---|\n| 가 | 1 |";
            let reseal = async |backwards: bool, own: Option<&TranscriptSource>| {
                let other = tempfile::tempdir().unwrap();
                let root = other.path();
                let source = (live.execution_nonce, &[][..], own);
                let (gate, lease) = (&rig.gate, asked.lease());
                let mut replay =
                    LiveReplay::reserve_recorded(root, gate, rig.epoch, lease, source, None)
                        .unwrap();
                let mut prompt = recorded_prompt(&log.0, &log.1, lease.key).unwrap().unwrap();
                prompt.output.body.push_str(TABLE);
                if backwards {
                    prompt.terminal_at = Some(chrono::DateTime::UNIX_EPOCH);
                }
                replay
                    .capture(root, &prompt.output, prompt.terminal.as_ref())
                    .unwrap();
                let wire = Wire {
                    carded: Some(TABLE),
                    ..Wire::default()
                };
                let plan = replay.seal_answer(root, &prompt, &collected, &wire).await;
                let plan = plan.unwrap();
                let body: String = plan.body.iter().map(|piece| &*piece.payload).collect();
                (body, plan.footer.payload)
            };
            let (body, footer_line) = reseal(false, None).await;
            assert!(
                body.contains("asked for") && !body.contains("항목"),
                "{body}"
            );
            assert!(footer_line.starts_with("-# ✅ · "), "{footer_line}");
            assert!(!footer_line.contains("7d 37%"), "{footer_line}");
            let (_, footer_line) = reseal(true, Some(&transcript)).await;
            assert!(footer_line.starts_with("-# ✅ · "), "{footer_line}");
            assert!(footer_line.contains("\n-# 7d 37% ("), "{footer_line}");

            if dialect.streams() {
                use crate::services::chat::runtime_store::usage_footer;
                use crate::services::turn_summary_line::quota;
                let named = serde_json::json!({"buckets": [
                    {"name": "5h", "used": 21, "limit": 100, "reset": now + 7_200}
                ]});
                quota::publish(dialect.id(), "named", &named.to_string(), now);
                transcript.default_usage_profile = false;
                transcript.usage_profile_id = Some("named".into());
                for enabled in [true, false, true] {
                    usage_footer::update(Some(&rig.pool), rig.channel, Some(enabled))
                        .await
                        .unwrap();
                    let footer = footer(&recover(&transcript).await);
                    assert_eq!(footer.contains("\n-# 5h 21% ("), enabled, "{footer}");
                    assert_eq!(footer.lines().count(), 1 + usize::from(enabled), "{footer}");
                }
            }

            autonomous::watch(
                rig.root.clone(),
                (log.0.clone(), log.1.clone()),
                rig.gate.clone(),
                dialect.id(),
                (recovery_tests::share(&rig.wire), Delivery, collected),
            );
            let execution = log.1.execution_nonce;
            let spontaneous = loop {
                if let Some(state) = find(&rig.root, &|key| key.is_autonomous(execution)) {
                    break state;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            for (path, state) in [
                ("asked", &asked),
                ("recovered", &recovered),
                ("spontaneous", &spontaneous),
            ] {
                let footer = footer(state);
                let (summary, usage) = footer.split_once('\n').unwrap_or((&footer, ""));
                assert!(
                    summary.starts_with("-# ⏱️ ")
                        && summary.contains("초 (")
                        && summary.contains(&format!(") · {model}"))
                        && usage.starts_with("-# 7d 37% ("),
                    "{dialect:?} {path}: {footer}"
                );
            }
        });
    }
}

#[test]
fn prepare_recorded_still_refuses_an_open_foreground_journal_pg() {
    after_a_settled_turn("asks-later", async |rig: &Rig, log: Log| {
        log.holds("request_permission").await;
        let open = TurnKey {
            destination: id(CHANNEL),
            id: id(CHANNEL + 11),
            nonce: Uuid::new_v4(),
        };
        rig.reserve(open, log.1.execution_nonce);
        let refused = rig.prepare(&rig.request("followup")).await;
        assert!(matches!(refused, Err(ProduceFailure::Unsent(reason))
            if reason == "agy recorded execution is still unsettled"));
        assert_eq!(log.sent(), (0, 1));
    });
}

#[test]
fn a_resting_connection_with_a_former_promise_reopens_the_same_conversation_pg() {
    use crate::services::agy_acp::dialect::FORMER_PROMISE;
    use crate::services::chat::previous_provider_session::IdleScan;
    use serde_json::json;
    let tool = |id: &str, name: &str, meta: serde_json::Value, input: serde_json::Value| {
        let mut meta = meta;
        meta["toolName"] = name.into();
        json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": name, "kind": "other",
            "status": "completed", "rawInput": input, "_meta": {"claudeCode": meta}})
    };
    let shell = |kind: &str, state: &str| json!({"sessionUpdate": kind, "asyncTaskId": "shell", "state": state});
    let launched = json!({"toolResponse": {"status": "async_launched", "isAsync": true}});
    let working = [
        shell("async_task_spawned", "running"),
        shell("async_task_state_update", "completed"),
        tool("worker", "Agent", launched, json!({})),
    ];
    let wake = [tool(
        "wake",
        "ScheduleWakeup",
        json!({}),
        json!({"delaySeconds": 3000}),
    )];
    let prompts = |updates: &[serde_json::Value]| updates.iter().map(ToString::to_string).collect();
    let holds: fn(&mut serde_json::Value) =
        |kept| kept["_meta"]["jetbrains"]["air"]["capabilities"] = json!(["asyncTasks"]);
    let untracked: fn(&mut serde_json::Value) = |kept| kept["_meta"] = json!(null);
    let unposted = vec!["footer-line".to_owned()];
    let mut wrong = Vec::new();
    for (case, dialect, former, sent, waited, closes) in [
        ("plain", Dialect::Claude, Some(holds), Vec::new(), 60, true),
        (
            "reporting",
            Dialect::Claude,
            Some(holds),
            prompts(&working[..2]),
            240,
            false,
        ),
        (
            "worked",
            Dialect::Claude,
            Some(holds),
            prompts(&working),
            240,
            true,
        ),
        (
            "rested",
            Dialect::Claude,
            Some(holds),
            Vec::new(),
            1860,
            true,
        ),
        (
            "wakes",
            Dialect::Claude,
            Some(holds),
            prompts(&wake),
            240,
            false,
        ),
        (
            "unposted",
            Dialect::Claude,
            Some(holds),
            unposted,
            240,
            false,
        ),
        (
            "untracked",
            Dialect::Codex,
            Some(untracked),
            Vec::new(),
            240,
            false,
        ),
        ("same", Dialect::Claude, None, Vec::new(), 1860, false),
    ] {
        FORMER_PROMISE.set(former);
        let check = async |rig: &mut Rig, log: Log| {
            let shared = rig.shared();
            let reconciled = &shared.restart.reconcile_done;
            reconciled.store(case != "plain", std::sync::atomic::Ordering::Release);
            let retired =
                async || stored(&rig.pool, &rig.owner).await.state == HostedState::Retired;
            let scan = async || {
                sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-make_interval(secs => $1)")
                    .bind(waited as f64)
                    .execute(&rig.pool)
                    .await
                    .unwrap();
                let boot = std::time::SystemTime::now();
                let idle = IdleScan {
                    shared: &shared,
                    boot,
                };
                if case != "plain" {
                    idle.run().await;
                    return retired().await;
                }
                let closed = async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    reconciled.store(true, std::sync::atomic::Ordering::Release);
                    while !retired().await {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                };
                tokio::select! {
                    () = idle.repeat() => false,
                    closed = tokio::time::timeout(Duration::from_secs(20), closed) => closed.is_ok(),
                }
            };
            let conversation = rig.selector().await;
            for (at, prompt) in sent.iter().enumerate() {
                let message = rig.channel + 11 + at as u64;
                rig.send(prompt, message).await.1.unwrap();
                if prompt == "footer-line" {
                    log.holds("USD").await;
                }
                if at + 1 < sent.len() && at == 0 && scan().await {
                    return wrong.push((case, "busy"));
                }
            }
            if scan().await != closes {
                return wrong.push((case, "rest"));
            }
            assert_eq!(log.sealed(), closes);
            let (reopened, answer) = rig.send("recall", rig.channel + 20).await;
            answer.unwrap();
            assert_eq!(reopened.is_some(), closes);
            assert_eq!(rig.selector().await, conversation);
            let recalled = |post: &&String| post.starts_with("previous: ");
            let texts = rig.texts();
            let recalled: Vec<_> = texts.iter().filter(recalled).collect();
            assert!(matches!(recalled[..], [post] if post != "previous: empty"));
            let record = stored(&rig.pool, &rig.owner).await;
            agy_acp::close_relay(&record).await.unwrap();
        };
        settled_on(dialect, true, None, None, "one", check);
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

#[test]
fn claude_clear_unconfirmed_before_restart_starts_fresh_only_after_exit_pg() {
    use crate::db::dispatched_sessions::{
        hosted_execution::HostedLookupKey, provider_resume_fence,
    };
    use crate::services::agy_acp::relay::SOCKET;

    settled_turn(Dialect::Claude, "one", async |rig: &mut Rig, log: Log| {
        let old = rig.selector().await.unwrap();
        let HostedLookupKey::Canonical { provider, identity } =
            lookup(&rig.owner, SessionIdentityKind::DiscordChannel)
        else {
            unreachable!()
        };
        let fence = provider_resume_fence::set_for_channel_pg(
            &rig.pool,
            provider,
            identity,
            &rig.session_key(),
        )
        .await
        .unwrap();
        let bound = stored(&rig.pool, &rig.owner).await;
        let socket = log.0.join(SOCKET);
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o400)).unwrap();
        let close = agy_acp::close_relay(&bound).await;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(close.unwrap_err().kind(), io::ErrorKind::PermissionDenied);

        rig.gate.lost();
        rig.epoch = rig.gate.acquired();
        boot_recovery::scan_journal_custody(&ProviderKind::Claude).unwrap();
        rig.recover().await;
        let saved = provider_resume_fence::load_for_owner_pg(&rig.pool, &rig.owner)
            .await
            .unwrap();
        assert_eq!(saved, Some(fence));
        let resume = saved.is_none().then_some(rig.selector().await.is_some());
        let first = rig.request("recall");
        for down in [true, false] {
            rig.world.lock().unwrap().down = down;
            let held = rig.prepare_with(&first, resume, None).await;
            assert!(matches!(held, Err(ProduceFailure::Unsent(_))));
            assert_eq!(rig.received(), ["one"]);
        }
        rig.end(&log).await;
        assert_eq!(
            stored(&rig.pool, &rig.owner).await.state,
            HostedState::Bound
        );
        assert!(registry::agy_process_ended(&bound));
        let placement = rig
            .prepare_with(&first, resume, None)
            .await
            .expect("first input after clear must start once the old execution is gone");
        let fresh = rig.serve(&placement);
        rig.deliver(&first, placement, rig.channel + 11).await;
        let new = rig.selector().await.unwrap();
        assert_ne!(new, old);
        assert!(
            provider_resume_fence::load_for_owner_pg(&rig.pool, &rig.owner)
                .await
                .unwrap()
                .is_none()
        );
        rig.send("recall again", rig.channel + 12).await.1.unwrap();
        assert_eq!(rig.selector().await.as_deref(), Some(new.as_str()));
        assert_eq!(rig.received(), ["one", "recall", "recall again"]);
        assert_eq!(
            rig.texts(),
            ["answer to one", "previous: empty", "previous: recall"]
        );
        rig.end(&fresh).await;
    });
}

#[test]
fn official_resume_without_its_file_opens_a_new_conversation_pg() {
    for opens in [false, true] {
        official_turns(async |rig: &Rig, log: Log| {
            let known = rig.selector().await;
            assert!(known.is_some());
            rig.end(&log).await;
            let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
            Arc::get_mut(&mut shared).unwrap().provider = rig.dialect.provider();
            let projection = AgyProjection(shared);
            let request = rig.request("two");
            let mut placement = rig.prepare(&request).await.unwrap();
            rig.serve(&placement);
            if opens {
                let turn = turn_lease(rig.channel, rig.channel + 9).key;
                let place = (&rig.pool, &rig.gate, id(rig.epoch));
                let cancel = CancelToken::new();
                let opened =
                    open_recorded(&placement, &request, place, (turn, &cancel), &projection);
                opened.await.unwrap();
                placement = rig.prepare(&request).await.unwrap();
                assert!(placement.reattach);
            }
            let sent = rig.produce_with(&request, placement, rig.channel + 11, &projection);
            let plan = sent.await.unwrap();
            let told = plan
                .footer
                .payload
                .contains("이전 대화를 이어 가지 못했어요");
            assert_eq!(told, !opens, "{}", plan.footer.payload);
            assert!(rig.finish(&plan).await);
            let opened = rig.selector().await;
            assert!(opened.is_some() && opened != known);
            assert_eq!(rig.received(), ["one", "two"]);
            assert_eq!(rig.texts(), ["answer to one", "answer to two"]);
            rig.send("three", rig.channel + 12).await.1.unwrap();
            rig.recover().await;
            assert_eq!(rig.received(), ["one", "two", "three"]);
            assert_eq!(
                posts_of(
                    rig,
                    crate::services::tui_o::store::agy_delivery::plan::LOST_NOTICE
                ),
                usize::from(!opens),
                "preopened={opens}"
            );
        });
    }
}

#[test]
fn official_resume_keeps_selector_until_absence_pg() {
    official_turns(async |rig: &Rig, log: Log| {
        let refuse = rig.root.join("refuse");
        let known = rig.selector().await;
        assert!(known.is_some());
        rig.end(&log).await;
        let (cli, version) = match rig.dialect {
            Dialect::Claude => (
                "AGENTDESK_CLAUDE_PATH",
                "Claude CLI 2.1.327 이상이 필요해요. 지금 버전은 0.1.0이에요.",
            ),
            Dialect::Codex => (
                "AGENTDESK_CODEX_PATH",
                "Codex CLI 0.166.0 이상이 필요해요. 지금 버전은 0.1.0이에요.",
            ),
            _ => unreachable!(),
        };
        let stale = rig.root.join("stale-cli");
        std::fs::write(&stale, "#!/bin/sh\necho 0.1.0\n").unwrap();
        std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o755)).unwrap();
        let missing = rig.root.join("missing-cli");
        for (path, expected) in [(&missing, "CLI not found"), (&stale, version)] {
            let _bad =
                crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(cli, path);
            let refusal = rig.prepare(&rig.request("two")).await;
            assert!(
                matches!(refusal, Err(ProduceFailure::Refused(reason)) if reason.contains(expected)),
                "{:?} {expected}",
                rig.dialect
            );
            assert_eq!(rig.selector().await, known);
            assert_eq!(rig.received(), ["one"]);
        }
        for error in [
            serde_json::json!({"code": -32600, "message": "busy",
                "data": {"reason": "thread_active_writer"}}),
            serde_json::json!({"code": -32603, "message": "Internal error"}),
        ] {
            std::fs::write(&refuse, error.to_string()).unwrap();
            let (started, held) = rig.send("two", rig.channel + 11).await;
            assert!(matches!(held, Err(ProduceFailure::Unsent(_))), "{held:?}");
            let relay = started.unwrap();
            relay.stopped().await;
            assert!(relay.sealed());
            rig.end(&relay).await;
            assert!(unfinished(&rig.root, rig.channel).unwrap().is_empty());
            assert_eq!(rig.selector().await, known);
        }
        std::fs::remove_file(&refuse).unwrap();
        let (relay, resumed) = rig.send("two", rig.channel + 11).await;
        resumed.unwrap();
        assert_eq!(rig.selector().await, known);
        rig.end(&relay.unwrap()).await;

        let gone = serde_json::json!({"code": -32002, "message": "Resource not found"});
        std::fs::write(&refuse, gone.to_string()).unwrap();
        let (relay, reopened) = rig.send("three", rig.channel + 12).await;
        let footer = &reopened.unwrap().footer.payload;
        assert!(
            footer.contains("이전 대화를 이어 가지 못했어요"),
            "{footer}"
        );
        std::fs::remove_file(&refuse).unwrap();
        let second = rig.selector().await;
        assert!(second.is_some() && second != known);
        rig.end(&relay.unwrap()).await;

        let row = lookup(&rig.owner, SessionIdentityKind::DiscordChannel);
        let HostedLookup::Found(row) = load_hosted_execution_pg(&rig.pool, row).await else {
            panic!("missing channel row");
        };
        let retired = registry::retire(&rig.pool, &row, retire::Scope::Ended).await;
        assert!(retired.is_ok(), "{retired:?}");
        let HostedRecord::Known(ended) = &row.record else {
            panic!("unreadable channel row");
        };
        let cleared = clear_after_retirement_pg(&rig.pool, row.session_id(), ended).await;
        assert!(cleared.unwrap());
        assert_eq!(rig.selector().await, None);
        rig.send("four", rig.channel + 13).await.1.unwrap();
        let third = rig.selector().await;
        assert!(third.is_some() && third != known && third != second);
        let inputs = ["one", "two", "three", "four"];
        assert_eq!(rig.received(), inputs);
        assert_eq!(
            rig.texts(),
            inputs.map(|input| format!("answer to {input}"))
        );
    });
}

#[test]
fn recorded_write_uncertainty_never_resends_pg() {
    official_turns(async |rig: &Rig, _log: Log| {
        let home = rig.root.join("range-profile");
        let lookup = home.join(if rig.dialect == Dialect::Claude {
            "projects"
        } else {
            "sessions"
        });
        std::fs::create_dir(&home).unwrap();
        std::fs::write(&lookup, "not a directory").unwrap();
        let known = rig.selector().await.unwrap();
        let first = rig.channel + 11;
        let observed = AgyProjection(rig.shared());
        let deliver = async |text: &str, message| {
            let mut request = rig.request(text);
            let placement = rig.prepare(&request).await.unwrap();
            assert!(placement.reattach);
            request.auth_overlay.home = Some(home.clone());
            rig.produce_with(&request, placement, message, &observed)
                .await
        };
        assert!(matches!(
            deliver("two", first).await,
            Err(ProduceFailure::Unsent(_))
        ));
        assert_eq!(rig.received(), ["one"]);
        std::fs::rename(&lookup, home.join("blocker")).unwrap();
        let file = if rig.dialect == Dialect::Claude {
            crate::services::claude_tui::transcript_tail::claude_transcript_path(
                &rig.root,
                &known,
                Some(&home),
            )
            .unwrap()
        } else {
            lookup
                .join("2026/01/02")
                .join(format!("rollout-2026-01-02T03-04-05-{known}.jsonl"))
        };
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{}\n").unwrap();
        sqlx::query("ALTER TABLE kv_meta ADD CONSTRAINT deny_fixture_range CHECK
            (CASE WHEN setting_name='channel_pref:tuimode' THEN NOT (value::jsonb ? 'ranges') ELSE TRUE END) NOT VALID")
            .execute(&rig.pool).await.unwrap();
        let rejected = deliver("two", first).await;
        assert!(
            matches!(&rejected, Err(ProduceFailure::Unsent(reason)) if reason.contains("deny_fixture_range")),
            "{rejected:?}"
        );
        assert_eq!(rig.received(), ["one"]);
        sqlx::query("ALTER TABLE kv_meta DROP CONSTRAINT deny_fixture_range")
            .execute(&rig.pool)
            .await
            .unwrap();
        for (text, message) in [("two", first), ("three", first + 1)] {
            let plan = deliver(text, message).await.unwrap();
            assert!(rig.finish(&plan).await);
        }
        rig.recover().await;
        assert_eq!(rig.received(), ["one", "two", "three"]);
        assert_eq!(
            rig.texts(),
            ["answer to one", "answer to two", "answer to three"]
        );
    });
    official_turns(async |rig: &Rig, log: Log| {
        let fault = rig.root.join("fault");
        rig.end(&log).await;
        std::fs::write(&fault, "deaf").unwrap();
        let (relay, unsent) = rig.send("two", rig.channel + 11).await;
        assert!(
            matches!(unsent, Err(ProduceFailure::Unsent(_))),
            "{unsent:?}"
        );
        assert!(unfinished(&rig.root, rig.channel).unwrap().is_empty());
        std::fs::remove_file(&fault).unwrap();
        rig.end(&relay.unwrap()).await;
        let (relay, retried) = rig.send("two", rig.channel + 11).await;
        retried.unwrap();
        rig.end(&relay.unwrap()).await;

        std::fs::write(&fault, "torn").unwrap();
        let message = rig.channel + 12;
        let (relay, unknown) = rig.send(&"three ".repeat(40_000), message).await;
        assert!(
            matches!(unknown, Ok(_) | Err(ProduceFailure::Held(_))),
            "{unknown:?}"
        );
        let relay = relay.unwrap();
        relay.stopped().await;
        rig.end(&relay).await;
        while !unfinished(&rig.root, rig.channel).unwrap().is_empty() {
            rig.recover().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let posts = contents(&rig.wire).into_iter();
        let notices = posts.filter(|post| post.contains("전달됐는지 확인하지 못했어요."));
        assert_eq!(notices.count(), 1);
        let settled = settled_input(&rig.root, rig.channel, id(message)).unwrap();
        assert!(matches!(settled, Some(SettledInput::Reported)));
        assert_eq!(rig.received(), ["one", "two"]);
    });
}

#[test]
fn official_recovery_preserves_receipts_and_terminal_state_pg() {
    official_turns(async |rig: &Rig, _log: Log| {
        let hold = rig.root.join("hold");
        std::fs::write(&hold, "silence").unwrap();
        let request = rig.request("pauses");
        let placement = rig.prepare(&request).await.unwrap();
        assert!(placement.reattach);
        tokio::select! {
            ended = rig.produce(&request, placement, rig.channel + 11) => panic!("{ended:?}"),
            () = rig.posted("before the pause") => {}
        }
        rig.gate.lost();
        rig.gate.acquired();
        let open = || unfinished(&rig.root, rig.channel).unwrap().len();
        let ended = || recorded_state(rig.channel).unwrap().terminal.is_some();
        {
            let mut recovering = std::pin::pin!(rig.recover());
            tokio::select! {
                () = &mut recovering => panic!("a silent turn was closed"),
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            assert!(open() == 1 && !ended());
            std::fs::remove_file(&hold).unwrap();
            recovering.await;
        }
        while open() != 0 {
            rig.recover().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ended());
        let posts = contents(&rig.wire);
        for text in ["before the pause", "after the pause"] {
            assert_eq!(posts.iter().filter(|post| *post == text).count(), 1);
        }
        assert_eq!(rig.received(), ["one", "pauses"]);
    });
    for dialect in [Dialect::Claude, Dialect::Codex] {
        for change in ["cli", "environment", "profile", "directory"] {
            settled_on(
                dialect,
                true,
                None,
                None,
                "one",
                async |rig: &mut Rig, log: Log| {
                    let known = rig.selector().await.expect("the first conversation");
                    let hold = interrupted(rig, &log).await;
                    let original = stored(&rig.pool, &rig.owner).await;
                    let mut request = rig.request("recall");
                    let mut cli_override = None;
                    match change {
                        "cli" => {
                            let cli = match dialect {
                                Dialect::Claude => "AGENTDESK_CLAUDE_PATH",
                                Dialect::Codex => "AGENTDESK_CODEX_PATH",
                                _ => unreachable!(),
                            };
                            let updated = rig.root.join("updated-cli");
                            std::fs::write(&updated, "#!/bin/sh\necho 10.0.0\n").unwrap();
                            std::fs::set_permissions(
                                &updated,
                                std::fs::Permissions::from_mode(0o755),
                            )
                            .unwrap();
                            cli_override = Some(
                                crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                                    cli, &updated,
                                ),
                            );
                        }
                        "environment" => request
                            .env
                            .push(("ADK_TEST_LAUNCH_VALUE".into(), "changed".into())),
                        "profile" => {
                            request.auth_overlay.profile_id = "fixture-profile".into();
                            request
                                .auth_overlay
                                .env
                                .insert("ADK_TEST_PROFILE".into(), "changed".into());
                        }
                        "directory" => {
                            request.working_directory = rig.root.join("moved");
                            std::fs::create_dir(&request.working_directory).unwrap();
                        }
                        _ => unreachable!(),
                    }

                    let attempt = rig.prepare(&request).await;
                    assert!(
                        matches!(attempt, Err(ProduceFailure::Unsent(reason)) if reason == "agy recorded execution is still unsettled"),
                        "{dialect:?} {change}"
                    );
                    assert_eq!(stored(&rig.pool, &rig.owner).await, original);
                    assert!(!log.sealed());
                    assert_eq!(rig.received(), ["one", "pauses"]);
                    restart_while_answering(rig, hold).await;
                    assert_eq!(posts_of(rig, "before the pause"), 1);
                    assert_eq!(posts_of(rig, "after the pause"), 1);

                    let placement = rig.prepare(&request).await.unwrap();
                    assert!(!placement.reattach);
                    assert!(placement.resumes());
                    assert_ne!(placement.nonce(), log.1.execution_nonce);
                    assert!(log.sealed());
                    assert_eq!(rig.selector().await.as_deref(), Some(known.as_str()));
                    rig.deliver(&request, placement, rig.channel + 12).await;
                    assert_eq!(rig.selector().await.as_deref(), Some(known.as_str()));
                    assert_eq!(rig.received(), ["one", "pauses", "recall"]);
                    assert_eq!(posts_of(rig, "previous: pauses"), 1);
                    assert_eq!(log.sent().1, 2);
                    let current = stored(&rig.pool, &rig.owner).await;
                    assert_ne!(current.execution_nonce, original.execution_nonce);
                    assert!(agy_acp::close_relay(&current).await.unwrap());
                    registry::wait_ended(&current).await;
                    drop(cli_override);
                },
            );
        }
    }
}

#[test]
fn official_cards_and_long_leading_space_piece_pg() {
    official_turns(async |rig: &Rig, _log: Log| {
        let request = rig.request("indents");
        let placement = rig.prepare(&request).await.unwrap();
        let produced = rig.produce(&request, placement, rig.channel + 11).await;
        let plan = produced.unwrap();
        let indented = plan.body[1].payload.clone();
        assert!(indented.starts_with(' '));
        *rig.wire.lose_ack_for.lock().unwrap() = Some(indented.clone());
        assert!(!rig.finish(&plan).await);
        assert!(rig.wire.lose_ack_for.lock().unwrap().is_none());
        assert!(rig.finish(&plan).await);
        let posts = contents(&rig.wire);
        assert_eq!(posts.iter().filter(|post| **post == indented).count(), 1);
        let thoughts = posts.iter().filter(|post| post.contains("pondering"));
        assert_eq!(thoughts.collect::<Vec<_>>(), ["-# 💭 생각\npondering"]);
    });
}

async fn retire_recording(rig: &Rig, log: &Log) -> Option<String> {
    let known = rig.selector().await;
    assert!(known.is_some());
    rig.end(log).await;
    let key = lookup(&rig.owner, SessionIdentityKind::DiscordChannel);
    let HostedLookup::Found(row) = load_hosted_execution_pg(&rig.pool, key).await else {
        panic!("missing execution");
    };
    let ended = registry::retire(&rig.pool, &row, retire::Scope::Ended).await;
    ended.unwrap();
    known
}

async fn prepared_screen(rig: &Rig, log: &Log, request: &ProviderTurnRequest) -> Placement {
    let known = retire_recording(rig, log).await;
    let screen = rig.prepare(request).await.unwrap();
    assert!(screen.launch.screen() && screen.selector == known);
    screen
}

#[test]
fn an_ended_agy_screen_opens_in_its_parents_mode_on_the_next_input_pg() {
    let parent = CHANNEL - 1;
    let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
    let choose = |mode| {
        begin_move(parent, HostKind::HerdrCore, None, Some(mode));
        end_switch(parent, true);
    };
    choose(Mode::Tui);
    settled_turn(Dialect::Agy, "one", async |rig: &mut Rig, log: Log| {
        let request = rig.request("two");
        let screen = prepared_screen(rig, &log, &request).await;
        let known = screen.selector.clone();
        let opened = launch_bound(&rig.pool, CHANNEL, &screen.launch, &rig.gate, rig.epoch);
        opened.await.unwrap();
        choose(Mode::Stream);
        let kept = rig.prepare(&request).await.unwrap();
        assert!(kept.reattach && kept.launch.screen());

        let end = |world: &mut World| world.sessions.last_mut().unwrap().end(None);
        end(&mut rig.world.lock().unwrap());
        let next = rig.prepare(&request).await.unwrap();
        assert_eq!(next.selector, known);
        assert!(!next.launch.screen());
    });
}

#[test]
fn only_a_channel_that_chose_the_screen_leaves_its_old_agy_conversation_pg() {
    settled_turn(Dialect::Agy, "one", async |rig: &mut Rig, log: Log| {
        let folder = |placement: &Placement| {
            let spec = placement.launch.dir().parent().unwrap().join("spec.json");
            let spec: serde_json::Value =
                serde_json::from_slice(&std::fs::read(spec).unwrap()).unwrap();
            let args = spec["args"].as_array().unwrap();
            args.last().unwrap().as_str().unwrap().to_owned()
        };
        let known = rig.selector().await;
        assert!(known.is_some());
        rig.end(&log).await;
        let parent = CHANNEL - 1;
        begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
        end_switch(parent, true);
        let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
        note_live(CHANNEL, None);
        let request = rig.request("two");
        let kept = rig.prepare(&request).await.unwrap();
        assert_eq!(kept.selector, known);
        assert_eq!(folder(&kept), "antigravity-acp");

        begin_move(CHANNEL, HostKind::HerdrCore, None, Some(Mode::Tui));
        let fresh = rig.prepare(&request).await;
        end_switch(CHANNEL, false);
        let fresh = fresh.unwrap();
        assert!(fresh.numbers() && fresh.selector.is_none());
        assert_eq!(folder(&fresh), "antigravity-cli");
        assert_eq!(rig.world.lock().unwrap().sessions.len(), 1);

        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &rig.root);
        let conversation = Uuid::new_v4().to_string();
        let logs = register_agy(rig, &conversation, false).await;
        let _child = force_relation_for_test(rig.channel, Relation::Child { parent: CHANNEL });
        begin_move(CHANNEL, HostKind::HerdrCore, None, Some(Mode::Stream));
        let selected = rig.selector().await;
        let placement = rig.prepare(&rig.request("thread")).await.unwrap();
        assert_eq!(selected.as_ref(), Some(&conversation));
        assert_eq!(placement.selector, selected);
        assert_eq!(folder(&placement), "antigravity-cli");
        begin_move(CHANNEL, HostKind::HerdrCore, None, Some(Mode::Tui));
        let screen = rig.prepare(&rig.request("thread")).await.unwrap();
        assert!(screen.launch.screen());
        assert_eq!(screen.selector, selected);
        std::fs::rename(logs.join("transcript.jsonl"), logs.join("hidden")).unwrap();
        let missing = rig.prepare(&rig.request("thread")).await;
        end_switch(CHANNEL, false);
        end_switch(rig.channel, false);
        assert!(missing.is_err());
    });
}

const EXTERNAL_OFFSET: u64 = 25;

async fn register_agy(rig: &mut Rig, conversation: &str, live: bool) -> PathBuf {
    use crate::db::dispatched_sessions::hosted_execution::external;
    use crate::domain::host_observation::{EffortResume, OriginalSession, ProcessStamp};
    let logs = rig
        .root
        .join(".gemini/antigravity-cli/brain")
        .join(conversation)
        .join(".system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript.jsonl");
    if !path.exists() {
        std::fs::write(&path, "{}\n").unwrap();
    }
    rig.channel += EXTERNAL_OFFSET;
    rig.owner.channel_id = rig.channel.to_string();
    rig.owner.logical_key.push_str("-thread");
    let window = crate::services::chat::external_sessions::binding::Window::initial(&path)
        .await
        .unwrap();
    let mut tx = rig.pool.begin().await.unwrap();
    external::register(
        &mut tx,
        &rig.owner,
        &rig.session_key(),
        rig.root.to_str().unwrap(),
        conversation,
        async { Ok(()) },
    )
    .await
    .unwrap()
    .unwrap();
    window.store(&mut *tx, rig.channel).await.unwrap();
    tx.commit().await.unwrap();
    let pid = std::process::id();
    let start = if live {
        use crate::utils::process_image::provenance::{StartIdentity, process_start_for_test};
        match process_start_for_test(pid).unwrap().identity {
            StartIdentity::LinuxTicks(n) => format!("linux-ticks:{n}"),
            StartIdentity::Darwin { seconds, micros } => format!("darwin:{seconds}.{micros:06}"),
        }
    } else {
        "previous".into()
    };
    let original = OriginalSession {
        process: ProcessStamp { pid, start },
        path,
        cwd: rig.root.clone(),
        home: Some(rig.root.join(".gemini")),
        node: rig.owner.owner_node.clone(),
    };
    let resume = EffortResume {
        native_session: conversation.to_owned(),
        original: Some(Box::new(original)),
        required: true,
        operation: Uuid::new_v4().to_string(),
        retired_nonce: String::new(),
    };
    begin_move(rig.channel, HostKind::HerdrCore, Some(resume), None);
    logs
}

#[test]
fn unbinding_an_official_agy_relay_frees_the_conversation_for_another_thread_pg() {
    settled_turn(Dialect::Agy, "one", async |rig: &mut Rig, log: Log| {
        rig.end(&log).await;
        note_live(CHANNEL, None);
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &rig.root);
        let conversation = Uuid::new_v4().to_string();
        begin_move(CHANNEL, HostKind::HerdrCore, None, Some(Mode::Stream));
        register_agy(rig, &conversation, false).await;
        let _child = force_relation_for_test(rig.channel, Relation::Child { parent: CHANNEL });
        let placement = rig.prepare(&rig.request("thread")).await.unwrap();
        assert_eq!(placement.selector.as_ref(), Some(&conversation));
        std::fs::write(rig.root.join("resume-id"), &conversation).unwrap();
        use crate::services::chat::external_sessions::binding;
        use crate::services::session_host::hosted::external_probe;
        let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
        let inner = Arc::get_mut(&mut shared).unwrap();
        inner.provider = rig.dialect.provider();
        inner.set_token_hash_for_test(&rig.owner.discord_token_hash);
        let relay = rig.serve(&placement);
        let plan = rig
            .produce_with(
                &rig.request("thread"),
                placement,
                rig.channel + 1,
                &AgyProjection(shared.clone()),
            )
            .await
            .unwrap();
        assert!(rig.finish(&plan).await);
        binding::request(&rig.pool, &rig.owner.channel_id)
            .await
            .unwrap()
            .unwrap();
        binding::settle_ended(&shared, &rig.pool, &shared.provider, None).await;
        use crate::services::chat::finish::test_support::native_turn::exit_notices;
        let notices = exit_notices(&rig.pool, rig.channel).await;
        assert!(
            notices
                .iter()
                .any(|text| text.contains(&format!("`agy --conversation {conversation}`")))
        );
        let sealed = relay.sealed();
        end_switch(CHANNEL, false);
        register_agy(rig, &conversation, false).await;
        let free = external_probe::available(rig.channel, rig.dialect.id()).await;
        end_switch(rig.channel, false);
        assert_eq!((sealed, free), (true, true));
    });
}

#[test]
fn typed_screen_reply_survives_the_first_history_failure_pg() {
    typed_screen(TypedCase::History);
}

#[test]
fn agy_typed_screen_resumes_an_input_with_a_split_reply_once_pg() {
    typed_screen(TypedCase::Restart);
}

#[test]
fn agy_idle_exit_closes_the_menu_and_keeps_later_input_private_pg() {
    typed_screen(TypedCase::IdleExit);
}

#[test]
fn agy_typed_screen_excludes_the_discord_exchange_pg() {
    typed_screen(TypedCase::Discord);
}

#[test]
fn agy_typed_screen_allows_the_next_prompt_after_exit_pg() {
    typed_screen(TypedCase::Exit);
}

#[test]
fn agy_typed_screen_stops_keep_partial_text_and_distinguish_failure_pg() {
    typed_screen(TypedCase::Stop);
}

#[test]
fn agy_typed_screen_recovers_a_remote_unbind_after_watch_failure_pg() {
    typed_screen(TypedCase::Remote);
}

#[test]
fn agy_typed_screen_delivers_the_reply_before_external_unbind_pg() {
    typed_screen(TypedCase::Unbind);
}

#[test]
fn agy_typed_screen_accepts_the_next_input_after_a_background_cancel_pg() {
    typed_screen(TypedCase::Canceled);
}

#[test]
fn agy_typed_screen_recovers_an_unread_input_when_launch_precedes_restore_pg() {
    typed_screen(TypedCase::Offline);
}

#[test]
fn agy_typed_screen_posts_the_late_command_reply_as_a_new_turn_pg() {
    typed_screen(TypedCase::Followup);
}

#[test]
fn agy_typed_screen_keeps_the_first_input_after_disconnect_private_pg() {
    for switch_off in [false, true] {
        typed_screen(TypedCase::BeforeFile(switch_off));
    }
}

#[test]
fn agy_typed_screen_resumes_legacy_windows_without_private_history_pg() {
    for closed in [true, false] {
        typed_screen(TypedCase::Legacy(closed));
    }
}

#[test]
fn agy_typed_screen_releases_a_deleted_transcript_pg() {
    typed_screen(TypedCase::Deleted);
}

#[tokio::test]
async fn agy_typed_screen_reports_each_cancelled_tool() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("transcript_full.jsonl");
    let rows = [
        serde_json::json!({"type":"USER_INPUT","step_index":1,"content":"<USER_REQUEST>\nrun both\n</USER_REQUEST>"}),
        serde_json::json!({"type":"PLANNER_RESPONSE","step_index":2,"status":"DONE","tool_calls":[{"name":"run_command"},{"name":"read_file"}]}),
        serde_json::json!({"type":"GENERIC","step_index":3,"status":"CANCELED"}),
        serde_json::json!({"type":"GENERIC","step_index":4,"status":"CANCELLED"}),
    ];
    std::fs::write(&path, rows.map(|row| format!("{row}\n")).concat()).unwrap();
    let channel = std::num::NonZeroU64::new(CHANNEL).unwrap();
    let (_, prompts) = Screen::typed(
        (path, 0),
        (channel, Uuid::new_v4(), Uuid::new_v4()),
        &Default::default(),
        (false, false, false),
        async { Ok(u64::MAX) },
    )
    .await
    .unwrap();
    let cards = prompts[0].output.recorded_tool_spans(None);
    let status: Vec<_> = cards.iter().map(|card| card.status.as_deref()).collect();
    assert_eq!(status, [Some("cancelled"); 2]);
}

#[tokio::test]
async fn agy_typed_screen_settles_with_or_without_a_task_result() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("transcript_full.jsonl");
    let a = screen_rows("A65");
    let b = screen_rows("QZH8");
    let mut final_step: serde_json::Value = serde_json::from_str(b[3]).unwrap();
    final_step["step_index"] = serde_json::json!(67);
    let reply = format!("{final_step}\n");
    let next = serde_json::json!({"step_index":68, "type":"USER_INPUT", "status":"DONE", "content":"<USER_REQUEST>\nnext\n</USER_REQUEST>"});
    let source = (
        std::num::NonZeroU64::new(CHANNEL).unwrap(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for (name, notice, answer, timeout, gone) in [
        ("exit code", b[6], true, false, false),
        ("canceled", a[4], true, false, false),
        ("restart notice", a[5], true, false, false),
        ("still running", "", true, false, false),
        ("Esc", a[4], false, true, false),
        ("no result", "", false, true, false),
        ("no answer", "", false, true, false),
        ("window exit", "", false, false, true),
        ("release timeout", "", true, true, false),
    ] {
        let rows = if name == "exit code" { &b } else { &a };
        let output = if answer { reply.as_str() } else { "" };
        let prefix = if name == "no answer" {
            &rows[..1]
        } else {
            &rows[..3]
        };
        let log = [prefix.concat(), notice.into(), output.into()].concat();
        std::fs::write(&path, &log).unwrap();
        let read = async |signals| {
            Screen::typed(
                (path.clone(), 0),
                source,
                &Default::default(),
                signals,
                async { Ok(u64::MAX) },
            )
            .await
            .unwrap()
            .1
        };
        let busy = read((false, false, false)).await;
        assert!(busy[0].terminal.is_none(), "{name}");
        let done = read((!gone, timeout, gone)).await;
        assert!(done[0].terminal.is_some(), "{name}");
        assert_eq!(
            done[0].output.body.contains("실행 중입니다."),
            answer,
            "{name}"
        );
        std::fs::write(&path, format!("{log}{next}\n")).unwrap();
        let continued = read((false, false, false)).await;
        assert!(
            continued[0].terminal.is_some() && continued[1].output.body.contains("next"),
            "{name}"
        );
    }
}

#[test]
fn agy_typed_screen_prompts_once_per_blocked_period_pg() {
    typed_screen(TypedCase::Question);
}

enum TypedCase {
    Question,
    History,
    BeforeFile(bool),
    Legacy(bool),
    Deleted,
    Followup,
    Offline,
    Canceled,
    Stop,
    Remote,
    Unbind,
    Restart,
    IdleExit,
    Discord,
    Exit,
}

fn typed_boot(channel: u64) -> BootChannels {
    let config = serde_json::from_value(serde_json::json!({
            "server": {}, "agents": [{"id":"test","name":"Test","channels":{"antigravity":{"id":channel.to_string(),"runtime":"tui"}}}],
            "tui_o":{"writer":{"channels":[channel],"all_tui":false}}
        })).unwrap();
    BootChannels::validate(&config).unwrap()
}

fn typed_screen(case: TypedCase) {
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use std::io::Write;

    let parent = CHANNEL - 1;
    let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
    begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
    end_switch(parent, true);
    let workers = matches!(case, TypedCase::Remote).then(|| typed_boot(CHANNEL + EXTERNAL_OFFSET));
    let run = async |rig: &mut Rig, log: Log| {
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &rig.root);
        let boundary = matches!(
            case,
            TypedCase::BeforeFile(_) | TypedCase::Legacy(_) | TypedCase::Deleted
        );
        let external = boundary
            || matches!(
                case,
                TypedCase::Unbind | TypedCase::Stop | TypedCase::Remote
            );
        let path = if external {
            let _ = retire_recording(rig, &log).await;
            let logs = register_agy(rig, &Uuid::new_v4().to_string(), true).await;
            let path = logs.join("transcript_full.jsonl");
            if !boundary {
                std::fs::write(&path, "").unwrap();
            }
            path
        } else {
            let request = rig.request("<USER_REQUEST>\nfrom discord\n</USER_REQUEST>");
            let screen = prepared_screen(rig, &log, &request).await;
            let id = screen.selector.as_deref().unwrap();
            let path = rig
                .root
                .join(".gemini/antigravity-cli/brain")
                .join(id)
                .join(".system_generated/logs/transcript_full.jsonl");
            answer_screen(
                rig,
                &mut rig.world.lock().unwrap(),
                id,
                |s| s.report("idle"),
                "discord answer",
            );
            rig.deliver(&request, screen, CHANNEL + 11).await;
            path
        };
        let channel = rig.channel;
        let _boot = test_override::force_boot(typed_boot(channel));
        let gate = ownership::gate(rig.dialect.id());
        let root = rig.root.canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let namespace = format!("antigravity/{}", rig.owner.discord_token_hash);
        let active = ActivationRoot::activate(&authority, &root, &namespace).unwrap();
        let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
        let inner = Arc::get_mut(&mut shared).unwrap();
        inner.provider = rig.dialect.provider();
        inner.set_token_hash_for_test(&rig.owner.discord_token_hash);
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );
        let resume = async || {
            gate.acquired();
            let connect = std::future::ready(Some(recovery_tests::share(&rig.wire)));
            Box::pin(recovery_ports::recover_channels(&shared, None, connect)).await;
        };
        let mock = if matches!(case, TypedCase::Question) {
            use crate::services::chat::{terminal::relay_e2e::discord_mock, test_fixtures};
            let api = test_fixtures::discord_http::MockDiscord::start().await;
            let (_, gateway, server) =
                discord_mock::start(discord_mock::DiscordMockState::new()).await;
            let context = test_fixtures::gateway_context_for_test(api.http.clone(), gateway).await;
            test_fixtures::ready_gateway_for_test(&shared, context);
            Some((api, server))
        } else {
            None
        };
        if !boundary && !matches!(case, TypedCase::Offline | TypedCase::Remote) {
            resume().await;
        }
        let input = serde_json::json!({"type":"USER_INPUT","step_index":2,"status":"DONE","content":"<USER_REQUEST>\nfrom terminal\n</USER_REQUEST>"});
        let answer = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":3,"status":"DONE","content":"terminal answer"}).to_string();
        let expect = async |text: &str| {
            tokio::time::timeout(Duration::from_secs(5), rig.posted(text))
                .await
                .unwrap_or_else(|_| panic!("missing {text}: {:?}", contents(&rig.wire)));
        };
        use crate::services::chat::external_sessions::binding;
        use crate::test_support::wait::poll_within;
        let released = async || {
            let state = binding::state(&rig.pool, channel).await.unwrap();
            (state.as_deref() == Some("released"))
                .then_some(())
                .ok_or_else(|| format!("still {state:?}"))
        };
        let settle = || {
            Box::pin(binding::settle_ended(
                &shared,
                &rig.pool,
                &shared.provider,
                None,
            ))
        };
        let unbind = async || {
            binding::request(&rig.pool, &rig.owner.channel_id)
                .await
                .unwrap()
                .unwrap();
        };
        let typed = |i, word| serde_json::json!({"type":"USER_INPUT","step_index":i,"status":"DONE","content":format!("<USER_REQUEST>\n{word}\n</USER_REQUEST>")});
        if boundary {
            let body = format!("{input}\n{answer}\n");
            match case {
                TypedCase::BeforeFile(off) => {
                    if off {
                        binding::switch_window(&rig.pool, channel, false)
                            .await
                            .unwrap();
                    } else {
                        unbind().await;
                    }
                    std::fs::write(&path, &body).unwrap();
                    if off {
                        unbind().await;
                    }
                    resume().await;
                    assert!(!binding::agy_notice(&rig.pool, channel).await.unwrap());
                }
                TypedCase::Legacy(closed) => {
                    use crate::db::postgres::shared_config::Setting;
                    let history = format!("{}\n", typed(1, "pre-bind secret"));
                    let mut edges = vec![history.len()];
                    if closed {
                        edges.push(history.len() + body.len());
                    }
                    std::fs::write(&path, history + &body).unwrap();
                    let old = serde_json::json!({"path":path,"edges":edges});
                    Setting("agy_window", &rig.owner.channel_id)
                        .put(&rig.pool, &old.to_string(), false)
                        .await
                        .unwrap();
                    unbind().await;
                    if closed {
                        assert!(binding::agy_notice(&rig.pool, channel).await.unwrap());
                    } else {
                        resume().await;
                        expect("terminal answer").await;
                    }
                }
                TypedCase::Deleted => {
                    std::fs::write(&path, "{}\n").unwrap();
                    for on in [false, true] {
                        binding::switch_window(&rig.pool, channel, on)
                            .await
                            .unwrap();
                    }
                    std::fs::rename(&path, path.with_extension("offline")).unwrap();
                    unbind().await;
                }
                _ => unreachable!(),
            }
            if !matches!(case, TypedCase::Legacy(false)) {
                settle().await;
            }
            poll_within(released, Duration::from_secs(5), "finish disconnect")
                .await
                .unwrap();
            let public = usize::from(matches!(case, TypedCase::Legacy(false)));
            assert_eq!(posts_of(rig, "pre-bind secret"), 0);
            assert_eq!(posts_of(rig, "from terminal"), public);
            assert_eq!(posts_of(rig, "terminal answer"), public);
            gate.lost();
            end_switch(channel, false);
            return;
        }
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        if matches!(case, TypedCase::Remote) {
            writeln!(file, "{{}}").unwrap();
            use crate::services::chat::external_sessions::binding::switch_window;
            switch_window(&rig.pool, channel, false).await.unwrap();
            switch_window(&rig.pool, channel, true).await.unwrap();
        }
        writeln!(file, "{input}").unwrap();
        if let Some((api, server)) = mock {
            expect("from terminal").await;
            let report = |state| {
                rig.world
                    .lock()
                    .unwrap()
                    .sessions
                    .last_mut()
                    .unwrap()
                    .report(state)
            };
            let until = async |want: usize| {
                poll_within(
                    async || {
                        let requests = api.successful_requests_for(channel);
                        let asked = requests
                            .iter()
                            .filter(|r| {
                                r.contains("작업 창에서 권한을 확인하거나 질문에 답해 주세요.")
                                    && r.contains("답변 대기")
                            })
                            .count();
                        (asked == want)
                            .then_some(())
                            .ok_or_else(|| format!("asked {asked}, expected {want}: {requests:?}"))
                    },
                    Duration::from_secs(5),
                    "question notice",
                )
                .await
                .unwrap();
            };
            let step = |i, text| serde_json::json!({"type":"PLANNER_RESPONSE","step_index":i,"status":"DONE","content":text,"tool_calls":[{"name":"run_command","args":{}}]});
            report("blocked");
            writeln!(file, "{{}}").unwrap();
            until(1).await;
            writeln!(file, "{}", step(3, "still waiting")).unwrap();
            expect("still waiting").await;
            report("working");
            writeln!(file, "{}", step(4, "between questions")).unwrap();
            expect("between questions").await;
            until(1).await;
            report("blocked");
            writeln!(file, "{{}}").unwrap();
            until(2).await;
            gate.lost();
            server.abort();
            return;
        }
        if matches!(case, TypedCase::History) {
            expect("from terminal").await;
            rig.wire.fail_next_history.store(true, Ordering::SeqCst);
            let tool = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":3,"status":"DONE","tool_calls":[{"name":"read_file","args":{"Path":"example.txt"}}]});
            writeln!(file, "{tool}").unwrap();
            poll_within(
                async || {
                    (!rig.wire.fail_next_history.load(Ordering::SeqCst))
                        .then_some(())
                        .ok_or_else(|| "no tool lookup".to_owned())
                },
                WAIT_CAP,
                "tool history",
            )
            .await
            .unwrap();
            let result =
                serde_json::json!({"type":"GENERIC","step_index":4,"status":"DONE","exit_code":0});
            let reply = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":5,"status":"DONE","content":"terminal answer"});
            writeln!(file, "{result}\n{reply}").unwrap();
            expect("terminal answer").await;
            assert_eq!(posts_of(rig, "terminal answer"), 1);
            gate.lost();
            return;
        }
        if external {
            if matches!(case, TypedCase::Remote) {
                use crate::services::chat::state::test_rest;
                use crate::services::chat::test_fixtures::{
                    discord_http::{MockDiscord, message_json},
                    discord_user_json,
                };
                let logs = path.parent().unwrap();
                let hidden = logs.with_extension("offline");
                std::fs::rename(logs, &hidden).unwrap();
                resume().await;
                {
                    let _remote = crate::config::session_hosts::force_for_test(Some("node-b"), &[]);
                    unbind().await;
                }
                std::fs::rename(&hidden, logs).unwrap();
                writeln!(file, "{answer}").unwrap();
                let next = Arc::new(std::sync::atomic::AtomicU64::new(900_001));
                let mock = MockDiscord::start_with_request(move |method, uri, body| {
                    let time = "2026-10-02T00:00:00+00:00";
                    let value = if uri.path().ends_with("/users/@me") {
                        discord_user_json(9, "fixture", true)
                    } else if method == "GET" && uri.path().ends_with("/messages") {
                        serde_json::json!([message_json(900_000, channel, 7, "prior", time)])
                    } else {
                        let value: serde_json::Value =
                            serde_json::from_slice(body).unwrap_or_default();
                        let id = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        message_json(
                            id,
                            channel,
                            9,
                            value["content"].as_str().unwrap_or_default(),
                            time,
                        )
                    };
                    std::future::ready(Some((200, value)))
                })
                .await;
                let _rest = test_rest::install(mock.http.clone());
                settle().await;
                let private = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":5,"status":"DONE","content":"private answer"});
                writeln!(file, "{}\n{private}", typed(4, "private request")).unwrap();
                poll_within(released, Duration::from_secs(5), "recover remote unbind")
                    .await
                    .unwrap_or_else(|e| panic!("{e}: {:?}", mock.calls_for(channel)));
                let mut delivered = contents(&rig.wire);
                delivered.extend(mock.successful_requests_for(channel));
                let posted = delivered.join("\n");
                assert!(!posted.contains("private"), "{posted}");
                for text in ["from terminal", "terminal answer"] {
                    assert_eq!(posted.matches(text).count(), 1, "{posted}");
                }
                gate.lost();
                end_switch(channel, false);
                return;
            }
            if matches!(case, TypedCase::Stop) {
                let part = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":3,"status":"INTERRUPTED","content":"partial paragraph"});
                let failure =
                    serde_json::json!({"type":"ERROR_MESSAGE","step_index":5,"status":"ERROR"});
                writeln!(file, "{part}\n{}\n{failure}", typed(4, "next request")).unwrap();
                expect("답을 끝까지 받지 못했어요. 잠시 뒤 다시 보내 주세요.").await;
                let rows = screen_rows("QZHA");
                writeln!(file, "{}", typed(60, "tool request")).unwrap();
                file.write_all(rows[5..].concat().as_bytes()).unwrap();
                poll_within(
                    async || {
                        (posts_of(rig, "답변을 멈췄어요.") == 2)
                            .then_some(())
                            .ok_or("missing stop".into())
                    },
                    Duration::from_secs(5),
                    "stop without next input",
                )
                .await
                .unwrap();
                gate.lost();
                resume().await;
                unbind().await;
                poll_within(released, Duration::from_secs(5), "release after restart")
                    .await
                    .unwrap();
                for word in [
                    "from terminal",
                    "partial paragraph",
                    "next request",
                    "tool request",
                    "답변 실행 실패",
                ] {
                    assert_eq!(posts_of(rig, word), 1, "{word}");
                }
                assert_eq!(posts_of(rig, "답변을 멈췄어요."), 2);
                gate.lost();
                end_switch(channel, false);
                return;
            }
            expect("from terminal").await;
            unbind().await;
            let step = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":3,"status":"DONE","content":"unbinding now","tool_calls":[{"name":"run_command","args":{}}]});
            writeln!(file, "{step}").unwrap();
            expect("unbinding now").await;
            let result =
                serde_json::json!({"type":"GENERIC","step_index":4,"status":"DONE","exit_code":0});
            let reply = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":5,"status":"DONE","content":"unbind reserved"});
            gate.lost();
            let private = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":7,"status":"DONE","content":"private answer"});
            writeln!(
                file,
                "{result}\n{reply}\n{}\n{private}",
                typed(6, "private request")
            )
            .unwrap();
            unbind().await;
            binding::switch_window(&rig.pool, channel, true)
                .await
                .unwrap();
            resume().await;
            expect("unbind reserved").await;
            let done = poll_within(
                released,
                Duration::from_secs(5),
                "release after last answer",
            )
            .await;
            assert_eq!(posts_of(rig, "private"), 0);
            done.unwrap();
            assert_eq!(posts_of(rig, "from terminal"), 1);
            assert_eq!(posts_of(rig, "unbinding now"), 1);
            assert_eq!(posts_of(rig, "unbind reserved"), 1);
            gate.lost();
            end_switch(channel, false);
            return;
        }
        let exit_screen = || {
            let mut world = rig.world.lock().unwrap();
            world.sessions.last_mut().unwrap().end(None);
        };
        let check_private = async |file: &mut std::fs::File, index| {
            let transition = shared
                .session_transition_locks
                .lock(ChannelId::new(channel));
            let _closed = transition.lock_owned().await;
            writeln!(file, "{}", typed(index, "private after exit")).unwrap();
            assert!(!binding::agy_notice(&rig.pool, channel).await.unwrap());
        };
        if matches!(
            case,
            TypedCase::Exit | TypedCase::Canceled | TypedCase::Followup
        ) {
            use crate::services::chat::external_sessions::binding::agy_notice;
            expect("from terminal").await;
            if matches!(case, TypedCase::Followup) {
                let rows = screen_rows("QZH8");
                file.write_all(rows[1..4].concat().as_bytes()).unwrap();
                expect("sleep 60 실행 중입니다.").await;
                let settled = async || {
                    poll_within(
                        async || agy_notice(&rig.pool, CHANNEL).await,
                        Duration::from_secs(5),
                        "direct reply with a running command",
                    )
                    .await
                    .unwrap()
                };
                assert!(!settled().await);
                file.write_all(rows[6].as_bytes()).unwrap();
                gate.lost();
                resume().await;
                file.write_all(rows[7].as_bytes()).unwrap();
                expect("QZH8END").await;
                assert!(!settled().await);
                assert_eq!(posts_of(rig, "QZH8END"), 1);
                assert_eq!(posts_of(rig, "⌨️ tui direct input"), 1);
            } else if matches!(case, TypedCase::Canceled) {
                let rows = screen_rows("A65");
                for index in [1, 2, 4] {
                    file.write_all(rows[index].as_bytes()).unwrap();
                }
                let reply = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":66,"status":"DONE","content":"server stopped"});
                writeln!(file, "{reply}").unwrap();
                expect("server stopped").await;
            } else {
                exit_screen();
                gate.lost();
                resume().await;
            }
            let missing = poll_within(
                async || agy_notice(&rig.pool, CHANNEL).await,
                Duration::from_secs(5),
                "direct turn after cancellation or window exit",
            )
            .await
            .unwrap();
            assert!(!missing);
            if matches!(case, TypedCase::Exit) {
                check_private(&mut file, 3).await;
            }
            assert_eq!(posts_of(rig, "from terminal"), 1);
            rig.prepare(&rig.request("next")).await.unwrap();
            gate.lost();
            return;
        }
        if matches!(case, TypedCase::Offline) {
            use crate::services::chat::external_sessions::binding::switch_window;
            switch_window(&rig.pool, channel, true).await.unwrap();
            resume().await;
        }
        write!(file, "{}", &answer[..20]).unwrap();
        if matches!(case, TypedCase::Restart) {
            expect("from terminal").await;
            gate.lost();
            resume().await;
            assert_eq!(posts_of(rig, "terminal answer"), 0);
        }
        writeln!(file, "{}", &answer[20..]).unwrap();
        expect("terminal answer").await;
        let posts = contents(&rig.wire);
        assert_eq!(
            posts
                .iter()
                .filter(|p| p.contains("⌨️ tui direct input") && p.contains("from terminal"))
                .count(),
            1
        );
        assert_eq!(
            [
                "from discord",
                "discord answer",
                "from terminal",
                "terminal answer"
            ]
            .map(|s| posts_of(rig, s)),
            [0, 1, 1, 1]
        );
        if matches!(case, TypedCase::Restart) {
            use crate::services::tui_o::store::agy_delivery::{active, purge_done};
            poll_within(
                async || {
                    let open = active(&root, channel).unwrap();
                    open.is_empty().then_some(()).ok_or("still open".into())
                },
                Duration::from_secs(5),
                "archive both replies",
            )
            .await
            .unwrap();
            gate.lost();
            let later = std::time::SystemTime::now() + Duration::from_secs(31 * 86400);
            purge_done(&root, later).unwrap();
            resume().await;
            let reply = serde_json::json!({"type":"PLANNER_RESPONSE","step_index":5,"status":"DONE","content":"month later answer"});
            writeln!(file, "{}\n{reply}", typed(4, "month later")).unwrap();
            expect("month later answer").await;
            assert_eq!(
                [
                    "from discord",
                    "discord answer",
                    "from terminal",
                    "terminal answer"
                ]
                .map(|s| posts_of(rig, s)),
                [0, 1, 1, 1]
            );
        }
        if matches!(case, TypedCase::Restart | TypedCase::IdleExit) {
            use crate::services::chat::button_cards::fixtures::AGY_MODELS;
            use crate::services::chat::watch::activity::choice_window::CHOICE_WINDOWS;
            {
                let mut world = rig.world.lock().unwrap();
                let screen = world.sessions.last_mut().unwrap();
                screen.report("idle");
                screen.screen = AGY_MODELS.to_owned();
            }
            let mut windows = CHOICE_WINDOWS.subscribe();
            let asked = windows.wait_for(|all| {
                let window = all.active.get(&channel).and_then(Option::as_ref);
                window.is_some_and(|window| window.question.is_some())
            });
            tokio::time::timeout(Duration::from_secs(10), asked)
                .await
                .expect("an idle screen never offered its menu")
                .unwrap();
            if matches!(case, TypedCase::Restart) {
                gate.lost();
            } else {
                exit_screen();
            }
            let closed =
                windows.wait_for(|all| all.active.get(&channel).is_none_or(Option::is_none));
            tokio::time::timeout(Duration::from_secs(5), closed)
                .await
                .expect("the model menu outlived the screen")
                .unwrap();
            if matches!(case, TypedCase::Restart) {
                return;
            }
            check_private(&mut file, 4).await;
        }
        gate.lost();
    };
    settled_on(Dialect::Agy, false, None, workers, "one", run);
}

#[test]
fn a_restarted_screen_keeps_published_cards_and_finishes_once_pg() {
    let parent = CHANNEL - 1;
    let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
    begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
    end_switch(parent, true);
    settled_turn(Dialect::Agy, "one", async |rig: &mut Rig, log: Log| {
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &rig.root);
        let request = rig.request("repeat");
        let screen = prepared_screen(rig, &log, &request).await;
        let logs = rig
            .root
            .join(".gemini/antigravity-cli/brain")
            .join(screen.selector.as_ref().unwrap())
            .join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript_full.jsonl");
        let step = |index, kind: &str, content: &str| {
            let when = if index < 2 {
                "2000-01-01T00:00:00Z".into()
            } else {
                chrono::Utc::now().to_rfc3339()
            };
            let mut row = serde_json::json!({"step_index":index, "created_at":when, "type":kind, "content":content, "status":"DONE"});
            if index == 3 {
                row["tool_calls"] =
                    serde_json::json!([{"name":"read_file","args":{"Path":"example.txt"}}]);
            }
            format!("{row}\n")
        };
        std::fs::write(
            &path,
            step(0, "USER_INPUT", "repeat") + &step(1, "PLANNER_RESPONSE", "stale reply"),
        )
        .unwrap();
        use crate::services::chat::external_sessions::binding;
        binding::Window::initial(&path)
            .await
            .unwrap()
            .store(&rig.pool, CHANNEL)
            .await
            .unwrap();
        let log = path.clone();
        rig.world.lock().unwrap().program(
            |screen| screen.report("idle"),
            move |screen| {
                use std::io::Write;
                screen.report("working");
                let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
                write!(
                    file,
                    "{}{}",
                    step(2, "USER_INPUT", "repeat"),
                    step(3, "PLANNER_RESPONSE", "first card")
                )
                .unwrap();
            },
        );
        tokio::select! {
            result = rig.produce(&request, screen, CHANNEL + 11) => panic!("{result:?}"),
            () = rig.posted("first card") => {}
        }
        rig.gate.lost();
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "agents": [{"id":"test","name":"Test","channels":{"antigravity":{"id":CHANNEL.to_string(),"runtime":"tui"}}}],
            "tui_o":{"writer":{"channels":[CHANNEL],"all_tui":false}}
        })).unwrap();
        let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
        ownership::gate(rig.dialect.id()).acquired();
        {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            write!(
                file,
                "{}{}",
                step(4, "GENERIC", "private result"),
                step(5, "PLANNER_RESPONSE", "remaining reply")
            )
            .unwrap();
        }
        rig.world
            .lock()
            .unwrap()
            .sessions
            .last_mut()
            .unwrap()
            .report("done");
        rig.recover().await;
        rig.recover().await;
        assert!(!binding::agy_notice(&rig.pool, CHANNEL).await.unwrap());
        let typed = rig
            .world
            .lock()
            .unwrap()
            .sessions
            .last()
            .unwrap()
            .typed
            .clone();
        let counts = [
            "first card",
            "remaining reply",
            "stale reply",
            "private result",
        ]
        .map(|text| posts_of(rig, text));
        assert_eq!(
            (typed, counts, unfinished(&rig.root, CHANNEL).unwrap().len()),
            (vec!["repeat".to_owned()], [1, 1, 0, 0], 0)
        );
    });
}

fn answer_screen(
    rig: &Rig,
    world: &mut World,
    selector: &str,
    start: impl FnMut(&mut CoreSession) + Send + 'static,
    reply: &'static str,
) {
    let logs = rig
        .root
        .join(".gemini/antigravity-cli/brain")
        .join(selector)
        .join(".system_generated/logs");
    std::fs::create_dir_all(&logs).unwrap();
    world.program(start, move |screen| {
        let input = serde_json::json!({"step_index":0,"type":"USER_INPUT","content":screen.typed.last().unwrap(),"status":"DONE"});
        let answer = serde_json::json!({"step_index":1,"type":"PLANNER_RESPONSE","content":reply,"status":"DONE"});
        std::fs::write(logs.join("transcript_full.jsonl"), format!("{input}\n{answer}\n")).unwrap();
        screen.report("done");
    });
}

#[test]
fn switching_an_agy_screen_to_rex_delivers_input_and_answer_once_pg() {
    use crate::services::chat::runtime_store::channel_prefs::terminals;
    use crate::services::session_host::{surface_policy::current_mode, terminal_switch::Switch};
    let channel = CHANNEL + 2000;
    let parent = channel - 1;
    let _thread = force_relation_for_test(channel, Relation::Child { parent });
    begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
    end_switch(parent, true);
    let rex = FakeCore::start(HostKind::Rex);
    rex.world().pid = Some(std::process::id());
    settled_on(
        Dialect::Agy,
        false,
        Some(&rex),
        None,
        "one",
        async |rig: &mut Rig, log: Log| {
            let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "HOME", &rig.root,
            );
            let known = retire_recording(rig, &log).await;
            let provider = rig.dialect.provider();
            let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
            let inner = Arc::get_mut(&mut shared).unwrap();
            inner.provider = provider.clone();
            inner.set_token_hash_for_test(&rig.owner.discord_token_hash);
            let at = |dest| (Some(&rig.pool), &provider, dest);
            let screen_mode = |dest, old| current_mode(&provider, dest, old) == Ok(Mode::Tui);
            let other = channel + 1;
            let refused = Switch::admit(at(other), "rex", None, screen_mode(other, false))
                .await
                .err()
                .expect("official agy cannot switch engines");
            assert!(refused.contains("터미널 엔진을 쓰지 않아요"), "{refused}");
            let id = known.as_deref().unwrap();
            let old = keeps_own_conversation(&rig.pool, id).await;
            let switch =
                Switch::admit(at(channel), "rex", known.clone(), screen_mode(channel, old))
                    .await
                    .unwrap();
            let outcome = switch.outcome.clone();
            switch.begin(None).await.unwrap().settle(true).await;
            let reply = outcome.response().await.unwrap();
            assert!(reply.contains("rex"), "{reply}");
            let request = rig.request("on rex");
            let screen = rig.prepare(&request).await.unwrap();
            assert!(screen.launch.screen(), "{reply}");
            answer_screen(
                rig,
                &mut rex.world(),
                id,
                |screen| screen.report("idle"),
                "rex reply",
            );
            let projection = AgyProjection(shared);
            let plan = rig
                .produce_with(&request, screen, channel + 11, &projection)
                .await
                .unwrap();
            assert!(rig.finish(&plan).await);
            let saved = terminals(&rig.pool).await.unwrap();
            assert_eq!(
                saved.get(&channel).map(String::as_str),
                Some(HostKind::Rex.as_str()),
                "{reply}"
            );
            note_live(channel, None);
            let typed = {
                let world = rex.world();
                let [session] = world.sessions.as_slice() else {
                    panic!("{reply}")
                };
                let argv = session.argv.to_string();
                assert!(
                    argv.contains("--conversation") && argv.contains(id),
                    "{argv}"
                );
                session.typed.clone()
            };
            assert_eq!(
                (typed, posts_of(rig, "rex reply"), rig.selector().await),
                (vec!["on rex".to_owned()], 1, known)
            );
        },
    );
}

#[test]
fn a_screen_waiting_for_trust_delivers_its_first_input_once_pg() {
    use crate::services::session_host::{terminal_switch::Switch, thread_host::reattach_route};
    let parent = CHANNEL - 1;
    let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
    begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
    end_switch(parent, true);
    settled_turn(Dialect::Agy, "one", async |rig: &mut Rig, log: Log| {
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &rig.root);
        let route = reattach_route(CHANNEL).unwrap();
        let _socket = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "HC_SOCKET",
            &route.endpoint.socket_path,
        );
        let request = rig.request("waiting");
        let screen = prepared_screen(rig, &log, &request).await;
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let folder = cwd.clone();
        answer_screen(
            rig,
            &mut rig.world.lock().unwrap(),
            screen.selector.as_deref().unwrap(),
            move |screen| {
                screen.cwd = serde_json::json!(folder);
                screen.ask("permission", "trust this folder");
            },
            "trust reply",
        );
        let provider = rig.dialect.provider();
        let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let projection = AgyProjection(shared);
        begin_move(CHANNEL, HostKind::HerdrCore, None, Some(Mode::Tui));
        let run = rig.produce_with(&request, screen, CHANNEL + 11, &projection);
        tokio::pin!(run);
        let (can_turn_off, plan) = tokio::select! {
            result = &mut run => (false, result),
            () = rig.posted("hc attach ") => {
                let off = Switch::admit_mode((Some(&rig.pool), &provider, CHANNEL),
                    (Mode::Stream, false), None, Box::new(|| Box::pin(async { Ok(false) }))).await;
                let allowed = off.is_ok();
                drop(off);
                {
                    let mut world = rig.world.lock().unwrap();
                    let screen = world.sessions.last_mut().unwrap();
                    assert!(screen.keys.is_empty() && screen.typed.is_empty());
                    screen.report("idle");
                }
                (allowed, run.await)
            }
        };
        end_switch(CHANNEL, false);
        note_live(CHANNEL, None);
        change_surface(&rig.pool, CHANNEL, |saved| saved.mode = None)
            .await
            .unwrap();
        restore_direct_mode(&rig.pool, CHANNEL).await.unwrap();
        assert!(rig.finish(&plan.unwrap()).await);
        let posted = contents(&rig.wire);
        let notices = posted
            .iter()
            .filter(|post| {
                post.contains("test-node")
                    && post.contains("hc attach t")
                    && post.contains(cwd.to_str().unwrap())
                    && post.contains("훅이 명령")
            })
            .count();
        let typed = rig
            .world
            .lock()
            .unwrap()
            .sessions
            .last()
            .unwrap()
            .typed
            .clone();
        assert_eq!(
            (can_turn_off, notices, typed, posts_of(rig, "trust reply")),
            (true, 1, vec!["waiting".to_owned()], 1),
            "{posted:?}"
        );
    });
}

pub(crate) fn agy_screen_takes_people(busy: Busy) {
    screen_with_people(busy, ScreenEnd::Normal);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScreenEnd {
    Normal,
    Background,
    Restart,
    NonceLost,
    AuthorityLost,
    Cancel,
}

#[test]
fn screen_answer_releases_the_queue_with_a_live_child_even_after_restart_pg() {
    use crate::test_support::wait::join_within;
    for end in [ScreenEnd::Background, ScreenEnd::Restart] {
        join_within(
            std::thread::spawn(move || screen_with_people(Busy::RoutineFirst, end)),
            WAIT_CAP,
        );
    }
}

#[test]
fn an_answered_turn_cut_off_by_an_authority_change_stays_finished_after_restarts_pg() {
    screen_with_people(Busy::RoutineFirst, ScreenEnd::AuthorityLost);
}

#[test]
fn an_answer_finished_across_a_restart_closes_the_turn_whose_session_lost_its_nonce_pg() {
    screen_with_people(Busy::RoutineFirst, ScreenEnd::NonceLost);
}

#[test]
fn stopping_a_screen_only_posts_a_failure_for_the_unanswered_input_pg() {
    screen_with_people(Busy::Subagents, ScreenEnd::Cancel);
}

fn screen_with_people(busy: Busy, end: ScreenEnd) {
    use crate::db::agents::can_join_turn;
    use crate::services::agy_acp::recorded_steering::active;
    use crate::services::chat::external_sessions::binding::Window;
    use crate::services::chat::state::test_rest;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use crate::services::turn_orchestrator::QueuePersistenceContext;
    use crate::services::turn_orchestrator::queued_head::root_test_support::{hydrate, queue};
    use adk_test_support::test_support::wait::poll_within;
    use std::io::Write;

    let parent = CHANNEL - 1;
    let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
    begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
    end_switch(parent, true);
    settled_turn(Dialect::Agy, "one", async |rig: &mut Rig, log: Log| {
        let _home =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &rig.root);
        let cut_off = matches!(end, ScreenEnd::NonceLost | ScreenEnd::AuthorityLost);
        let background = cut_off || matches!(end, ScreenEnd::Background | ScreenEnd::Restart);
        if background {
            rig.inputs = vec![format!("dlg:{parent}:0123456789abcdef:worker")];
        }
        let request = rig.request("start");
        let screen = prepared_screen(rig, &log, &request).await;
        rig.gate = ownership::gate(rig.dialect.id());
        rig.epoch = rig.gate.acquired();
        let session = screen.selector.clone().unwrap();
        let logs = rig
            .root
            .join(".gemini/antigravity-cli/brain")
            .join(&session)
            .join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        let path = logs.join("transcript_full.jsonl");
        std::fs::write(&path, "").unwrap();
        let window = Window::initial(&path).await.unwrap();
        window.store(&rig.pool, CHANNEL).await.unwrap();
        let file = path.clone();
        let step = move |index: u64, kind: &str, text: &str, tool: Option<&str>| {
            let mut log = std::fs::File::options().append(true).open(&file).unwrap();
            let call = tool
                .map(|name| serde_json::json!({"name":name,"args":{"CommandLine":"agy -p child"}}));
            let row = serde_json::json!({"step_index":index,"type":kind,"content":text,
                "created_at":chrono::Utc::now(),"tool_calls":Vec::from_iter(call),
                "source":if kind == "SYSTEM_MESSAGE" { "SYSTEM" } else { "MODEL" },
                "status":if kind == "GENERIC" { "RUNNING" } else { "DONE" }});
            writeln!(log, "{row}").unwrap();
        };
        let start = step.clone();
        rig.world.lock().unwrap().program(
            |screen| screen.report("idle"),
            move |screen| {
                if screen.typed.len() > 1 {
                    return;
                }
                screen.report("working");
                start(0, "USER_INPUT", "<USER_REQUEST>start</USER_REQUEST>", None);
                start(1, "PLANNER_RESPONSE", "first card", Some("run_command"));
                if busy == Busy::Subagents || background {
                    let task = "Created At: now\nTool is running as a background task with task id: child\n";
                    start(2, "GENERIC", task, None);
                }
            },
        );
        let (target, provider) = (ChannelId::new(CHANNEL), rig.dialect.provider());
        let open = || {
            let mut shared = rig.shared();
            let own = Arc::get_mut(&mut shared).unwrap();
            own.receiver_gate = rig.gate.clone();
            own.owner_wake = |_, _| {};
            let reconciled = &own.restart.reconcile_done;
            reconciled.store(true, std::sync::atomic::Ordering::Release);
            shared
        };
        let mut shared = open();
        let first = CHANNEL + 11;
        if matches!(end, ScreenEnd::Background | ScreenEnd::Cancel) {
            crate::services::chat::finish::native_prepare::fixtures::activate(&shared, &rig.root);
        }
        let discord = if cut_off || end == ScreenEnd::Cancel {
            MockDiscord::channel(CHANNEL).await
        } else {
            MockDiscord::start_with(Arc::new(|_, path| {
                path.ends_with("/messages")
                    .then(|| (200, serde_json::json!([])))
            }))
            .await
        };
        let _http = test_rest::install(discord.http.clone());
        crate::config_live_reload::install(crate::config::Config::default());
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        if busy == Busy::Switched {
            let http = (&*discord.http, session.as_str());
            switch_ai(&rig.pool, CHANNEL, &provider, first, http).await;
        }
        let typed = || {
            let world = rig.world.lock().unwrap();
            world.sessions.last().unwrap().typed.clone()
        };
        let projection = AgyProjection(shared.clone());
        let lease = turn_lease(CHANNEL, first);
        let cancel = (end == ScreenEnd::Cancel).then(|| {
            Arc::new(CancelToken::from_persisted_turn_nonce(Some(
                lease.key.nonce.to_string(),
            )))
        });
        let mut run = Box::pin(async {
            if end == ScreenEnd::Normal {
                rig.produce_with(&request, screen, first, &projection).await
            } else {
                rig.produce_unsettled(&request, screen, lease, &projection, cancel.clone())
                    .await
            }
        });
        tokio::select! {
            result = &mut run => panic!("{result:?}"),
            () = rig.posted("first card") => {}
        }
        let (waits, mut people) = if end == ScreenEnd::Restart {
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            hydrate(&shared.mailbox(target), persistence, target).await;
            (
                Vec::new(),
                send_people(&shared, CHANNEL, first + 4..first + 5).await,
            )
        } else if cut_off {
            use crate::services::chat::queue::input_owner::origin::InputOrigin;
            use crate::services::turn_orchestrator::test_support::queue_item;
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            hydrate(&shared.mailbox(target), persistence, target).await;
            let origin = format!("decision:{}", Uuid::new_v4());
            let context = serde_json::json!({"origin":"headless","source":"decision",
                "metadata":{"human_input":{"source":"decision","origin_id":origin}}});
            assert_eq!(
                InputOrigin::from_context(Some(&context)),
                InputOrigin::Decision
            );
            let mut decision = queue_item(CHANNEL, first + 1, 1, 5, "decision".to_owned());
            decision.author_is_bot = false;
            let mailbox = shared.mailbox(target);
            let ticket = "decision".to_owned();
            let admitted = mailbox.v2_admit_ticket_with_context(decision, ticket, context);
            admitted.await.unwrap();
            (vec![(first + 1, "decision".to_owned())], Vec::new())
        } else {
            wait_behind(&shared, CHANNEL, first, busy).await
        };
        assert!(can_join_turn(&rig.pool, CHANNEL, provider.as_str()).await);
        let join = async |shared: &Arc<crate::services::chat::SharedData>,
                          people: &[(u64, String)]| {
            let joined = async || {
                (shared.runtime_ports.steer_waiting)(shared, target).await;
                let (typed, left) = (typed(), queue(&shared.mailbox(target)).await);
                let entered = typed.len() == 1 + people.len()
                    && typed[1..]
                        .iter()
                        .zip(people)
                        .all(|(typed, (_, text))| typed.contains(text.as_str()));
                (entered && left == waits)
                    .then_some(())
                    .ok_or_else(|| format!("{busy:?}: waiting {left:?} typed {typed:?}"))
            };
            poll_within(
                joined,
                Duration::from_secs(5),
                "every person reaches the running agy screen once, in order",
            )
            .await
            .unwrap();
            if end == ScreenEnd::AuthorityLost {
                return;
            }
            if busy == Busy::Subagents {
                let ended = "<SYSTEM_MESSAGE>\n[Message] sender=child content=Task id \"child\" has completed:\nCommand exited with code 7.\n</SYSTEM_MESSAGE>";
                step(3, "SYSTEM_MESSAGE", ended, None);
            }
            let submitted = typed();
            let split = submitted.len() - usize::from(cancel.is_some());
            let asked = submitted[1..split].join("\n");
            let asked = format!("<USER_REQUEST>\n{asked}\n</USER_REQUEST>");
            step(4, "USER_INPUT", &asked, None);
            step(5, "PLANNER_RESPONSE", "joined answer", None);
            if let Some(token) = &cancel {
                let next = format!("<USER_REQUEST>\n{}\n</USER_REQUEST>", submitted[split]);
                step(6, "USER_INPUT", &next, None);
                token.publish_cancel("explicit_stop");
            }
            let mut world = rig.world.lock().unwrap();
            world.sessions.last_mut().unwrap().report("done");
        };
        if busy == Busy::Restarted {
            drop(run);
            rig.gate.lost();
            let _boot = test_override::force_boot(typed_boot(CHANNEL));
            rig.gate.acquired();
            drop(projection);
            shared = open();
            let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
            hydrate(&shared.mailbox(target), persistence, target).await;
            people.extend(send_people(&shared, CHANNEL, first + 11..first + 14).await);
            tokio::join!(rig.recover(), async {
                while active(CHANNEL).is_none() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                join(&shared, &people).await;
            });
        } else if cut_off {
            use crate::services::chat::outbound::answer_port::agy::recovery::adopt_restarted_turns;
            if end == ScreenEnd::NonceLost {
                drop(run);
                rig.gate.lost();
                sqlx::query("UPDATE sessions SET active_turn_nonce=NULL WHERE channel_id=$1")
                    .bind(CHANNEL.to_string())
                    .execute(&rig.pool)
                    .await
                    .unwrap();
            } else {
                rig.gate.lost();
                let error = run.await.unwrap_err();
                assert!(
                    matches!(&error, ProduceFailure::Held(why) if why.contains("authority changed")),
                    "{error:?}"
                );
            }
            drop(projection);
            let _boot = test_override::force_boot(typed_boot(CHANNEL));
            let restart = async || {
                rig.gate.acquired();
                let shared = open();
                let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
                hydrate(&shared.mailbox(target), persistence, target).await;
                assert_eq!(adopt_restarted_turns(&shared, None).await, [CHANNEL]);
                shared
            };
            let recover = async |shared: &Arc<crate::services::chat::SharedData>| {
                let connect = std::future::ready(Some(recovery_tests::share(&rig.wire)));
                let recovered = recovery_ports::recover_channels(shared, Some(CHANNEL), connect);
                Box::pin(recovered).await;
            };
            shared = restart().await;
            people = send_people(&shared, CHANNEL, first + 11..first + 12).await;
            let following = async || {
                while active(CHANNEL).is_none()
                    || !shared.mailbox(target).has_active_turn().await.unwrap()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            if end == ScreenEnd::NonceLost {
                use crate::db::dispatched_sessions::recorded_turn::RecordedTurn;
                use crate::services::chat::agy_delivery::recovery::{
                    self, Recovery, ScreenRecovery,
                };

                let key = lookup(&rig.owner, SessionIdentityKind::DiscordChannel);
                let HostedLookup::Found(row) = load_hosted_execution_pg(&rig.pool, key).await
                else {
                    panic!("screen session missing before recovery");
                };
                let HostedRecord::Known(record) = row.record else {
                    panic!("screen execution missing before recovery");
                };
                let turn = recovery::screen_turn(&rig.root, &record, CHANNEL, None).unwrap();
                let host = hosted_screen(&record, &rig.gate, None).unwrap();
                let raw = serde_json::to_value(&record).unwrap();
                let other = Uuid::new_v4().to_string();
                assert!(
                    record
                        .claim_turn_pg(&rig.pool, &raw, Some(other.clone()))
                        .await
                        .unwrap()
                );
                let competing = ScreenRecovery {
                    pool: &rig.pool,
                    record: &record,
                    turn,
                    selector: Some(&session),
                    host: &host,
                };
                let attempt = Box::pin(recovery::recover(
                    (&rig.root, CHANNEL),
                    Recovery::Screen(competing),
                    (&rig.gate, rig.gate.current().epoch().unwrap()),
                    (None, false),
                    &rig.wire,
                    &Delivery,
                    &AgyProjection(shared.clone()),
                ))
                .await;
                assert!(
                    matches!(&attempt, Err(crate::services::tui_o::store::StoreError::Rejected(reason))
                        if reason == "agy screen recovery lost turn ownership"),
                    "{attempt:?}"
                );
                assert!(active(CHANNEL).is_none());
                assert!(!shared.mailbox(target).has_active_turn().await.unwrap());
                let owner = &record.owner;
                RecordedTurn {
                    channel_id: &owner.channel_id,
                    discord_token_hash: &owner.discord_token_hash,
                    turn_nonce: &other,
                }
                .settle_pg(&rig.pool, Some(record.execution_nonce.clone()), None, None)
                .await
                .unwrap();
                crate::services::chat::finish::native_prepare::fixtures::activate(
                    &shared, &rig.root,
                );
                tokio::join!(recover(&shared), async {
                    following().await;
                    let key = lookup(&rig.owner, SessionIdentityKind::DiscordChannel);
                    let HostedLookup::Found(row) = load_hosted_execution_pg(&rig.pool, key).await
                    else {
                        panic!("screen session missing during recovery");
                    };
                    let HostedRecord::Known(record) = row.record else {
                        panic!("screen execution missing during recovery");
                    };
                    let nonce = lease.key.nonce.to_string();
                    let beat = record.heartbeat_turn_pg(&rig.pool, Some(&session), &nonce);
                    assert!(
                        beat.await.unwrap(),
                        "the recovery stops before the answer because its session lost the turn"
                    );
                    join(&shared, &people).await;
                });
                let status = sqlx::query_scalar::<_, String>(
                    "SELECT status FROM sessions WHERE channel_id=$1",
                )
                .bind(CHANNEL.to_string())
                .fetch_one(&rig.pool)
                .await;
                assert_eq!(status.unwrap(), "idle");
            } else {
                tokio::select! {
                    () = recover(&shared) => panic!("the running turn ended at the first restart"),
                    () = async {
                        following().await;
                        join(&shared, &people).await;
                    } => {}
                }
                rig.gate.lost();
                let asked = format!("<USER_REQUEST>\n{}\n</USER_REQUEST>", typed()[1]);
                step(4, "USER_INPUT", &asked, None);
                step(5, "PLANNER_RESPONSE", "joined answer", None);
                let ended = "<SYSTEM_MESSAGE>\n[Message] sender=child content=Task id \"child\" has completed:\nCommand exited with code 7.\n</SYSTEM_MESSAGE>";
                step(6, "SYSTEM_MESSAGE", ended, None);
                step(7, "PLANNER_RESPONSE", "later work", Some("run_command"));
                shared = restart().await;
                crate::services::chat::finish::native_prepare::fixtures::activate(
                    &shared, &rig.root,
                );
                tokio::time::timeout(Duration::from_secs(5), recover(&shared))
                    .await
                    .expect("the answered turn came back as running after the restart");
            }
            assert!(!shared.mailbox(target).has_active_turn().await.unwrap());
            let posts = discord.successful_requests_for(CHANNEL);
            let failed = |post: &&String| post.contains("이 글에 대한 답을 마치지 못했어요");
            assert_eq!(posts.iter().filter(failed).count(), 0, "{posts:?}");
        } else {
            tokio::select! {
                result = &mut run => panic!("the turn ended before the people joined: {result:?}"),
                () = join(&shared, &people) => {}
            }
            if end == ScreenEnd::Restart {
                use crate::services::chat::outbound::answer_port::agy::recovery::adopt_restarted_turns;
                drop(run);
                rig.gate.lost();
                let _boot = test_override::force_boot(typed_boot(CHANNEL));
                rig.gate.acquired();
                drop(projection);
                shared = open();
                let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
                hydrate(&shared.mailbox(target), persistence, target).await;
                assert_eq!(adopt_restarted_turns(&shared, None).await, [CHANNEL]);
                assert!(!shared.mailbox(target).has_active_turn().await.unwrap());
                rig.recover().await;
                rig.recover().await;
            } else {
                let plan = if end == ScreenEnd::Background {
                    await_within(tokio::time::timeout(Duration::from_secs(5), run), WAIT_CAP)
                        .await
                        .expect("answer did not finish while the command was running")
                } else {
                    run.await
                }
                .unwrap();
                if end == ScreenEnd::Normal {
                    assert!(rig.finish(&plan).await);
                } else {
                    use crate::db::turns::TerminalOutcome;
                    let expected = if end == ScreenEnd::Cancel {
                        TerminalOutcome::Cancelled
                    } else {
                        TerminalOutcome::Completed
                    };
                    assert_eq!(plan.outcome(), expected);
                    let delivered = finish_recorded(
                        &rig.root,
                        &rig.gate,
                        rig.epoch,
                        &plan,
                        &rig.wire,
                        &Delivery,
                        &projection,
                    )
                    .await;
                    assert!(delivered.unwrap());
                }
                if end == ScreenEnd::Cancel {
                    let posts = discord.successful_requests_for(CHANNEL);
                    let failed = posts
                        .iter()
                        .filter(|s| s.contains("이 글에 대한 답을 마치지 못했어요"))
                        .collect::<Vec<_>>();
                    assert_eq!(failed.len(), 1, "{failed:?}");
                    assert!(failed[0].contains(&people.last().unwrap().0.to_string()));
                }
            }
        }
        assert_eq!(typed().len(), 1 + people.len());
        assert_eq!(
            (posts_of(rig, "first card"), posts_of(rig, "joined answer")),
            (1, 1)
        );
        let child_ended = usize::from(busy == Busy::Subagents);
        assert_eq!(posts_of(rig, "✗"), child_ended, "the child's end is shown");
        assert_eq!(queue(&shared.mailbox(target)).await, waits);
        assert!(unfinished(&rig.root, CHANNEL).unwrap().is_empty());
        if background {
            use crate::services::agy_acp::relay::launch::recorded_typing;
            use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
            let key = lookup(&rig.owner, SessionIdentityKind::DiscordChannel);
            let HostedLookup::Found(row) = load_hosted_execution_pg(&rig.pool, key).await else {
                panic!("screen session missing after settlement");
            };
            assert!(row.turn_nonce(&rig.pool).await.unwrap().is_none());
            assert!(active(CHANNEL).is_none());
            assert!(recorded_typing(CHANNEL, &rig.gate, "fixture").is_none());
            let mailbox = shared.mailbox(target);
            let grant = async |(id, text): &(u64, String)| {
                let front = grant_stalled_for_tests(mailbox.clone(), CHANNEL)
                    .await
                    .expect("the next input is still blocked after the answer");
                assert_eq!((front.1.message_id, &front.1.text), (*id, text));
                front
            };
            if end == ScreenEnd::Restart {
                let later = send_people(&shared, CHANNEL, first + 12..first + 13).await;
                grant(&later[0]).await;
            } else if cut_off {
                grant(&waits[0]).await;
            } else {
                use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
                use crate::services::chat::queue::input_owner::drive::claim_turn;

                let (dispatch, routines) = waits.split_last().unwrap();
                let front = grant(dispatch).await;
                let claim = claim_turn(&mailbox, dispatch.0, &front)
                    .await
                    .unwrap()
                    .unwrap();
                let (settled, result) = tokio::sync::oneshot::channel();
                OwnerTurn::local_for_test(mailbox.clone(), claim, settled)
                    .complete_locally()
                    .await;
                result.await.unwrap().unwrap();
                assert_eq!(queue(&mailbox).await, routines);
                grant(&routines[0]).await;
            }
        }
        rig.gate.lost();
        note_live(CHANNEL, None);
    });
}

fn screen_rows(case: &str) -> Vec<&'static str> {
    include_str!("../../../../../../../tests/fixtures/agy_screen.jsonl")
        .split_inclusive('\n')
        .filter(|row| serde_json::from_str::<serde_json::Value>(row).unwrap()["_case"] == case)
        .collect()
}

fn screen_request(row: &str) -> String {
    let step: serde_json::Value = serde_json::from_str(row).unwrap();
    let content = step["content"].as_str().unwrap();
    let (_, body) = content.split_once("<USER_REQUEST>\n").unwrap();
    body.split_once("\n</USER_REQUEST>").unwrap().0.to_owned()
}

fn screen_host(
    kind: HostKind,
    gate: &Arc<OwnershipGate>,
    nonce: Uuid,
) -> (FakeCore, ForcedSessionHosts, Screen) {
    let mut owner = test_support::owner(&CHANNEL.to_string());
    owner.provider = Dialect::Agy.id().into();
    let mut record = test_support::record(&owner, &nonce.simple().to_string(), HostedState::Bound);
    let host = FakeCore::start(kind);
    let config = host.take_over(&mut record, &[]);
    let screen = hosted_screen(&record, gate, None).unwrap();
    (host, config, screen)
}

fn screen_launch(root: &Path, id: &str) -> RelayLaunch {
    let mut plan = TestRelay::plan();
    plan.owner.channel_id = CHANNEL.to_string();
    plan.logical_channel = CHANNEL;
    let mut provider = agy_acp::lifecycle_tests::fake_launch(root, "screen");
    provider
        .env
        .push(("HOME".into(), root.display().to_string()));
    provider.on_screen(Some(id), &Default::default());
    RelayLaunch::on_screen(plan, &provider, Default::default(), true).unwrap()
}

fn screen_prompt<'a>(
    id: &'a str,
    prompt: &'a str,
    cancel: Option<&'a CancelToken>,
) -> RecordedRequest<'a> {
    RecordedRequest {
        key: turn_lease(CHANNEL, CHANNEL + 1).key,
        prompt,
        resume: Some(id),
        cancel,
        budget: WAIT_CAP,
        system: None,
        model: None,
        effort: None,
        cswap_account: None,
        fast: None,
        project: false,
    }
}

struct PermissionFirst<H> {
    handed_off: Option<H>,
    waiting: Arc<tokio::sync::Notify>,
    completed: bool,
}

impl<H: FnOnce() + Send> RecordedObserver for PermissionFirst<H> {
    fn on_handed_off(&mut self) {
        if let Some(handed_off) = self.handed_off.take() {
            handed_off();
        }
    }

    fn heartbeat_interval(&self) -> Duration {
        Duration::ZERO
    }

    async fn heartbeat(&mut self) -> Result<(), String> {
        self.waiting.notify_one();
        Ok(())
    }

    async fn discard(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }

    async fn bind(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }

    async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
        self.completed = prompt.completed();
        Ok(())
    }
}

pub(crate) async fn agy_screen_asks_permission_first(
    handed_off: impl FnOnce() + Send,
    while_waiting: impl Future<Output = ()>,
) {
    let rows = screen_rows("QZHC");
    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4().to_string();
    let logs = root.path().join(format!(
        ".gemini/antigravity-cli/brain/{id}/.system_generated/logs"
    ));
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("transcript_full.jsonl");
    std::fs::write(&log, "").unwrap();
    let launch = screen_launch(root.path(), &id);
    let gate = Arc::new(OwnershipGate::default());
    let (host, _config, screen) =
        screen_host(HostKind::HerdrCore, &gate, launch.header().execution_nonce);
    host.world().sessions[0].ask("permission", "");
    let transcript = rows.concat();
    host.world().on_input = Some(Box::new(move |screen| {
        std::fs::write(&log, &transcript).unwrap();
        screen.report("done");
    }));
    let user = screen_request(rows[0]);
    let waiting = Arc::new(tokio::sync::Notify::new());
    let mut observer = PermissionFirst {
        handed_off: Some(handed_off),
        waiting: waiting.clone(),
        completed: false,
    };
    let turn = prompt_on(
        (&launch, Some(&screen)),
        screen_prompt(&id, &user, None),
        (&gate, gate.acquired()),
        &mut observer,
    );
    let grant = async {
        waiting.notified().await;
        while_waiting.await;
        host.world().sessions[0].report("idle");
    };
    let (ended, ()) = await_within(async { tokio::join!(turn, grant) }, WAIT_CAP).await;
    ended.unwrap();
    assert!(observer.completed);
}

#[tokio::test(start_paused = true)]
async fn stopping_background_commands_releases_the_next_screen_input_without_their_results() {
    use std::io::Write;

    let mut stuck = Vec::new();
    for (case, kind, cut, reply, tools) in [
        ("S3", HostKind::HerdrCore, 9, "이슬모래 빗방울512", 0),
        ("A65", HostKind::Rex, 3, "종료1", 1),
        ("B35", HostKind::HerdrCore, 4, "모래빛자두 검증H1", 0),
    ] {
        let rows = screen_rows(case);
        let (initial, late) = rows.split_at(cut);
        let next = screen_request(late.iter().find(|r| r.contains("USER_INPUT")).unwrap());
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4().to_string();
        let folder = root.path().join(".gemini/antigravity-cli");
        let logs = folder.join(format!("brain/{id}/.system_generated/logs"));
        std::fs::create_dir_all(&logs).unwrap();
        let mut log = std::fs::File::create(logs.join("transcript_full.jsonl")).unwrap();
        let launch = screen_launch(root.path(), &id);
        let gate = Arc::new(OwnershipGate::default());
        let (host, _config, screen) = screen_host(kind, &gate, launch.header().execution_nonce);
        let authority = (gate.as_ref(), gate.acquired());
        host.world().interrupt_outcome = Some("still_working");
        host.world().on_key = Some(Box::new(|screen, _| screen.report("idle")));
        let cancel = Arc::new(CancelToken::new());
        let mut seen = Seen(|p: &RecordedPrompt| {
            let Some((_, end)) = &p.terminal else {
                cancel.publish_cancel("explicit_stop");
                return;
            };
            let cancelled = RecordedTerminal::Stop(StopReason::Cancelled);
            assert_eq!(end, &cancelled, "{case}");
            let spans = p.output.recorded_tool_spans(None);
            let last = spans.last().unwrap();
            assert_eq!(
                (last.status.as_deref(), last.exit_code),
                (Some("in_progress"), None)
            );
            let cards = p.output.render_with_speech(
                (false, 0),
                &Default::default(),
                |_| (Level::Detail, false),
                |_, _, fits| fits,
                |_, _, _| vec![],
            );
            let notices = cards.iter().flat_map(|c| {
                c.payload
                    .matches("답변을 멈췄어요. 이 명령은 남아 있을 수 있어요.")
            });
            assert_eq!(notices.count(), 1, "{case}");
        });
        let first = initial.concat();
        let run = async {
            if case == "S3" {
                let boundary = serde_json::json!({"step_index":260,"type":"USER_INPUT","created_at":1,"content":"start"});
                writeln!(log, "{boundary}").unwrap();
                log.write_all(first.as_bytes()).unwrap();
                host.world().sessions[0].report("working");
                let key = turn_lease(CHANNEL, CHANNEL + 1).key;
                screen
                    .recover(
                        (launch.header(), key),
                        (&folder, &id, "start", 1),
                        vec![],
                        vec![],
                        (authority, Some(&cancel)),
                        &mut seen,
                    )
                    .await
                    .unwrap()
                    .unwrap();
            } else {
                host.world().sessions[0].report("idle");
                let mut before = log.try_clone().unwrap();
                host.world().on_input = Some(Box::new(move |screen| {
                    before.write_all(first.as_bytes()).unwrap();
                    screen.report("working");
                }));
                let user = screen_request(initial[0]);
                let request = screen_prompt(&id, &user, Some(&cancel));
                prompt_on((&launch, Some(&screen)), request, authority, &mut seen)
                    .await
                    .unwrap();
            }
        };
        let ended = await_within(
            async {
                tokio::select! {
                    () = run => true,
                    () = tokio::time::sleep(Duration::from_secs(8)) => false,
                }
            },
            WAIT_CAP,
        )
        .await;
        if !ended {
            stuck.push(case);
            continue;
        }
        let rest = late.concat();
        host.world().on_input = Some(Box::new(move |screen| {
            log.write_all(rest.as_bytes()).unwrap();
            screen.report("done");
        }));
        let mut request = screen_prompt(&id, &next, None);
        request.key = turn_lease(CHANNEL, CHANNEL + 2).key;
        let mut replies = vec![];
        let mut followup = Seen(|p: &RecordedPrompt| {
            if p.terminal.is_some() {
                assert!(p.completed(), "{case}");
                let spans = p.output.recorded_tool_spans(None);
                assert_eq!(spans.len(), tools, "{case}");
                assert!(spans.iter().all(|s| s.exit_code == Some(0)));
                replies.push(p.output.body.clone());
            }
        });
        let send = prompt_on((&launch, Some(&screen)), request, authority, &mut followup);
        await_within(send, WAIT_CAP).await.unwrap();
        assert_eq!(replies, [reply], "{case}");
    }
    assert!(
        stuck.is_empty(),
        "still waiting for background commands: {stuck:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn stopping_a_second_screen_command_finishes_after_its_cancellation() {
    use std::io::Write;

    let mut failures = Vec::new();
    for (case, kind, before_stop) in [
        ("QZHA", HostKind::HerdrCore, 6),
        ("QZRA", HostKind::Rex, 6),
        ("QZHE", HostKind::HerdrCore, 8),
    ] {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4().to_string();
        let logs = root.path().join(format!(
            ".gemini/antigravity-cli/brain/{id}/.system_generated/logs"
        ));
        std::fs::create_dir_all(&logs).unwrap();
        let mut log = std::fs::File::create(logs.join("transcript_full.jsonl")).unwrap();
        let rows = screen_rows(case);
        let user = screen_request(rows[0]);
        let (initial, tail) = rows.split_at(before_stop);
        let initial = initial.concat();
        let (&cancelled, later) = tail.split_last().unwrap();
        let late = !later.is_empty();
        let after_stop = if late {
            later.concat()
        } else {
            cancelled.to_owned()
        };
        let launch = screen_launch(root.path(), &id);
        let gate = Arc::new(OwnershipGate::default());
        let (host, _config, screen) = screen_host(kind, &gate, launch.header().execution_nonce);
        host.world().sessions[0].report("idle");
        let mut before = log.try_clone().unwrap();
        host.world().on_input = Some(Box::new(move |screen| {
            before.write_all(initial.as_bytes()).unwrap();
            screen.report("working");
        }));
        host.world().interrupt_outcome = Some("still_working");
        let mut after = log.try_clone().unwrap();
        host.world().on_key = Some(Box::new(move |screen, _| {
            after.write_all(after_stop.as_bytes()).unwrap();
            if !late {
                screen.report("idle");
            }
        }));
        let cancel = CancelToken::new();
        let request = screen_prompt(&id, &user, Some(&cancel));
        let observed = tokio::sync::Notify::new();
        let mut terminal = None;
        let mut tools = Vec::new();
        let mut last = Some(cancelled);
        let mut seen = Seen(|prompt: &RecordedPrompt| {
            if tools.is_empty() {
                cancel.publish_cancel("explicit_stop");
            }
            tools = prompt.output.recorded_tool_spans(None);
            terminal = prompt.terminal.clone();
            if late && tools.len() == 3 {
                assert!(terminal.is_none());
                if let Some(row) = last.take() {
                    assert_eq!(tools[2].status.as_deref(), Some("in_progress"));
                    log.write_all(row.as_bytes()).unwrap();
                } else {
                    observed.notify_one();
                }
            }
        });
        let run = prompt_on(
            (&launch, Some(&screen)),
            request,
            (&gate, gate.acquired()),
            &mut seen,
        );
        let ended = await_within(
            async {
                tokio::select! {
                    result = run => { result.unwrap(); true }
                    () = observed.notified() => false,
                    () = tokio::time::sleep(Duration::from_secs(8)) => false
                }
            },
            WAIT_CAP,
        )
        .await;
        let completed = (Some("completed"), Some(0));
        let stopped = (Some("cancelled"), None);
        let outcomes: Vec<_> = tools
            .iter()
            .map(|t| (t.status.as_deref(), t.exit_code))
            .collect();
        let ok = if late {
            !ended && outcomes == [completed, completed, stopped]
        } else {
            ended
                && matches!(
                    terminal,
                    Some((_, RecordedTerminal::Stop(StopReason::Cancelled)))
                )
                && outcomes == [completed, stopped]
        };
        if !ok {
            failures.push(format!(
                "{case} ended={ended} terminal={terminal:?} tools={outcomes:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "after stop: {failures:?}");
}

#[tokio::test(start_paused = true)]
async fn screen_restart_keeps_background_wake_as_a_separate_turn() {
    use crate::services::agy_acp::relay::launch::ScreenDecision;

    struct Restart {
        saved: Option<ScreenDecision>,
        cut: bool,
    }

    impl RecordedObserver for Restart {
        fn screen_decision(&self) -> Option<&ScreenDecision> {
            self.saved.as_ref()
        }
        async fn bind(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
        async fn discard(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
        async fn observed(&mut self, _: &RecordedPrompt) -> Result<(), String> {
            if self.cut {
                return Err("restart at record boundary".into());
            }
            Ok(())
        }
    }

    let rows = screen_rows("QZH8");
    let user = screen_request(rows[0]);
    let joined = screen_request(rows[4]);
    let root = tempfile::tempdir().unwrap();
    let conversation = Uuid::new_v4();
    let id = conversation.to_string();
    let logs = root
        .path()
        .join(format!("brain/{id}/.system_generated/logs"));
    std::fs::create_dir_all(&logs).unwrap();
    let path = logs.join("transcript_full.jsonl");
    let nonce = Uuid::new_v4();
    let header = Header::new(CHANNEL, nonce, "core".into());
    let gate = Arc::new(OwnershipGate::default());
    let (host, _config, screen) = screen_host(HostKind::HerdrCore, &gate, nonce);
    host.world().sessions[0].report("idle");
    let authority = (&*gate, gate.acquired());
    let lease = turn_lease(CHANNEL, CHANNEL + 1);
    let key = lease.key;
    let read = async |cut: usize, observer: &mut Restart| {
        std::fs::write(&path, rows[..cut].concat()).unwrap();
        let inputs = [11, 12]
            .into_iter()
            .zip(joined.lines().map(str::to_owned))
            .collect();
        await_within(
            screen.recover(
                (&header, key),
                (root.path(), &id, &user, 1),
                inputs,
                vec![],
                (authority, None),
                observer,
            ),
            WAIT_CAP,
        )
        .await
    };
    let summary = async |answer: RecordedPrompt| {
        assert!(answer.completed());
        std::fs::write(&path, rows.concat()).unwrap();
        let sent = answer.output.screen_inputs.iter().copied().collect();
        let (_, later) = Screen::typed(
            (path.clone(), 0),
            (key.destination, nonce, conversation),
            &sent,
            (true, false, false),
            async { Ok(u64::MAX) },
        )
        .await
        .unwrap();
        let replies = later
            .into_iter()
            .map(|p| (p.followup, p.completed(), p.output.body))
            .collect::<Vec<_>>();
        (
            answer.terminal,
            answer.output.body,
            answer.output.answered_inputs,
            answer.screen_decision.map(|end| end.pending().to_vec()),
            replies,
        )
    };
    let mut observer = Restart {
        saved: None,
        cut: false,
    };
    let first = read(6, &mut observer).await.unwrap().unwrap();
    let decision = first.screen_decision.clone().unwrap();
    let before_wake = summary(first).await;
    assert!(before_wake.1.contains("QZH8B OK\nQZH8A OK"));
    assert_eq!(before_wake.2, [11, 12].into_iter().collect());
    assert_eq!(before_wake.3, Some(vec![]));
    assert_eq!(before_wake.4, [(true, true, "QZH8END".to_owned())]);
    for cut in 0..=rows.len() {
        if cut != 0 {
            observer.cut = true;
            let fault = read(cut, &mut observer).await.err().unwrap();
            assert_eq!(fault, "restart at record boundary");
            observer.cut = false;
        }
        let resumed = read(rows.len(), &mut observer).await.unwrap().unwrap();
        assert_eq!(
            summary(resumed).await,
            before_wake,
            "QZH8 restart at row {cut}"
        );
    }

    let mut live = LiveReplay::reserve_recorded(
        root.path(),
        &gate,
        authority.1,
        lease,
        (nonce, &[], None),
        None,
    )
    .unwrap();
    live.record_screen_decision(&decision).unwrap();
    drop(live);
    let saved = survey(root.path(), CHANNEL)
        .unwrap()
        .pop()
        .unwrap()
        .live
        .unwrap()
        .screen_decision
        .unwrap();
    assert_eq!(saved, decision);
    observer.saved = Some(saved);
    host.world().sessions[0].report("working");
    let resumed = read(rows.len(), &mut observer).await.unwrap().unwrap();
    assert_eq!(resumed.screen_decision.as_ref(), Some(&decision));
    assert_eq!(summary(resumed).await, before_wake);
}

#[tokio::test(start_paused = true)]
async fn recovered_screen_accounts_for_recorded_commands_and_paired_inputs() {
    let mut unfinished = Vec::new();
    for (case, reply) in [
        ("QZH4", "QZH4B OK\nQZH4A OK"),
        ("QZH6", "QZH6A OK\nQZH6A OK"),
        ("QZH8", "QZH8B OK\nQZH8A OK"),
        ("QZR1", "QZR1A OK\nQZR1B OK"),
        ("QZHC", "QZHC1 실행 중입니다."),
    ] {
        let rows = screen_rows(case);
        let mut inputs = Vec::new();
        if let Some(followup) = rows.iter().skip(1).find(|row| row.contains("USER_INPUT")) {
            let text = screen_request(followup);
            inputs.extend([11, 12].into_iter().zip(text.lines().map(str::to_owned)));
        }
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4().to_string();
        let logs = root
            .path()
            .join(format!("brain/{id}/.system_generated/logs"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("transcript_full.jsonl"), rows.concat()).unwrap();
        let nonce = Uuid::new_v4();
        let kind = if case.starts_with("QZR") {
            HostKind::Rex
        } else {
            HostKind::HerdrCore
        };
        let gate = Arc::new(OwnershipGate::default());
        let (host, _config, screen) = screen_host(kind, &gate, nonce);
        host.world().sessions[0].report("idle");
        let header = Header::new(CHANNEL, nonce, "core".into());
        let result = await_within(
            screen.recover(
                (&header, turn_lease(CHANNEL, CHANNEL + 1).key),
                (root.path(), &id, &screen_request(rows[0]), 1),
                inputs,
                vec![],
                ((&gate, gate.acquired()), None),
                &mut Seen(|_: &RecordedPrompt| {}),
            ),
            WAIT_CAP,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result.completed() && result.output.body.contains(reply),
            "{case}"
        );
        let tools = result.output.recorded_tool_spans(None);
        assert_eq!(tools.len(), 1, "{case}");
        if matches!(case, "QZHC" | "QZH8") {
            let sent = result.output.screen_inputs.iter().copied().collect();
            let (_, later) = Screen::typed(
                (logs.join("transcript_full.jsonl"), 0),
                (
                    std::num::NonZeroU64::new(CHANNEL).unwrap(),
                    nonce,
                    Uuid::parse_str(&id).unwrap(),
                ),
                &sent,
                (true, false, false),
                async { Ok(u64::MAX) },
            )
            .await
            .unwrap();
            let (count, last) = if case == "QZHC" {
                (5, "QZHC1~QZHC5 5개 명령을 모두 순서대로 완료했습니다.")
            } else {
                (1, "QZH8END")
            };
            assert_eq!(later.len(), count);
            assert!(later.iter().all(|p| p.followup && p.completed()));
            assert_eq!(later.last().unwrap().output.body, last);
            assert_eq!(tools[0].status.as_deref(), Some("in_progress"));
        } else {
            for tool in tools {
                if tool.status.as_deref() != Some("completed") || tool.exit_code != Some(0) {
                    unfinished.push((case, tool.call_id, tool.status));
                }
            }
        }
        if case != "QZHC" {
            assert!(result.steered.into_iter().eq([11, 12]), "{case}");
            assert!(
                result.screen_decision.unwrap().pending().is_empty(),
                "{case}"
            );
        }
    }
    assert!(unfinished.is_empty(), "{unfinished:?}");
}

#[tokio::test(start_paused = true)]
async fn an_unverified_screen_interrupt_waits_for_the_running_command() {
    for (kind, state, command, manual) in [
        (HostKind::HerdrCore, "working", true, false),
        (HostKind::Rex, "working", true, false),
        (HostKind::Rex, "working", true, true),
        (HostKind::Rex, "idle", true, false),
        (HostKind::Rex, "working", false, false),
        (HostKind::Rex, "blocked", false, false),
        (HostKind::Rex, "idle", false, false),
    ] {
        recover_stopping_screen(kind, state, command, manual).await;
    }
}

async fn recover_stopping_screen(kind: HostKind, state: &'static str, command: bool, manual: bool) {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4().to_string();
    let logs = root
        .path()
        .join(format!("brain/{id}/.system_generated/logs"));
    std::fs::create_dir_all(&logs).unwrap();
    let mut log = std::fs::File::create(logs.join("transcript_full.jsonl")).unwrap();
    let case = if kind == HostKind::HerdrCore || manual {
        "QZHA"
    } else {
        "QZRA"
    };
    let mut rows = screen_rows(case);
    let delayed = (command && state == "idle").then(|| rows.remove(4));
    let recorded = screen_request(rows[0]);
    let (user, expected) = if manual {
        log.write_all(rows[..3].concat().as_bytes()).unwrap();
        let parallel = serde_json::json!({"step_index":59,"type":"PLANNER_RESPONSE","status":"DONE",
            "content":"before","tool_calls":[{"name":"read_file"},{"name":"run_command","args":{"CommandLine":"sleep 97"}}]});
        writeln!(log, "{parallel}").unwrap();
        (recorded.as_str(), "before")
    } else if command {
        log.write_all(rows[..rows.len() - 1].concat().as_bytes())
            .unwrap();
        (
            recorded.as_str(),
            if kind == HostKind::HerdrCore {
                "QZHA1 실행 중입니다."
            } else {
                "QZRA1 실행 중입니다."
            },
        )
    } else {
        let input =
            serde_json::json!({"step_index":0,"type":"USER_INPUT","created_at":1,"content":"work"});
        writeln!(log, "{input}").unwrap();
        ("work", "partial")
    };
    let nonce = Uuid::new_v4();
    let gate = Arc::new(OwnershipGate::default());
    let (host, _config, screen) = screen_host(kind, &gate, nonce);
    host.world().sessions[0].report(state);
    host.world().interrupt_outcome = Some("still_working");
    let escaped = Arc::new(tokio::sync::Notify::new());
    let key = escaped.clone();
    host.world().on_key = Some(Box::new(move |screen, _| {
        if kind == HostKind::Rex {
            screen.report("idle");
        }
        key.notify_one();
    }));
    let cancel = (kind != HostKind::HerdrCore).then(|| Arc::new(CancelToken::new()));
    let mut stop = true;
    let mut seen = Seen(|prompt: &RecordedPrompt| {
        if !std::mem::take(&mut stop) {
            return;
        }
        if let Some(token) = &cancel {
            token.publish_cancel("explicit_stop");
        } else {
            let (key, execution) = prompt.ownership();
            assert!(agy_acp::recorded_steering::cancel_recovered(key, execution));
        }
    });
    let header = Header::new(CHANNEL, nonce, "core".into());
    let run = screen.recover(
        (&header, turn_lease(CHANNEL, CHANNEL + 1).key),
        (root.path(), &id, user, 1),
        vec![],
        vec![],
        ((&gate, gate.acquired()), cancel.as_ref()),
        &mut seen,
    );
    let result = await_within(async {
        tokio::pin!(run);
        tokio::select! {
            early = &mut run => panic!("cancelled before interrupt: {}", early.is_ok()),
            () = escaped.notified() => {}
        }
        if manual {
            let mut write = |step: serde_json::Value| writeln!(log, "{step}").unwrap();
            write(serde_json::json!({"step_index":60,"type":"GENERIC","status":"CANCELLED"}));
            write(serde_json::json!({"step_index":61,"type":"PLANNER_RESPONSE","status":"DONE","content":"late"}));
            write(serde_json::json!({"step_index":62,"type":"USER_INPUT","content":"terminal input"}));
            write(serde_json::json!({"step_index":63,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE",
                "content":"<SYSTEM_MESSAGE>\n[Message] timestamp=1 sender=job/10 priority=high content=Task id \"00000000-0000-0000-0000-000000000001/task-58\" has completed:\nCommand exited with code 0.\n</SYSTEM_MESSAGE>"}));
            write(serde_json::json!({"step_index":64,"type":"GENERIC","status":"DONE","exit_code":0}));
            write(serde_json::json!({"step_index":65,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE",
                "content":"<SYSTEM_MESSAGE>\n[Message] timestamp=1 sender=job/10 priority=high content=Task id \"job/10\" has completed:\nCommand exited with code 0.\n</SYSTEM_MESSAGE>"}));
        }
        if command {
            tokio::select! {
                _ = &mut run => panic!("cancelled while the command was still running"),
                () = tokio::time::sleep(Duration::from_secs(3)) => {}
            }
            host.world().sessions[0].report("idle");
            if let Some(row) = delayed {
                log.write_all(row.as_bytes()).unwrap();
            }
            let result = if manual { rows[4] } else { *rows.last().unwrap() };
            log.write_all(result.as_bytes()).unwrap();
        } else {
            let reply = serde_json::json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"partial"});
            writeln!(log, "{reply}").unwrap();
        }
        tokio::select! {
            result = &mut run => result,
            () = tokio::time::sleep(Duration::from_secs(8)) => panic!("{kind:?} {state} stayed open after completion"),
        }
    }, WAIT_CAP).await;
    let result = result.unwrap().unwrap();
    assert!(matches!(
        result.terminal,
        Some((_, RecordedTerminal::Stop(StopReason::Cancelled)))
    ));
    if command {
        let tools = result.output.recorded_tool_spans(None);
        let outcomes: Vec<_> = tools
            .iter()
            .map(|tool| (tool.status.as_deref(), tool.exit_code))
            .collect();
        let mut expected = vec![(Some("completed"), Some(0)), (Some("cancelled"), None)];
        if manual {
            expected.push((Some("completed"), Some(0)));
        }
        assert_eq!(outcomes, expected);
    }
    assert_eq!(result.output.body, expected);
}

#[test]
fn a_missing_screen_input_does_not_hide_the_next_confirmed_answer_pg() {
    use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
    use crate::test_support::wait::join_within;
    use std::io::Write;

    for (lost_ack, landed, second, combined, expected_posts) in [
        (true, false, "bravo", None, [0, 1, 1]),
        (true, true, "bravo", None, [1, 1, 0]),
        (true, false, "alphabet", None, [0, 1, 1]),
        (false, false, "bravo", None, [0, 1, 1]),
        (false, false, "bravo", Some("alpha\nbravo"), [0, 1, 0]),
        (
            false,
            false,
            "bravo",
            Some("alpha\nother\nbravo"),
            [0, 0, 1],
        ),
    ] {
        let check = async move |rig: &mut Rig, log: Log| {
            let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "HOME", &rig.root,
            );
            let request = rig.request("start");
            let screen = prepared_screen(rig, &log, &request).await;
            rig.gate = ownership::gate(rig.dialect.id());
            rig.epoch = rig.gate.acquired();
            let logs = rig
                .root
                .join(".gemini/antigravity-cli/brain")
                .join(screen.selector.as_ref().unwrap())
                .join(".system_generated/logs");
            std::fs::create_dir_all(&logs).unwrap();
            let mut log = std::fs::File::create(logs.join("transcript_full.jsonl")).unwrap();
            let mut step = move |index: u64, kind: &str, text: &str| {
                let mut row = serde_json::json!({"step_index":index,"type":kind,"content":text,"status":"DONE"});
                if index == 1 {
                    row["tool_calls"] =
                        serde_json::json!([{"name":"read_file","args":{"Path":"example.txt"}}]);
                }
                writeln!(log, "{row}").unwrap();
            };
            rig.world.lock().unwrap().program(
                |screen| screen.report("idle"),
                move |screen| match screen.typed.last().unwrap().as_str() {
                    "start" => {
                        step(0, "USER_INPUT", "<USER_REQUEST>start</USER_REQUEST>");
                        step(1, "PLANNER_RESPONSE", "first card");
                        screen.report("working");
                    }
                    "alpha" if landed => {
                        step(2, "USER_INPUT", "<USER_REQUEST>alpha</USER_REQUEST>");
                        step(3, "PLANNER_RESPONSE", "answer A");
                    }
                    "alpha" => {}
                    text => {
                        let context = if lost_ack { "context" } else { "alpha" };
                        let text = combined.unwrap_or(text);
                        step(
                            4,
                            "USER_INPUT",
                            &format!("{context}\n<USER_REQUEST>\n{text}\n</USER_REQUEST>"),
                        );
                        step(5, "PLANNER_RESPONSE", "answer B");
                        screen.report("done");
                        if !landed {
                            screen.end(Some(0));
                        }
                    }
                },
            );
            let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
            Arc::get_mut(&mut shared).unwrap().provider = rig.dialect.provider();
            let projection = AgyProjection(shared);
            let run = rig.produce_with(&request, screen, CHANNEL + 11, &projection);
            tokio::pin!(run);
            tokio::select! {
                result = &mut run => panic!("{result:?}"),
                () = rig.posted("first card") => {}
            }
            let seat = active(CHANNEL).unwrap();
            {
                let mut world = rig.world.lock().unwrap();
                world.lose_reply = lost_ack;
                world.starting = usize::from(lost_ack && !landed);
            }
            let offer = async {
                for (message, text) in [(CHANNEL + 12, "alpha"), (CHANNEL + 13, second)] {
                    let result = seat
                        .offer(
                            &rig.pool,
                            &rig.owner.discord_token_hash,
                            message,
                            (text.to_owned(), None),
                            |send| {
                                send();
                                true
                            },
                            |_, _, _| Ok(()),
                        )
                        .await;
                    assert_eq!(result, SteeringOffer::Joined);
                }
            };
            let (plan, ()) = tokio::join!(run, offer);
            assert!(rig.finish(&plan.unwrap()).await);
            note_live(CHANNEL, None);
            let typed = rig
                .world
                .lock()
                .unwrap()
                .sessions
                .last()
                .unwrap()
                .typed
                .clone();
            let expected = if lost_ack && !landed {
                vec!["start", second]
            } else {
                vec!["start", "alpha", second]
            };
            assert_eq!(typed, expected);
            let counts = ["answer A", "answer B", "빠진 글만 다시 보내 주세요"]
                .map(|text| posts_of(rig, text));
            assert_eq!(counts, expected_posts, "{:?}", contents(&rig.wire));
        };
        let turn = std::thread::spawn(move || {
            let parent = CHANNEL - 1;
            let _thread = force_relation_for_test(CHANNEL, Relation::Child { parent });
            begin_move(parent, HostKind::HerdrCore, None, Some(Mode::Tui));
            end_switch(parent, true);
            settled_turn(Dialect::Agy, "one", check);
        });
        join_within(turn, WAIT_CAP);
    }
}

#[tokio::test]
async fn screen_watch_wakes_when_missing_log_directories_appear() {
    use crate::services::chat::queue_dispatch::canary_workspace::watch_directory;
    let root = tempfile::tempdir().unwrap();
    let logs = root
        .path()
        .canonicalize()
        .unwrap()
        .join(".system_generated/logs");
    let (tx, mut changed) = tokio::sync::watch::channel(true);
    let _watch = watch_directory(&logs, tx).unwrap();
    std::fs::create_dir_all(&logs).unwrap();
    await_within(changed.changed(), WAIT_CAP).await.unwrap();
    assert!(*changed.borrow());
}

#[test]
fn streaming_launch_change_defers_during_background_and_blocks_security_changes_pg() {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::chat::finish::execution_context::ExecutionContext;
    use crate::services::chat::increment_global_active;
    use crate::services::chat::input::start::test_support::{
        owner_input::OwnerTurn, recorded_failure, replay_start::settle_owner_setup,
    };
    use crate::services::chat::outbound::answer_port::GatewayPort;
    use crate::services::chat::queue::mailbox_try_start_turn_behind_queue;
    use crate::services::chat::state::test_rest;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use crate::services::turn_orchestrator::{
        PendingQueueItem, queued_head::v2::source_admission::Admitted, test_support::queue_item,
    };

    for dialect in [Dialect::Claude, Dialect::Codex] {
        for direct in [false, true] {
            settled_on(
                dialect,
                direct,
                None,
                None,
                "one",
                async |rig: &mut Rig, log: Log| {
                    let known = rig.selector().await.expect("first conversation");
                    let original = stored(&rig.pool, &rig.owner).await;

                    let spawn_bg = r#"{"sessionUpdate":"async_task_spawned","asyncTaskId":"bg-1"}"#;
                    assert!(rig.send(spawn_bg, rig.channel + 11).await.1.is_ok());
                    assert!(agy_acp::holds_background(&original).await.unwrap());

                    let moved_dir = rig.root.join("moved-during-bg");
                    std::fs::create_dir(&moved_dir).unwrap();
                    let mut moved_req = rig.request("during-bg");
                    moved_req.working_directory = moved_dir.clone();

                    let deferred = rig
                        .prepare(&moved_req)
                        .await
                        .expect("deferrable cwd change enters running session during background");
                    assert!(deferred.reattach);
                    assert_eq!(deferred.nonce(), log.1.execution_nonce);
                    assert!(!log.sealed());
                    rig.deliver(&moved_req, deferred, rig.channel + 12).await;
                    assert_eq!(posts_of(rig, "answer to during-bg"), 1);
                    assert_eq!(rig.selector().await.as_deref(), Some(known.as_str()));

                    let mut profile_req = rig.request("profile-change");
                    profile_req.auth_overlay.profile_id = "other-account".into();
                    profile_req
                        .auth_overlay
                        .env
                        .insert("ADK_TEST_PROFILE".into(), "other".into());
                    let profile_err = rig
                        .prepare(&profile_req)
                        .await
                        .err()
                        .expect("account change must not enter old session");
                    assert!(
                        matches!(&profile_err, ProduceFailure::Unsent(r) if r.starts_with("activity_not_quiet")),
                        "{dialect:?} direct={direct} profile_err={profile_err:?}"
                    );
                    assert!(!log.sealed());
                    assert_eq!(stored(&rig.pool, &rig.owner).await, original);

                    let transition =
                        UnplacedLease::try_acquire(&rig.transition, ChannelId::new(rig.channel))
                            .unwrap();
                    let lane_req = rig.request("lane-narrow");
                    let lane_err = prepare_recorded(
                        &rig.root,
                        &rig.pool,
                        (rig.channel, rig.channel),
                        (
                            &rig.session_key(),
                            &rig.owner.discord_token_hash,
                            Some(true),
                        ),
                        (&lane_req, Some(true), None),
                        ProviderExecutionContext::default(),
                        (&transition, (&rig.gate, rig.epoch)),
                    )
                    .await
                    .err()
                    .expect("narrowed permission/lane policy must not enter old session");
                    drop(transition);
                    assert!(
                        matches!(&lane_err, ProduceFailure::Unsent(r) if r.starts_with("activity_not_quiet")),
                        "{dialect:?} direct={direct} lane_err={lane_err:?}"
                    );

                    let mut readonly_req = rig.request("readonly-tools");
                    readonly_req.tool_policy = ToolPolicy::ReadOnly;
                    assert!(matches!(
                        rig.prepare(&readonly_req).await,
                        Err(ProduceFailure::Refused(reason)) if reason == agy_acp::RESTRICTED_TOOLS
                    ));

                    let shared = rig.shared();
                    let mock = MockDiscord::channel(rig.channel).await;
                    let _rest = test_rest::install(mock.http.clone());
                    let replay = GatewayPort::replay_io(&mock.http);
                    let ch = ChannelId::new(rig.channel);
                    let wait_msg = rig.channel + 90;
                    let mailbox = shared.mailbox(ch);
                    let ctx = shared.queue_persistence_context(&shared.provider);
                    mailbox.v2_ensure_channel(&ctx, ch).await.unwrap();
                    let item: PendingQueueItem =
                        queue_item(rig.channel, wait_msg, 7, 5, "profile-change");
                    assert!(matches!(
                        mailbox
                            .v2_admit_ticket(item, format!("wait-notice-{wait_msg}"))
                            .await
                            .unwrap(),
                        Admitted::Queued | Admitted::Duplicate
                    ));
                    for _ in 0..2 {
                        let (owner, _done) = OwnerTurn::claimed_for_test(&shared, ch).await;
                        let cancel = Arc::new(CancelToken::new());
                        assert!(
                            mailbox_try_start_turn_behind_queue(
                                &shared,
                                ch,
                                cancel.clone(),
                                UserId::new(7),
                                MessageId::new(wait_msg),
                                Some(owner.claim().front().clone()),
                            )
                            .await
                        );
                        increment_global_active(&shared, "replace_wait_test");
                        let state = ExecutionContext::new(
                            dialect.provider(),
                            rig.channel,
                            7,
                            wait_msg,
                            "profile-change".into(),
                        );
                        let err = ProduceFailure::Unsent(match &profile_err {
                            ProduceFailure::Unsent(reason) => reason.clone(),
                            other => panic!("{other:?}"),
                        });
                        settle_owner_setup(
                            &replay,
                            &shared,
                            &state,
                            &cancel,
                            owner,
                            recorded_failure(err),
                        )
                        .await;
                    }
                    let notices: Vec<_> = mock
                        .requests_for(rig.channel)
                        .into_iter()
                        .filter(|r| r.starts_with("POST ") && r.contains("백그라운드 작업"))
                        .collect();
                    assert_eq!(
                        notices.len(),
                        1,
                        "{dialect:?} direct={direct} notices={notices:?}"
                    );
                    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
                    drop(_rest);

                    let end_bg = r#"{"sessionUpdate":"async_task_state_update","asyncTaskId":"bg-1","state":"completed"}"#;
                    let mut clear_req = rig.request(end_bg);
                    clear_req.working_directory = moved_dir.clone();
                    let still_bg = rig.prepare(&clear_req).await.unwrap();
                    assert!(still_bg.reattach);
                    rig.deliver(&clear_req, still_bg, rig.channel + 13).await;
                    assert!(!agy_acp::holds_background(&original).await.unwrap());

                    let mut after_req = rig.request("after-bg");
                    after_req.working_directory = moved_dir.clone();
                    let busy_guard =
                        UnplacedLease::try_acquire(&rig.transition, ChannelId::new(rig.channel))
                            .unwrap();
                    assert!(
                        UnplacedLease::try_acquire(&rig.transition, ChannelId::new(rig.channel))
                            .is_err()
                    );
                    drop(busy_guard);

                    let end_core = || {
                        let mut world = rig.world.lock().unwrap();
                        world.sessions.last_mut().unwrap().end(None);
                    };
                    let replaced = if direct {
                        rig.prepare(&after_req).await.unwrap()
                    } else {
                        let prep = rig.prepare(&after_req);
                        tokio::pin!(prep);
                        tokio::select! {
                            res = &mut prep => res.unwrap(),
                            () = log.stopped() => {
                                end_core();
                                prep.await.unwrap()
                            }
                        }
                    };
                    assert!(!replaced.reattach);
                    assert!(replaced.resumes());
                    assert_ne!(replaced.nonce(), log.1.execution_nonce);
                    assert!(log.sealed());
                    let next_log = (!direct && !replaced.reattach).then(|| rig.serve(&replaced));
                    rig.deliver(&after_req, replaced, rig.channel + 14).await;
                    assert_eq!(posts_of(rig, "answer to after-bg"), 1);
                    assert_eq!(rig.selector().await.as_deref(), Some(known.as_str()));

                    let mut followup_req = rig.request("after-replace-second");
                    followup_req.working_directory = moved_dir;
                    let reused = rig.prepare(&followup_req).await.unwrap();
                    assert!(reused.reattach);
                    rig.deliver(&followup_req, reused, rig.channel + 15).await;
                    assert_eq!(posts_of(rig, "answer to after-replace-second"), 1);

                    let current = stored(&rig.pool, &rig.owner).await;
                    assert_ne!(current.execution_nonce, original.execution_nonce);
                    assert!(agy_acp::close_relay(&current).await.unwrap());
                    if let Some(next_log) = next_log {
                        next_log.stopped().await;
                        end_core();
                    }
                    registry::wait_ended(&current).await;
                },
            );
        }
    }
}

#[test]
fn resident_deferred_cli_path_change_keeps_witness_consistent_during_background_pg() {
    use crate::services::chat::recovery::session_reader::first_input;

    for dialect in [Dialect::Claude, Dialect::Codex] {
        settled_on(
            dialect,
            false,
            None,
            None,
            "one",
            async |rig: &mut Rig, log: Log| {
                let known = rig.selector().await.expect("first conversation");
                let original = stored(&rig.pool, &rig.owner).await;

                let spawn_bg = r#"{"sessionUpdate":"async_task_spawned","asyncTaskId":"bg-1"}"#;
                assert!(rig.send(spawn_bg, rig.channel + 11).await.1.is_ok());
                assert!(agy_acp::holds_background(&original).await.unwrap());

                let mut shared = rig.shared();
                Arc::get_mut(&mut shared)
                    .unwrap()
                    .restart
                    .current_generation = 2;
                let resident = first_input(&shared, ChannelId::new(rig.channel), None, true)
                    .await
                    .expect("resident relay must accept input after restart");
                let resident = resident.as_deref();
                assert_eq!(resident, Some(&original));

                let cli_env = match dialect {
                    Dialect::Claude => "AGENTDESK_CLAUDE_PATH",
                    Dialect::Codex => "AGENTDESK_CODEX_PATH",
                    _ => unreachable!(),
                };
                let alt_cli = rig.root.join("alt-bin").join("cli");
                std::fs::create_dir_all(alt_cli.parent().unwrap()).unwrap();
                std::fs::write(&alt_cli, CLI).unwrap();
                std::fs::set_permissions(&alt_cli, std::fs::Permissions::from_mode(0o755)).unwrap();
                {
                    let _alt = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                        cli_env, &alt_cli,
                    );
                    let req = rig.request("during-bg-alt-cli");
                    let deferred = rig.prepare_with(&req, Some(true), resident).await.expect(
                        "deferrable cli path change enters resident session during background",
                    );
                    assert!(deferred.reattach);
                    assert_eq!(deferred.nonce(), log.1.execution_nonce);
                    assert!(!log.sealed());
                    rig.deliver(&req, deferred, rig.channel + 12).await;
                    assert_eq!(posts_of(rig, "answer to during-bg-alt-cli"), 1);
                    assert_eq!(rig.selector().await.as_deref(), Some(known.as_str()));
                }

                let cswap_cli = rig.root.join("cswap").join("cli");
                std::fs::create_dir_all(cswap_cli.parent().unwrap()).unwrap();
                std::fs::write(&cswap_cli, CLI).unwrap();
                std::fs::set_permissions(&cswap_cli, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
                {
                    let _cswap =
                        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                            cli_env, &cswap_cli,
                        );
                    let req = rig.request("during-bg-cswap-cli");
                    let err = rig
                        .prepare_with(&req, Some(true), resident)
                        .await
                        .err()
                        .expect("cswap cli path change must not enter old resident session");
                    assert!(
                        matches!(&err, ProduceFailure::Unsent(reason) if reason == REPLACE_REQUIRED_WAIT),
                        "{dialect:?} err={err:?}"
                    );
                    assert!(!log.sealed());
                    assert_eq!(stored(&rig.pool, &rig.owner).await, original);
                }

                {
                    let _alt = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                        cli_env, &alt_cli,
                    );
                    let end_bg = r#"{"sessionUpdate":"async_task_state_update","asyncTaskId":"bg-1","state":"completed"}"#;
                    let clear_req = rig.request(end_bg);
                    let still_bg = rig
                        .prepare_with(&clear_req, Some(true), resident)
                        .await
                        .unwrap();
                    assert!(still_bg.reattach);
                    rig.deliver(&clear_req, still_bg, rig.channel + 13).await;
                    assert!(!agy_acp::holds_background(&original).await.unwrap());

                    let after_req = rig.request("after-bg-alt-cli");
                    let end_core = || {
                        let mut world = rig.world.lock().unwrap();
                        world.sessions.last_mut().unwrap().end(None);
                    };
                    let replaced = {
                        let prep = rig.prepare_with(&after_req, Some(true), resident);
                        tokio::pin!(prep);
                        tokio::select! {
                            res = &mut prep => res.unwrap(),
                            () = log.stopped() => {
                                end_core();
                                prep.await.unwrap()
                            }
                        }
                    };
                    assert!(!replaced.reattach);
                    assert!(replaced.resumes());
                    assert_ne!(replaced.nonce(), log.1.execution_nonce);
                    assert!(log.sealed());
                    let next_log = rig.serve(&replaced);
                    rig.deliver(&after_req, replaced, rig.channel + 14).await;
                    assert_eq!(posts_of(rig, "answer to after-bg-alt-cli"), 1);
                    assert_eq!(rig.selector().await.as_deref(), Some(known.as_str()));

                    let current = stored(&rig.pool, &rig.owner).await;
                    assert_ne!(current.execution_nonce, original.execution_nonce);
                    assert!(agy_acp::close_relay(&current).await.unwrap());
                    next_log.stopped().await;
                    end_core();
                    registry::wait_ended(&current).await;
                }
            },
        );
    }
}

#[test]
fn screen_watch_missing_dir_warns_once_per_path_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external;
    use crate::domain::host_observation::{EffortResume, OriginalSession, ProcessStamp};
    use crate::services::chat::external_sessions::binding::Window;
    use crate::services::chat::shared_state::ChannelOwners;
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
    use crate::test_support::wait::poll_within;

    let runtime_root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let root = runtime_root.path().canonicalize().unwrap();
    let channel = CHANNEL + 901;
    let provider = ProviderKind::Antigravity;
    let config = boot_config(
        ("test-node", &channel.to_string(), &provider),
        HostKind::HerdrCore,
        &[],
    );
    let _forced = force_config_for_test(&config);
    let _boot = test_override::force_boot(typed_boot(channel));

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let (_db, _authority, pool, shared, gate, wire, missing_b) = runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;

        let mut owner = test_support::owner(&channel.to_string());
        owner.provider = provider.as_str().into();
        owner.logical_key = "AgentDesk-antigravity-missing-dir-test".into();
        owner.runtime_root = root.display().to_string();

        let conversation = Uuid::new_v4().to_string();
        let missing_a = PathBuf::from(format!("missing-agy-screen-{}/logs", Uuid::new_v4()));
        let missing_b = PathBuf::from(format!("missing-agy-screen-{}/logs", Uuid::new_v4()));
        let transcript_a = missing_a.join("transcript.jsonl");
        let window_a = Window::initial(&transcript_a).await.unwrap();

        let mut tx = pool.begin().await.unwrap();
        external::register(
            &mut tx,
            &owner,
            &format!("missing-dir-session-{channel}"),
            root.to_str().unwrap(),
            &conversation,
            async { Ok(()) },
        )
        .await
        .unwrap()
        .unwrap();
        window_a.store(&mut *tx, channel).await.unwrap();
        tx.commit().await.unwrap();

        let original = OriginalSession {
            process: ProcessStamp {
                pid: std::process::id(),
                start: "previous".into(),
            },
            path: transcript_a,
            cwd: root.clone(),
            home: Some(root.join(".gemini")),
            node: owner.owner_node.clone(),
        };
        let resume = EffortResume {
            native_session: conversation,
            original: Some(Box::new(original)),
            required: true,
            operation: Uuid::new_v4().to_string(),
            retired_nonce: String::new(),
        };
        begin_move(channel, HostKind::HerdrCore, Some(resume), None);

        let gate = ownership::gate(provider.as_str());
        gate.acquired();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        let namespace = format!("antigravity/{}", owner.discord_token_hash);
        let active = ActivationRoot::activate(&authority, &root, &namespace).unwrap();
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let inner = Arc::get_mut(&mut shared).unwrap();
        inner.provider = provider;
        inner.set_token_hash_for_test(&owner.discord_token_hash);
        assert!(
            shared
                .restart
                .native_channel_owners
                .set(ChannelOwners::new(active).unwrap())
                .is_ok()
        );

        (
            db,
            authority,
            pool,
            shared,
            gate,
            Wire::default(),
            missing_b,
        )
    });

    let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
        runtime.block_on(async {
            let run_once = async || {
                let connect = std::future::ready(Some(recovery_tests::share(&wire)));
                Box::pin(recovery_ports::recover_channels(
                    &shared,
                    Some(channel),
                    connect,
                ))
                .await;
                poll_within(
                    async || {
                        (!autonomous::watching_screen(channel))
                            .then_some(())
                            .ok_or_else(|| "screen watch still active".to_string())
                    },
                    WAIT_CAP,
                    "screen watch exit",
                )
                .await
                .unwrap();
            };

            run_once().await;
            run_once().await;

            let window_b = Window::initial(&missing_b.join("transcript.jsonl"))
                .await
                .unwrap();
            window_b.store(&pool, channel).await.unwrap();
            run_once().await;
            run_once().await;
        });
    });

    gate.lost();
    end_switch(channel, false);

    let warnings = logs
        .lines()
        .filter(|line| line.contains("agy screen watch unavailable"))
        .count();
    assert_eq!(
        warnings, 2,
        "expected one warning per distinct missing screen dir (2 total), got {warnings}:\n{logs}"
    );
}
