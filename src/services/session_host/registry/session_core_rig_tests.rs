#![cfg(unix)]

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{JoinHandle, sleep, spawn};
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::PgPool;

use super::super::hc::HcHost;
use super::super::model::{CreateSpec, HostKind, HostSessionRef};
use super::super::rex::RexHost;
use super::super::session_temp_path;
use super::super::traits::InteractiveSessionHost;
use super::live_process;
use crate::config::Config;
use crate::config::session_hosts::{
    ForcedSessionHosts, boot::core_endpoint, force_config_for_test,
};
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedLocation};
use crate::domain::provider::ProviderKind;
use crate::domain::provider::naming::build_hosted_session_name;
use crate::test_support::wait::{WAIT_CAP, join_within};

const TICK: Duration = Duration::from_millis(5);
const REX: &str = r#"#!/bin/sh
box=$(mktemp -d "$(dirname "$0")/calls/XXXXXX") || exit 1
printf '%s\n' "$@" > "$box/args"
cat > "$box/stdin"
: > "$box/ready"
n=0
ended=
left=3000
while :; do
  [ -d "$box" ] && [ "$left" -gt 0 ] || exit 1
  [ -e "$box/code" ] && ended=1
  if [ -e "$box/line.$n" ]; then cat "$box/line.$n"; n=$((n + 1))
  elif [ "$ended" ]; then break
  else left=$((left - 1)); sleep 0.01; fi
done
cat "$box/err" >&2
exit "$(cat "$box/code")"
"#;

#[derive(Clone)]
enum Event {
    Status(&'static str),
    TaskStatus(&'static str),
    Turn(u64),
    Ended(Option<i32>),
    Destroyed,
}

pub struct CoreSession {
    pub name: String,
    pub key: String,
    pub block_label: Value,
    pub argv: Value,
    pub cwd: Value,
    pub env: Value,
    pub labels: Value,
    pub live: bool,
    pub destroyed: bool,
    pub ended_in_open_block: bool,
    pub status: Option<&'static str>,
    pub window: Option<(&'static str, String)>,
    pub screen: String,
    pub turn: u64,
    pub status_ms: i64,
    pub typed: Vec<String>,
    pub keys: Vec<String>,
    pub conversation: String,
    pub resumes: [&'static str; 2],
    pub resume_source: Option<&'static str>,
    events: Vec<Event>,
}

type Program = Box<dyn FnMut(&mut CoreSession) + Send>;
type KeyProgram = Box<dyn FnMut(&mut CoreSession, &str) + Send>;

#[derive(Default)]
pub struct World {
    pub sessions: Vec<CoreSession>,
    pub lose_reply: bool,
    pub crash: bool,
    pub down: bool,
    pub restarts: usize,
    pub starting: usize,
    pub after_status: Option<fn(&mut World)>,
    pub status_unavailable: bool,
    pub status_reply: Option<Value>,
    pub startup_trust: bool,
    pub missed_status: Option<&'static str>,
    pub calls: Vec<String>,
    pub pid: Option<u32>,
    pub foreground: Option<u32>,
    pub unreported: Option<usize>,
    pub beside: bool,
    pub refuse_destroy: bool,
    pub interrupt_outcome: Option<&'static str>,
    pub unseen: usize,
    pub on_create: Option<Program>,
    pub on_input: Option<Program>,
    pub on_key: Option<KeyProgram>,
    pub before_kill: Option<Box<dyn FnOnce() + Send>>,
    pub miss_one: bool,
    pub incomplete_screen: bool,
    pub before_read: Option<Box<dyn FnOnce() + Send>>,
}

impl CoreSession {
    pub fn ask(&mut self, kind: &'static str, msg: &str) {
        self.report("blocked");
        self.window = Some((kind, msg.to_owned()));
    }

    fn reported(&self) -> Option<Value> {
        let state = self.status?;
        let (kind, msg) = self.window.as_ref().map(|(kind, msg)| (kind, msg)).unzip();
        let at = chrono::DateTime::from_timestamp_millis(self.status_ms);
        Some(json!({"app": "tui", "state": state, "kind": kind, "msg": msg, "updated_at": at}))
    }

    pub fn report(&mut self, state: &'static str) {
        self.window = None;
        self.status_ms += 1;
        self.events.push(Event::Status(state));
        if self.status.replace(state) == Some("working") && state != "working" {
            self.turn += 1;
            self.events.push(Event::Turn(self.turn));
        }
    }

    pub fn report_task(&mut self, state: &'static str) {
        self.events.push(Event::TaskStatus(state));
    }

    pub fn end(&mut self, exit_code: Option<i32>) {
        self.live = false;
        self.events.push(Event::Ended(exit_code));
    }
}

impl World {
    pub fn program(
        &mut self,
        on_create: impl FnMut(&mut CoreSession) + Send + 'static,
        on_input: impl FnMut(&mut CoreSession) + Send + 'static,
    ) {
        self.on_create = Some(Box::new(on_create));
        self.on_input = Some(Box::new(on_input));
    }

    fn open(&mut self, name: &Value, key: &Value, spec: &Value) -> usize {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let mut session = CoreSession {
            name: text(name),
            key: text(key),
            block_label: Value::Null,
            argv: spec.get("argv").unwrap_or(&spec["command"]).clone(),
            cwd: spec["cwd"].clone(),
            env: spec["env"].clone(),
            labels: spec["labels"].clone(),
            live: true,
            destroyed: false,
            ended_in_open_block: false,
            status: None,
            window: None,
            screen: String::new(),
            turn: 0,
            status_ms: 1_700_000_000_000,
            typed: Vec::new(),
            keys: Vec::new(),
            conversation: "native".into(),
            resumes: ["codex", "resume"],
            resume_source: None,
            events: Vec::new(),
        };
        if let Some(start) = &mut self.on_create
            && !spec.is_null()
        {
            start(&mut session);
        }
        self.sessions.push(session);
        self.down |= self.crash;
        self.lose_reply |= std::mem::take(&mut self.crash);
        self.sessions.len() - 1
    }

    fn enter(&mut self, session: usize) {
        if let Some(take) = &mut self.on_input {
            take(&mut self.sessions[session]);
        }
    }

    fn press(&mut self, session: usize, keys: impl Iterator<Item = String>) {
        for key in keys {
            self.sessions[session].keys.push(key.clone());
            if key == "enter" {
                self.enter(session);
            } else if let Some(take) = &mut self.on_key {
                take(&mut self.sessions[session], &key);
            }
        }
    }

    fn pid(&self, session: usize) -> u64 {
        self.pid.map_or(4_000 + session as u64, u64::from)
    }

    fn foreground(&self, session: usize, cwd: &Value) -> Value {
        if self.unreported == Some(session) {
            return Value::Null;
        }
        let pid = self.foreground.map_or_else(|| self.pid(session), u64::from);
        json!({"pid": pid, "name": "tui", "cwd": cwd})
    }

    fn record(&self, index: usize) -> Value {
        let session = &self.sessions[index];
        let mut value = json!({
            "address": format!("t{index}"), "name": session.name, "labels": session.labels,
            "argv": session.argv, "cwd": session.cwd, "pid": self.pid(index),
            "state": if session.live { "live" } else { "finished" },
            "status": session.reported(),
            "reported": session.status.is_some(), "turn": session.turn,
            "status_ms": session.status_ms,
            "foreground": self.foreground(index, &session.cwd),
        });
        if self.startup_trust && session.status == Some("blocked") {
            let mut child = value["status"].take();
            child["id"] = json!("startup/trust");
            value["records"] = json!({"startup/trust":child});
            value["created_ms"] = value["status_ms"].take();
        }
        value
    }

    fn hc(&mut self, method: &str, params: &Value) -> Result<Value, &'static str> {
        let address = params["terminal"].as_str().unwrap_or_default();
        let found = address
            .strip_prefix('t')
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| *index < self.sessions.len());
        let live = match found {
            Some(index) if self.sessions[index].live => Ok(index),
            Some(_) => Err("finished"),
            None => Err("not_found"),
        };
        match method {
            "terminal.run" => {
                let name = params["name"].as_str().unwrap_or_default();
                if !name.is_ascii() {
                    return Err("invalid_params");
                }
                if !name.is_empty() && self.sessions.iter().any(|it| it.live && it.name == name) {
                    return Err("name_taken");
                }
                let index = self.open(&params["name"], &params["labels"]["adk_op"], params);
                Ok(self.record(index))
            }
            "terminal.list" => {
                let wanted = &params["labels"]["adk_op"];
                let named = (0..self.sessions.len())
                    .filter(|index| self.sessions[*index].live)
                    .map(|index| self.record(index))
                    .filter(|record| wanted.is_null() || &record["labels"]["adk_op"] == wanted);
                Ok(json!({"terminals": named.collect::<Vec<_>>(), "machines": []}))
            }
            "terminal.get" => found.map(|index| self.record(index)).ok_or("not_found"),
            "terminal.read" => {
                let session = &self.sessions[live?];
                let complete = !std::mem::take(&mut self.incomplete_screen);
                Ok(json!({"text": session.screen, "complete": complete, "how": "screen"}))
            }
            "events.subscribe" => found
                .map(|index| json!({"seq": 1, "channel": null, "terminals": [self.record(index)]}))
                .ok_or("not_found"),
            "terminal.send" => {
                let index = live?;
                if let Some(left) = self.starting.checked_sub(1) {
                    self.starting = left;
                    return Err("unavailable");
                }
                let ready = self.sessions[index].status.is_some();
                let text = params["text"].as_str().unwrap_or_default().to_owned();
                self.sessions[index].typed.push(text);
                self.press(index, ["enter".to_owned()].into_iter());
                let session = &self.sessions[index];
                let working = session.status == Some("working");
                let started = ready.then_some(working);
                Ok(json!({"status": session.status, "turn": session.turn, "started": started}))
            }
            "terminal.keys" => {
                let index = live?;
                let keys = params["keys"].as_array().cloned().unwrap_or_default();
                let keys = keys
                    .iter()
                    .map(|key| key.as_str().unwrap_or_default().to_owned());
                self.press(index, keys);
                Ok(json!({}))
            }
            "terminal.interrupt" => {
                let index = live?;
                self.press(index, ["esc".to_owned()].into_iter());
                Ok(json!({"outcome": self.interrupt_outcome.unwrap_or("stopped"), "key": "esc"}))
            }
            "terminal.kill" if self.refuse_destroy => Err("blocked"),
            "terminal.kill" => {
                let index = live?;
                self.sessions[index].end(None);
                Ok(self.record(index))
            }
            "terminal.rm" => match live {
                Ok(_) => Err("live"),
                Err(_) => Ok(json!({})),
            },
            _ => Err("unknown_method"),
        }
    }

    pub fn rex_sessions(&self) -> Vec<Value> {
        self.sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| !session.destroyed)
            .map(|(index, session)| {
                json!({"session_id": format!("session:{index}"), "label": session.name})
            })
            .collect()
    }

    fn rex(&mut self, args: &[&str], input: &Value) -> Result<Value, (i32, &'static str)> {
        const GONE: (i32, &str) = (3, "not_found");
        let gone_session = (3, "session_not_found");
        let numbered = |prefix: &str, value: &str| {
            let index: usize = value.strip_prefix(prefix)?.parse().ok()?;
            (index < self.sessions.len()).then_some(index)
        };
        let session = |value: &str| {
            let index = numbered("session:", value).ok_or(gone_session)?;
            let kept = !self.sessions[index].destroyed;
            kept.then_some(index).ok_or(gone_session)
        };
        let block = |value: &str| {
            let index = numbered("block:", value).ok_or(GONE)?;
            self.sessions[index].live.then_some(index).ok_or(GONE)
        };
        let field = |name: &str| input[name].as_str().unwrap_or_default();
        if let ["send-key", "-s", _, "-b", id, "--", keys @ ..] = args {
            let index = block(id)?;
            self.press(index, keys.iter().map(|key| (*key).to_owned()));
            return Ok(Value::Null);
        }
        let ["api", "call", method, "-"] = args else {
            return Err((2, "usage"));
        };
        let window = |index| json!([{"block_ids": [format!("block:{index}")]}]);
        match *method {
            "session.create" => {
                let options = &input["initial_windows"][0]["layout"]["block"]["options"];
                if !options.is_null() && options["login"] != false {
                    return Err((1, "bad_request"));
                }
                let key = &input["idempotency_key"];
                let earlier = self.sessions.iter().position(|it| it.key == *key);
                let index = earlier.unwrap_or_else(|| self.open(&input["label"], key, options));
                if earlier.is_none() {
                    let initial = &input["initial_windows"][0];
                    self.sessions[index].labels = initial["window_label"].clone();
                    self.sessions[index].block_label = initial["layout"]["block"]["label"].clone();
                    let closes = json!({"on_completion": true, "quick_exit_threshold_ms": 0});
                    let session = &mut self.sessions[index];
                    if !session.live && options["exit"] != closes {
                        (session.live, session.ended_in_open_block) = (true, true);
                    }
                }
                let session = json!({"session_id": format!("session:{index}")});
                Ok(json!({"session": session, "initial_windows": window(index)}))
            }
            "session.attach" => {
                session(field("session_id"))?;
                Ok(json!({}))
            }
            "session.list" => Ok(json!({"sessions": self.rex_sessions()})),
            "session.view" => {
                let index = session(field("session_id"))?;
                let label = self.sessions[index].labels.as_str().unwrap_or("Window 0");
                let layout = json!({"rect": [0, 0, 1, 1], "block_id": format!("block:{index}")});
                if !self.sessions[index].live {
                    return Ok(json!({"windows": []}));
                }
                Ok(json!({"windows": [{"window_id": "window:0", "label": label,
                "layers": [{"kind": "tiled", "layout": layout, "blocks": [{
                    "block_id":layout["block_id"], "label": self.sessions[index].block_label
                }]}]}]}))
            }
            "session.list_blocks" => {
                let index = session(field("session_id"))?;
                let (id, it) = (format!("block:{index}"), &self.sessions[index]);
                let own = it
                    .live
                    .then(|| json!({"block_id": id, "label": it.block_label}));
                let other = self.beside.then(|| json!({"block_id": "block:beside"}));
                let blocks: Vec<_> = own.into_iter().chain(other).collect();
                Ok(json!({"blocks": blocks}))
            }
            "block.close" => {
                let index = block(field("block_id"))?;
                if index != session(field("session_id"))? {
                    return Err(GONE);
                }
                self.sessions[index].end(None);
                Ok(Value::Null)
            }
            "session.destroy" => {
                self.beside = false;
                let index = session(field("session_id"))?;
                if self.refuse_destroy {
                    return Err((3, "conflict"));
                }
                let session = &mut self.sessions[index];
                (session.live, session.destroyed) = (false, true);
                session.events.push(Event::Destroyed);
                Ok(Value::Null)
            }
            "block.event" if input["event"]["type"] == "paste" => {
                let index = block(field("block_id"))?;
                let text = input["event"]["payload"]["text"].as_str();
                self.sessions[index]
                    .typed
                    .push(text.unwrap_or_default().to_owned());
                Ok(json!({}))
            }
            "com.superlogical.terminal.process" => {
                let index = block(field("block_id"))?;
                if let Some(left) = self.unseen.checked_sub(1) {
                    self.unseen = left;
                    return Err(GONE);
                }
                if self.sessions[index].ended_in_open_block {
                    let exit = json!({"exit_code": 1, "error": "exit status 1"});
                    return Ok(json!({"last_exit": exit}));
                }
                let cwd = &self.sessions[index].cwd;
                Ok(json!({"child": {"pid": self.pid(index), "cwd": cwd},
                    "foreground": self.foreground(index, cwd)}))
            }
            "com.superlogical.terminal.program_status" => {
                let index = block(field("block_id"))?;
                if self.status_unavailable {
                    return Err((4, "unavailable"));
                }
                if let Some(reply) = self.status_reply.take() {
                    return Ok(reply);
                }
                let root = self.sessions[index].reported();
                if let Some(after) = self.after_status.take() {
                    after(self);
                }
                let root = root.map(|record| json!({"id": "", "record": record}));
                if let Some(missed) = self.missed_status.take() {
                    self.sessions[index].report(missed);
                }
                let task = json!({"id": "task-1", "record": {"state": "error"}});
                let records: Vec<_> = [task].into_iter().chain(root).collect();
                Ok(json!({"records": records}))
            }
            "com.superlogical.terminal.program_resume_records" => {
                let index = block(field("block_id"))?;
                let session = &self.sessions[index];
                let record = |trusted: bool, id: &str| {
                    json!({"owner": "tui", "cwd": session.cwd, "chosen": true, "trusted": trusted,
                        "source": session.resume_source,
                        "command": [session.resumes[0], session.resumes[1], id]})
                };
                let own = record(true, &session.conversation);
                Ok(json!({"records": [record(false, "planted"), own]}))
            }
            _ => Err((3, "method_not_found")),
        }
    }

    fn hc_line(&self, session: usize, event: &Event) -> Value {
        let root = |state: &'static str| json!({"app": "tui", "state": state});
        let (kind, data) = match event {
            Event::Status(state) => ("status", json!({"records": {}, "status": root(state)})),
            Event::TaskStatus(state) => (
                "status",
                json!({"records": {"task-1": root(state)},
                    "status": self.sessions[session].status.map(root)}),
            ),
            Event::Turn(turn) => ("turn", json!({"state": null, "turn": turn})),
            Event::Ended(code) => ("finished", json!({"reason": "exited", "exit_code": code})),
            Event::Destroyed => ("removed", json!({})),
        };
        json!({"jsonrpc": "2.0", "method": "event",
            "params": {"seq": 2, "terminal": format!("t{session}"), "type": kind, "data": data}})
    }

    fn rex_lines(&self, session: usize, event: &Event) -> Vec<Value> {
        let (session_id, block_id) = (format!("session:{session}"), format!("block:{session}"));
        let wrap = |event: Value| {
            json!({"type": "session_event",
                "payload": {"session_id": session_id, "event": event}})
        };
        let block = |name: &str, payload: Value| {
            wrap(
                json!({"type": "block_event", "payload": {"block_id": block_id,
                "creator_name": "com.superlogical.terminal", "name": name, "payload": payload}}),
            )
        };
        let status = |id: &str, state: &str| {
            let current = &self.sessions[session];
            let data = current
                .reported()
                .filter(|root| id.is_empty() && root["state"] == state)
                .unwrap_or_else(|| json!({"state":state}));
            let record = json!({"id": id, "record": data, "reason": "reported"});
            block("program_status_changed", record)
        };
        let closed = wrap(json!({"type": "block_closed", "payload": {"block_id": block_id}}));
        match event {
            Event::Status(state) => vec![status("", state)],
            Event::TaskStatus(state) => vec![status("task-1", state)],
            Event::Turn(_) => Vec::new(),
            Event::Ended(code) => {
                let exit = json!({"exit_code": code.unwrap_or(-1)});
                vec![block("child_exited", exit), closed]
            }
            Event::Destroyed => {
                let session = json!({"session_id": session_id});
                vec![
                    closed,
                    json!({"type": "session_destroyed", "payload": session}),
                ]
            }
        }
    }
}

struct Subscription {
    session: usize,
    next: usize,
    restarts: usize,
}

impl Subscription {
    fn new(world: &World, session: usize) -> Self {
        Self {
            session,
            next: world.sessions[session].events.len(),
            restarts: world.restarts,
        }
    }

    fn unread(&mut self, world: &World) -> Option<Vec<Event>> {
        if world.restarts != self.restarts || world.down {
            return None;
        }
        let events = world.sessions[self.session].events[self.next..].to_vec();
        self.next += events.len();
        Some(events)
    }
}

pub fn boot_config(
    target: (&str, &str, &ProviderKind),
    host: HostKind,
    cores: &[&FakeCore],
) -> Config {
    boot_with_runtime(target, host, cores, Some("tui"))
}

pub fn boot_with_runtime(
    (node, channel, provider): (&str, &str, &ProviderKind),
    host: HostKind,
    cores: &[&FakeCore],
    runtime: Option<&str>,
) -> Config {
    let mut hosts = json!({});
    for core in cores {
        let endpoint = json!({"execution_node": node, "socket_path": core.socket()});
        let here = (core.kind == host).then(|| (channel.to_owned(), json!("core")));
        hosts[core.kind.as_str()] =
            json!({"endpoints": {"core": endpoint}, "channels": Value::from_iter(here)});
    }
    let binding = json!({"id": channel, "runtime": runtime});
    serde_json::from_value(json!({
        "server": {}, "cluster": {"instance_id": node},
        "agents": [{"id": "hosts", "name": "Hosts", "channels": {provider.as_str(): binding}}],
        "session_hosts": hosts,
    }))
    .unwrap()
}

pub struct FakeCore {
    kind: HostKind,
    dir: tempfile::TempDir,
    world: Arc<Mutex<World>>,
    stop: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

fn locked(world: &Mutex<World>) -> MutexGuard<'_, World> {
    world.lock().unwrap_or_else(|error| error.into_inner())
}

impl FakeCore {
    pub fn start(kind: HostKind) -> Self {
        Self::start_in(kind, &std::env::temp_dir())
    }

    pub fn start_in(kind: HostKind, parent: &Path) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("core")
            .tempdir_in(parent)
            .unwrap();
        let world = Arc::new(Mutex::new(World::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let shared = (world.clone(), stop.clone());
        let listener = UnixListener::bind(dir.path().join("core.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = match kind {
            HostKind::HerdrCore => spawn(move || serve_hc(&listener, &shared.0, &shared.1)),
            HostKind::Rex => {
                let (source, binary) = (dir.path().join("rex.sh"), dir.path().join("rex"));
                std::fs::create_dir(dir.path().join("calls")).unwrap();
                std::fs::write(&source, REX).unwrap();
                run(Command::new("cp").args([&source, &binary]));
                run(Command::new("chmod").arg("755").arg(&binary));
                super::use_core_binary_for_test(dir.path().join("core.sock"), binary);
                let calls = dir.path().join("calls");
                spawn(move || serve_rex((&listener, &calls), &shared.0, &shared.1))
            }
            other => panic!("{other:?} has no fake core"),
        };
        Self {
            kind,
            dir,
            world,
            stop,
            server: Some(server),
        }
    }

    pub fn kind(&self) -> HostKind {
        self.kind
    }

    pub fn world(&self) -> MutexGuard<'_, World> {
        locked(&self.world)
    }

    pub fn shared_world(&self) -> Arc<Mutex<World>> {
        self.world.clone()
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.path().join("core.sock")
    }

    pub fn open_outside(&self, name: &str) -> String {
        let index = self.world().open(&json!(name), &Value::Null, &Value::Null);
        match self.kind {
            HostKind::Rex => format!("session:{index}|block:{index}"),
            _ => format!("t{index}"),
        }
    }

    pub fn reachable(&self, yes: bool) {
        if self.kind == HostKind::Rex {
            self.world().down = !yes;
            return;
        }
        let (socket, away) = (self.socket(), self.dir.path().join("away.sock"));
        let (from, to) = if yes { (away, socket) } else { (socket, away) };
        std::fs::rename(from, to).unwrap();
    }

    pub fn woken_by_hc(&self, leftover: bool) -> PathBuf {
        self.reachable(false);
        if leftover {
            drop(UnixListener::bind(self.socket()).unwrap());
        }
        let at = |name: &str| self.dir.path().join(name);
        let script = format!(
            "#!/bin/sh\necho \"$HC_SOCKET $*\" >> '{}'\nmv -f '{}' '{}'\n",
            at("wakes").display(),
            at("away.sock").display(),
            self.socket().display()
        );
        std::fs::write(at("hc.sh"), script).unwrap();
        run(Command::new("cp").args([at("hc.sh"), at("hc")]));
        run(Command::new("chmod").arg("755").arg(at("hc")));
        super::use_core_binary_for_test(self.socket(), at("hc"));
        at("wakes")
    }

    pub fn rex_binary(&self) -> PathBuf {
        self.dir.path().join("rex")
    }

    pub fn thread_installer(
        &self,
        at: (&str, &str, &ProviderKind),
        others: &[&FakeCore],
    ) -> impl Fn() + Send + Sync + 'static + use<> {
        let config = boot_config(at, self.kind, &[&[self][..], others].concat());
        move || std::mem::forget(force_config_for_test(&config))
    }

    pub fn take_over(
        &self,
        record: &mut HostedExecution,
        others: &[&FakeCore],
    ) -> ForcedSessionHosts {
        let owner = &record.owner;
        let provider = ProviderKind::from_str(&owner.provider).unwrap();
        let at = (&*owner.owner_node, &*owner.channel_id, &provider);
        let config = boot_config(at, self.kind, &[&[self][..], others].concat());
        let forced = force_config_for_test(&config);
        self.world().pid.get_or_insert_with(std::process::id);
        let host = self.host();
        let channel = owner.channel_id.parse().unwrap();
        let name = build_hosted_session_name(channel);
        let created = host.create(&CreateSpec {
            host_name: &name,
            cwd: Path::new("/"),
            argv: &["/bin/program".to_owned()],
            env: &[],
            idempotency_key: &record.execution_nonce,
            labels: &[],
        });
        let handle = created.unwrap().handle;
        let session = HostSessionRef {
            kind: self.kind,
            name: &handle,
        };
        let process = live_process(&*host, session).unwrap().unwrap();
        let expected = record.expected.as_mut().unwrap();
        (expected.root, expected.provider_process) = (process.clone(), process);
        let at = core_endpoint(channel).unwrap();
        record.location = Some(HostedLocation {
            host: self.kind.as_str().into(),
            execution_node: at.execution_node,
            endpoint_config_key: at.key,
            socket_addr: self.socket().display().to_string(),
            named_session: name,
            pane_id: handle,
        });
        forced
    }

    pub async fn take_over_stored(
        &self,
        pool: &PgPool,
        record: &mut HostedExecution,
        others: &[&FakeCore],
    ) -> ForcedSessionHosts {
        let forced = self.take_over(record, others);
        assert!(record.is_consistent(), "{record:?}");
        let stored = sqlx::query(
            "UPDATE sessions SET hosted_execution = $1 WHERE channel_id = $2 AND provider = $3",
        )
        .bind(serde_json::to_value(&*record).unwrap())
        .bind(&record.owner.channel_id)
        .bind(&record.owner.provider)
        .execute(pool)
        .await;
        assert_eq!(stored.unwrap().rows_affected(), 1);
        let marker = session_temp_path(&record.owner.logical_key, "host_kind");
        std::fs::write(marker, self.kind.as_str()).unwrap();
        forced
    }

    pub fn host(&self) -> Arc<dyn InteractiveSessionHost> {
        match self.kind {
            HostKind::Rex => Arc::new(RexHost::new(self.rex_binary(), self.socket())),
            _ => Arc::new(HcHost::new(self.socket(), |at| {
                super::core_binary("hc", at)
            })),
        }
    }
}

impl Drop for FakeCore {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(server) = self.server.take() {
            join_within(server, WAIT_CAP);
        }
    }
}

fn run(command: &mut Command) {
    assert!(command.status().unwrap().success(), "{command:?}");
}

fn serve_hc(listener: &UnixListener, world: &Arc<Mutex<World>>, stop: &Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let (world, stop) = (world.clone(), stop.clone());
                spawn(move || answer_hc(&stream, &world, &stop));
            }
            Err(_) => sleep(TICK),
        }
    }
}

fn answer_hc(mut stream: &UnixStream, world: &Mutex<World>, stop: &AtomicBool) -> Option<()> {
    stream.set_nonblocking(false).ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let request: Value = serde_json::from_str(&line).ok()?;
    let method = request["method"].as_str()?;
    let locked_for_request = || locked(world);
    let (reply, mut subscription) = {
        let mut world = locked(world);
        world.calls.push(method.to_owned());
        if method == "terminal.kill" {
            let stop = world.before_kill.take();
            drop(world);
            if let Some(stop) = stop {
                stop();
            }
            world = locked_for_request();
        }
        if method == "terminal.get" {
            if std::mem::take(&mut world.miss_one) {
                return None;
            }
            let pause = world.before_read.take();
            drop(world);
            if let Some(pause) = pause {
                pause();
            }
            world = locked_for_request();
        }
        if world.down {
            return None;
        }
        let answer = world.hc(method, &request["params"]);
        if matches!(method, "terminal.run" | "terminal.send" | "terminal.keys")
            && std::mem::take(&mut world.lose_reply)
        {
            return None;
        }
        let subscribed = answer
            .as_ref()
            .ok()
            .filter(|_| method == "events.subscribe");
        let session = subscribed.and_then(|reply| {
            let address = reply["terminals"][0]["address"].as_str()?;
            address.strip_prefix('t')?.parse().ok()
        });
        let reply = match answer {
            Ok(result) => json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            Err(kind) => {
                let (message, hint) = match kind {
                    "unavailable" => (
                        "t0 is still starting: its output has not settled",
                        "nothing was typed; check hc read t0, then retry",
                    ),
                    kind => (kind, ""),
                };
                json!({"jsonrpc": "2.0", "id": request["id"],
                    "error": {"code": -32000, "message": message,
                        "data": {"kind": kind, "hint": hint}}})
            }
        };
        let subscription = session.map(|session| Subscription::new(&world, session));
        (reply, subscription)
    };
    stream.write_all(format!("{reply}\n").as_bytes()).ok()?;
    while let Some(subscription) = &mut subscription
        && !stop.load(Ordering::SeqCst)
    {
        let lines: Vec<_> = {
            let world = locked(world);
            let events = subscription.unread(&world)?;
            events
                .iter()
                .map(|event| world.hc_line(subscription.session, event))
                .collect()
        };
        for line in lines {
            stream.write_all(format!("{line}\n").as_bytes()).ok()?;
        }
        sleep(TICK);
    }
    Some(())
}

struct RexCall {
    dir: PathBuf,
}

impl RexCall {
    fn put(&self, name: &str, text: &str) {
        let part = self.dir.join("part");
        let _ =
            std::fs::write(&part, text).and_then(|()| std::fs::rename(part, self.dir.join(name)));
    }

    fn exit(&self, code: i32, error: &str) {
        self.put("err", error);
        self.put("code", &code.to_string());
    }

    fn answer(&self, world: &mut World) {
        let read = |name: &str| std::fs::read_to_string(self.dir.join(name)).unwrap_or_default();
        let (args, stdin) = (read("args"), read("stdin"));
        let args: Vec<_> = args.lines().skip(3).collect();
        let name = if args.first() == Some(&"api") { 2 } else { 0 };
        let method = args.get(name).copied().unwrap_or_default().to_owned();
        world.calls.push(method.clone());
        if world.down {
            self.exit(4, "Error: cannot reach the server");
            return;
        }
        let input = serde_json::from_str(&stdin).unwrap_or_default();
        let answer = world.rex(&args, &input);
        if matches!(method.as_str(), "session.create" | "send-key")
            && std::mem::take(&mut world.lose_reply)
        {
            self.exit(1, "Error: server went away (status=500 code=internal)");
            return;
        }
        match answer {
            Ok(reply) => {
                self.put("line.0", &reply.to_string());
                self.exit(0, "");
            }
            Err((code, why)) => self.exit(code, &format!("Error: refused (status=400 code={why})")),
        }
    }
}

use tungstenite::handshake::server::{Callback, ErrorResponse, Request, Response};

struct RexProtocol;

impl Callback for RexProtocol {
    fn on_request(self, _: &Request, mut res: Response) -> Result<Response, ErrorResponse> {
        res.headers_mut()
            .insert("sec-websocket-protocol", "rex.control.v1".parse().unwrap());
        Ok(res)
    }
}

struct RexPeer {
    socket: tungstenite::WebSocket<UnixStream>,
    subscription: Option<Subscription>,
}

impl RexPeer {
    fn accept(stream: UnixStream) -> Option<Self> {
        stream.set_nonblocking(false).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
        let socket = tungstenite::accept_hdr(stream, RexProtocol).ok()?;
        socket.get_ref().set_nonblocking(true).ok()?;
        Some(Self {
            socket,
            subscription: None,
        })
    }

    fn send(&mut self, frame: Value) -> Option<()> {
        self.socket
            .send(tungstenite::Message::text(frame.to_string()))
            .ok()
    }

    fn forward(&mut self, world: &World) -> Option<()> {
        if let Some(sub) = self.subscription.as_mut() {
            let index = sub.session;
            for event in sub.unread(world)? {
                for line in world.rex_lines(index, &event) {
                    self.send(json!({"type":"event","payload":line}))?;
                }
            }
        }
        Some(())
    }

    fn pump(&mut self, world: &mut World) -> Option<()> {
        if world.down {
            return None;
        }
        self.forward(world)?;
        let text = match self.socket.read() {
            Ok(tungstenite::Message::Text(text)) => text,
            Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                return Some(());
            }
            _ => return None,
        };
        let req: Value = serde_json::from_str(&text).ok()?;
        if req["type"] == "hello" {
            return self.send(json!({"type":"welcome","protocol":"rex.control.v1"}));
        }
        let method = req["method"].as_str()?;
        world.calls.push(method.into());
        let input = &req["payload"];
        let mut frame = json!({"type":"response","id":req["id"]});
        match world.rex(&["api", "call", method, "-"], input) {
            Ok(reply) => {
                if method == "session.attach" {
                    let index = input["session_id"]
                        .as_str()?
                        .strip_prefix("session:")?
                        .parse()
                        .ok()?;
                    self.subscription = Some(Subscription::new(world, index));
                }
                frame["payload"] = reply;
            }
            Err((_, code)) => {
                frame["error"] =
                    json!({"code":code,"status":if code.ends_with("not_found"){404}else{500}})
            }
        }
        if !world.down {
            self.forward(world)?;
        }
        self.send(frame)
    }
}

fn serve_rex((listener, calls): (&UnixListener, &Path), world: &Mutex<World>, stop: &AtomicBool) {
    let mut seen = HashSet::new();
    let mut peers: Vec<RexPeer> = vec![];
    while !stop.load(Ordering::SeqCst) {
        for entry in std::fs::read_dir(calls).into_iter().flatten().flatten() {
            let dir = entry.path();
            if dir.join("ready").exists() && seen.insert(dir.clone()) {
                RexCall { dir }.answer(&mut locked(world));
            }
        }
        while let Ok((stream, _)) = listener.accept() {
            peers.extend(RexPeer::accept(stream));
        }
        peers.retain_mut(|peer| peer.pump(&mut locked(world)).is_some());
        sleep(TICK);
    }
}

pub mod session_fixture_tests {
    use super::{FakeCore, HostKind};
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedState, test_support,
    };
    use std::path::{Path, PathBuf};
    pub const NODE: &str = "mac-mini";
    pub const KEY: &str = "core";
    pub const SESSION: &str = "adk-1";
    pub const PANE: &str = "t0";
    pub struct SessionFixture {
        pub core: FakeCore,
        expected: ExpectedExecution,
        socket: PathBuf,
    }
    impl SessionFixture {
        pub fn start() -> Self {
            let core = FakeCore::start(HostKind::HerdrCore);
            let mut owner = test_support::owner("1");
            owner.owner_node = NODE.into();
            let mut record = test_support::record(&owner, "fixture", HostedState::Bound);
            let _guard = core.take_over(&mut record, &[]);
            let socket = core.socket();
            core.world().sessions[0].report("idle");
            Self {
                core,
                expected: record.expected.unwrap(),
                socket,
            }
        }
        pub fn socket(&self) -> &Path {
            &self.socket
        }
        pub fn expected(&self, nonce: &str) -> ExpectedExecution {
            ExpectedExecution {
                binding_nonce: nonce.to_owned(),
                ..self.expected.clone()
            }
        }
        pub fn end(&self) {
            self.core.world().sessions[0].end(None);
        }
        pub fn register(&self) -> crate::config::session_hosts::ForcedSessionHosts {
            crate::config::session_hosts::force_at_for_test(
                Some(NODE),
                &[(1, NODE)],
                self.socket(),
                Some(KEY),
            )
        }
        pub fn thread_installer(&self) -> impl Fn() + Send + Sync + 'static {
            self.core.thread_installer(
                (NODE, "1", &crate::domain::provider::ProviderKind::Claude),
                &[],
            )
        }
        pub fn reads(&self) -> usize {
            self.core
                .world()
                .calls
                .iter()
                .filter(|m| *m == "terminal.get")
                .count()
        }
        pub fn keys(&self) -> Vec<String> {
            self.core.world().sessions[0].keys.clone()
        }
    }
}
