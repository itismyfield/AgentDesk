use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use std::{fs, io, path::Path};

use serde_json::Value;

use super::{Action, Direction, Header, Prefix, Record, State};
use crate::services::agy_acp::dialect::{Dialect, LONG_IDLE, Wake};
use crate::services::agy_acp::wire;

const STARTUP_GRACE: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SetupDeadline {
    pub(super) epoch: u64,
    pub(super) at: tokio::time::Instant,
}

enum Outgoing {
    Other,
    Setup,
    Prompt(String),
}

fn recorded_setup(action: &Action, frame: &Value) -> bool {
    action.direction == Direction::Request
        && action.rpc_id.as_ref() == frame.get("id")
        && frame["id"]
            .as_u64()
            .is_some_and(|id| action.key == format!("setup:{id}"))
        && frame.get("result").is_none()
        && frame.get("error").is_none()
        && matches!(
            frame["method"].as_str(),
            Some("initialize" | "session/new" | "session/resume" | "session/set_config_option")
        )
}

pub(super) const OPENED: &str = "recorded_opened";

pub(super) struct Activity {
    since: Instant,
    outgoing: HashMap<Value, Outgoing>,
    incoming: HashSet<Value>,
    writes: HashMap<u64, bool>,
    setup_write_failed: bool,
    tools: HashSet<(String, String)>,
    tasks: HashSet<String>,
    dialect: Dialect,
    repeating: bool,
    wakes_at: Option<Instant>,
    setup: Option<SetupDeadline>,
    prompt_admitted: Option<u64>,
    unreadable: bool,
}

impl Activity {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            since: now,
            outgoing: HashMap::new(),
            incoming: HashSet::new(),
            writes: HashMap::new(),
            setup_write_failed: false,
            tools: HashSet::new(),
            tasks: HashSet::new(),
            dialect: Dialect::default(),
            repeating: false,
            wakes_at: None,
            setup: None,
            prompt_admitted: None,
            unreadable: false,
        }
    }

    fn has_open_prompt(&self) -> bool {
        self.outgoing
            .values()
            .any(|kind| matches!(kind, Outgoing::Prompt(_)))
    }

    pub(super) fn record(&mut self, record: &Record, start: u64, now: Instant) {
        match record {
            Record::Intent { epoch, body } => {
                let opened = body["kind"] == OPENED
                    && !self
                        .outgoing
                        .values()
                        .any(|kind| matches!(kind, Outgoing::Setup));
                self.setup.take_if(|setup| opened && setup.epoch == *epoch);
            }
            Record::Accepted { action, epoch } => {
                if action.key.starts_with("foreground-prompt:") {
                    self.setup = None;
                } else if !self.has_open_prompt()
                    && action.direction == Direction::Request
                    && action.key.starts_with("setup:")
                {
                    self.setup.get_or_insert_with(|| SetupDeadline {
                        epoch: *epoch,
                        at: tokio::time::Instant::now() + STARTUP_GRACE,
                    });
                }
                let setup = self.rpc(&action.raw, true, Some(action));
                if self.has_open_prompt() {
                    self.prompt_admitted.get_or_insert(start);
                    self.setup = None;
                }
                self.writes.insert(start, setup);
            }
            Record::Inbound { raw, .. } => {
                self.rpc(raw, false, None);
                if self.prompt_admitted.is_some()
                    && !self
                        .outgoing
                        .values()
                        .any(|kind| matches!(kind, Outgoing::Setup))
                {
                    self.setup = None;
                }
            }
            Record::WriteResult {
                accepted_start,
                complete,
                unsent,
            } => match self.writes.remove(accepted_start) {
                None => self.unreadable = true,
                Some(true) => self.setup_write_failed |= !complete,
                Some(false) if *unsent && self.prompt_admitted == Some(*accepted_start) => {
                    self.prompt_admitted = None;
                    let sent = |kind: &Outgoing| !matches!(kind, Outgoing::Prompt(_));
                    self.outgoing.retain(|_, kind| sent(kind));
                }
                Some(false) => self.unreadable |= !complete,
            },
            Record::Barrier { .. } | Record::Exit { .. } | Record::Seal | Record::Header { .. } => {
                return;
            }
        }
        self.since = now;
    }

    fn rpc(&mut self, raw: &[u8], outgoing: bool, action: Option<&Action>) -> bool {
        let Ok(frame) = serde_json::from_slice::<Value>(raw) else {
            self.unreadable |= outgoing;
            return false;
        };
        if frame["jsonrpc"] != "2.0" {
            self.unreadable |= outgoing || frame.get("id").is_some();
            return false;
        }
        let setup = action.is_some_and(|a| recorded_setup(a, &frame)) && !self.has_open_prompt();
        if let Some(id) = frame.get("id") {
            if !id.is_u64() && !id.is_string() {
                self.unreadable = true;
                return false;
            }
            let request = frame["method"].is_string();
            if !request && (frame.get("result").is_some() == frame.get("error").is_some()) {
                self.unreadable = true;
                return false;
            }
            match (outgoing, request) {
                (true, true) => {
                    let kind = if setup {
                        Outgoing::Setup
                    } else if frame["method"] == "session/prompt"
                        && let Some(session) = frame["params"]["sessionId"].as_str()
                    {
                        Outgoing::Prompt(session.to_owned())
                    } else {
                        Outgoing::Other
                    };
                    self.unreadable |= self.outgoing.insert(id.clone(), kind).is_some();
                }
                (false, true) => self.unreadable |= !self.incoming.insert(id.clone()),
                (true, false) => {
                    self.incoming.remove(id);
                }
                (false, false) => match self.outgoing.remove(id) {
                    Some(Outgoing::Prompt(session))
                        if !self.outgoing.values().any(
                            |kind| matches!(kind, Outgoing::Prompt(owner) if owner == &session),
                        ) && !(self.dialect.streams()
                            && wire::parse_stop_reason(&frame["result"]).completed()) =>
                    {
                        self.tools.retain(|(owner, _)| owner != &session);
                    }
                    Some(Outgoing::Setup) if frame["result"]["agentInfo"].is_object() => {
                        self.dialect = Dialect::of_agent(&frame["result"]);
                    }
                    _ => {}
                },
            }
        }
        let params = &frame["params"];
        let update = &params["update"];
        let kind = update["sessionUpdate"].as_str();
        let new_call = kind == Some("tool_call");
        if outgoing || frame["method"] != "session/update" {
            return setup;
        }
        match self.dialect.task(update) {
            Some((task, true)) => self.tasks.insert(task.to_owned()),
            Some((task, false)) => self.tasks.remove(task),
            None => false,
        };
        if new_call || kind == Some("tool_call_update") {
            match self.dialect.wake(update, chrono::Local::now()) {
                Some(Wake::Repeating) => self.repeating = true,
                Some(Wake::Once(after)) => {
                    self.wakes_at = self.wakes_at.max(Instant::now().checked_add(after));
                }
                None => {}
            }
            let (Some(session), Some(tool)) =
                (params["sessionId"].as_str(), update["toolCallId"].as_str())
            else {
                self.unreadable = true;
                return false;
            };
            let key = (session.to_owned(), tool.to_owned());
            match wire::tool_open(new_call, update["status"].as_str()) {
                Some(true) => self.tools.insert(key),
                Some(false) => self.tools.remove(&key),
                None => false,
            };
        }
        setup
    }

    pub(super) fn dialect(&self) -> Dialect {
        self.dialect
    }

    pub(super) fn transferable(&self) -> bool {
        matches!(self.diagnostics(), (0, tools, _, 0, false, false)
            if tools == 0 || self.dialect.streams())
    }

    pub(super) fn setup_deadline(&self) -> Option<SetupDeadline> {
        self.setup
    }

    pub(super) fn diagnostics(&self) -> (usize, usize, usize, usize, bool, bool) {
        (
            self.writes.len(),
            self.tools.len(),
            self.incoming.len(),
            self.outgoing.len(),
            self.unreadable,
            self.setup_write_failed,
        )
    }

    pub(super) fn parked(&self, session: &str, schedule: impl Fn(&str) -> bool) -> bool {
        matches!(self.diagnostics(), (0, _, 0, _, false, false))
            && self
                .outgoing
                .values()
                .all(|op| matches!(op, Outgoing::Prompt(owner) if owner == session))
            && self
                .tools
                .iter()
                .all(|(owner, id)| owner == session && schedule(id))
    }

    pub(super) fn quiet(&self) -> bool {
        self.quiet_with_setup_debt(false)
    }

    fn quiet_with_setup_debt(&self, allow_setup_debt: bool) -> bool {
        !self.unreadable
            && self.incoming.is_empty()
            && self.tools.is_empty()
            && (allow_setup_debt || !self.setup_write_failed)
            && self
                .outgoing
                .values()
                .all(|op| allow_setup_debt && matches!(op, Outgoing::Setup))
            && self.writes.values().all(|setup| allow_setup_debt && *setup)
    }

    fn expired(&self, now: Instant) -> bool {
        let limit = if self.repeating {
            LONG_IDLE
        } else {
            self.dialect.idle_limit()
        };
        self.quiet()
            && self.tasks.is_empty()
            && self.wakes_at.is_none_or(|wake| wake <= now)
            && now.saturating_duration_since(self.since) >= limit
    }
}

impl State {
    pub(super) fn retire_idle(&mut self, header: &Header, end: u64, now: Instant) -> bool {
        let retiring = header == &self.header && self.progress.borrow().retiring;
        retiring || self.idle.expired(now) && self.retire_quiet(header, end)
    }

    pub(super) fn retire_quiet(&mut self, header: &Header, end: u64) -> bool {
        let progress = *self.progress.borrow();
        if header != &self.header
            || end != progress.end
            || progress.exited
            || progress.retiring
            || self.input_failed
            || !self.idle.quiet()
        {
            return false;
        }
        self.progress
            .send_modify(|progress| progress.retiring = true);
        true
    }
}

pub(in crate::services::agy_acp) fn sealed_quiet(prefix: Prefix, end: u64) -> io::Result<bool> {
    inactive(prefix, end, false, true, |_| {})
}

pub(in crate::services::agy_acp) fn ended(
    relay: &Path,
    mut prefix: Prefix,
    end: u64,
) -> io::Result<bool> {
    let (mut sealed, mut accepted) = (false, false);
    while let Some(entry) = prefix.next_until(end)? {
        sealed = matches!(entry.record, Record::Seal);
        accepted |= matches!(entry.record, Record::Accepted { .. });
    }
    if sealed {
        return Ok(true);
    }
    #[cfg(windows)]
    let _ = relay;
    #[cfg(unix)]
    match super::journal::open_private(&relay.with_file_name(super::CHILD)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        child => {
            let group: crate::services::process::tree::OwnedGroup =
                serde_json::from_reader(child?)?;
            return group.end();
        }
    }
    Ok(!accepted)
}

pub(super) fn sealed_unadmitted(prefix: Prefix, end: u64) -> io::Result<bool> {
    inactive(prefix, end, true, true, |_| {})
}

pub(super) fn inspect_activity(
    dir: &Path,
    header: &Header,
    inspect: fn(Prefix, u64) -> io::Result<bool>,
) -> io::Result<bool> {
    match fs::symlink_metadata(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
        Ok(_) => {
            let mut prefix = Prefix::open(dir, header)?;
            let end = prefix.durable_end()?;
            inspect(prefix, end)
        }
    }
}

pub(super) fn unadmitted(prefix: Prefix, end: u64) -> io::Result<bool> {
    inactive(prefix, end, true, false, |_| {})
}

pub(super) fn inactive(
    mut prefix: Prefix,
    end: u64,
    require_no_prompt: bool,
    require_seal: bool,
    mut observe: impl FnMut(&Record),
) -> io::Result<bool> {
    let first = prefix.position();
    let mut never_started = false;
    let mut exited = false;
    let mut activity = Activity::new(Instant::now());
    while let Some(entry) = prefix.next_until(end)? {
        observe(&entry.record);
        match &entry.record {
            Record::Seal => {
                return Ok((!require_seal
                    || never_started
                    || exited
                        && activity.quiet_with_setup_debt(
                            activity.prompt_admitted.is_none() || activity.setup.is_some(),
                        ))
                    && !(require_no_prompt
                        && (activity.prompt_admitted.is_some() || activity.unreadable))
                    && entry.span.end == end
                    && prefix.durable_end()? == end);
            }
            _ if never_started || exited => return Ok(false),
            Record::Intent { epoch: 0, body }
                if entry.span.start == first
                    && *body == serde_json::json!({"kind": super::SPAWN_FAILED}) =>
            {
                never_started = true;
            }
            Record::Exit { .. } => exited = true,
            record => activity.record(record, entry.span.start, Instant::now()),
        }
    }
    Ok(!require_seal
        && activity.prompt_admitted.is_none()
        && !activity.unreadable
        && prefix.durable_end()? == end)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN_IDLE: Duration = LONG_IDLE;

    #[test]
    fn idle_retire_fences_only_the_exact_relay_at_its_latest_frontier() {
        use crate::services::agy_acp::relay::Relay;
        let root = tempfile::tempdir().unwrap();
        let header = Header::new(42, uuid::Uuid::new_v4(), "fixture".into());
        let mut foreign = header.clone();
        foreign.execution_nonce = uuid::Uuid::new_v4();
        let relay = Relay::create(&root.path().join("relay"), header.clone()).unwrap();
        let mut state = relay.state.0.lock().unwrap();
        let end = state.log.end();
        let began = Instant::now();
        let now = began + MIN_IDLE;
        state.idle = Activity::new(began);
        assert!(!state.retire_idle(&foreign, end, now));
        assert!(!state.retire_idle(&header, end - 1, now));
        assert!(state.retire_idle(&header, end, now));
        assert!(state.retire_idle(&header, end, now));
        assert!(!state.retire_idle(&foreign, end, now));
        assert!(state.attach(header, true).is_err());
        assert_eq!(state.log.end(), end);
    }

    #[test]
    fn six_hours_without_rpc_write_or_native_tool_work_is_required() {
        let now = Instant::now();
        let later = now + MIN_IDLE;
        let mut idle = Activity::new(now);
        assert!(!idle.expired(later - Duration::from_secs(1)));
        assert!(idle.expired(later));
        let request = Record::Accepted {
            epoch: 1,
            action: Action {
                key: "prompt".into(),
                cause: 0,
                members: Vec::new(),
                direction: Direction::Request,
                rpc_id: Some(Value::from(4)),
                raw: br#"{"jsonrpc":"2.0","id":4,"method":"session/prompt"}"#.to_vec(),
            },
        };
        idle.record(&request, 5, now);
        idle.record(
            &Record::Inbound {
                tool_images: Default::default(),
                terminal_at: None,
                raw: br#"{"jsonrpc":"2.0","id":4,"result":{}}"#.to_vec(),
            },
            8,
            now,
        );
        assert!(
            !idle.expired(later),
            "response alone does not confirm the write"
        );
        idle.record(
            &Record::WriteResult {
                accepted_start: 5,
                complete: true,
                unsent: false,
            },
            10,
            now,
        );
        let tool = |status| {
            Record::Inbound {
            tool_images: Default::default(),
            terminal_at: None,
            raw: serde_json::to_vec(&serde_json::json!({
                "jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":"test","update":{"sessionUpdate":"tool_call_update","toolCallId":"a","status":status}
                }
            })).unwrap(),
        }
        };
        idle.record(&tool("in_progress"), 12, now);
        assert!(!idle.expired(later), "provider tool can outlive its prompt");
        idle.record(&tool("completed"), 15, later);
        assert!(!idle.expired(later), "completion restarts the idle window");
        assert!(idle.expired(later + MIN_IDLE));
        idle.rpc(
            br#"{"jsonrpc":"2.0","id":"server","method":"session/request_permission"}"#,
            false,
            None,
        );
        assert!(!idle.expired(later + MIN_IDLE));
        idle.rpc(
            br#"{"jsonrpc":"2.0","id":"server","result":{}}"#,
            true,
            None,
        );
        assert!(idle.expired(later + MIN_IDLE));
    }

    const MINUTE: Duration = Duration::from_secs(60);

    fn inbound(frame: Value) -> Record {
        Record::Inbound {
            tool_images: Default::default(),
            terminal_at: None,
            raw: serde_json::to_vec(&frame).unwrap(),
        }
    }

    fn update(update: Value) -> Record {
        inbound(
            serde_json::json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": "s", "update": update}}),
        )
    }

    fn request(idle: &mut Activity, key: &str, id: u64, method: &str, now: Instant) {
        let frame = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method,
            "params": {"sessionId": "s"}});
        let action = Action {
            key: key.into(),
            cause: 0,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(id.into()),
            raw: serde_json::to_vec(&frame).unwrap(),
        };
        idle.record(&Record::Accepted { epoch: 1, action }, id, now);
        let written = Record::WriteResult {
            accepted_start: id,
            complete: true,
            unsent: false,
        };
        idle.record(&written, id, now);
    }

    fn agent(name: &str, now: Instant) -> Activity {
        let mut idle = Activity::new(now);
        request(&mut idle, "setup:1", 1, "initialize", now);
        let name = format!("@agentclientprotocol/{name}");
        let reply = serde_json::json!({"jsonrpc": "2.0", "id": 1,
            "result": {"agentInfo": {"name": name}}});
        idle.record(&inbound(reply), 0, now);
        idle
    }

    #[test]
    fn idle_stream_retires_after_thirty_minutes_when_nothing_runs() {
        let now = Instant::now();
        for name in ["claude-agent-acp", "codex-acp"] {
            let idle = agent(name, now);
            assert!(!idle.expired(now + 29 * MINUTE), "{name}");
            assert!(idle.expired(now + 30 * MINUTE), "{name}");
        }
        let agy = agent("antigravity", now);
        assert!(!agy.expired(now + 359 * MINUTE) && agy.expired(now + 360 * MINUTE));

        let mut idle = agent("claude-agent-acp", now);
        let task = |kind: &str, state: &str| {
            update(serde_json::json!({"sessionUpdate": kind, "asyncTaskId": "a", "state": state}))
        };
        idle.record(&task("async_task_spawned", "running"), 0, now);
        assert!(idle.quiet() && !idle.expired(now + 600 * MINUTE));
        idle.record(&task("async_task_state_update", "completed"), 0, now);
        assert!(!idle.expired(now + 29 * MINUTE) && idle.expired(now + 30 * MINUTE));
    }

    #[test]
    fn cron_session_outlives_the_thirty_minute_idle_limit() {
        let schedule = |tool: &str, input: Value| {
            update(
                serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "t",
                "status": "completed", "_meta": {"claudeCode": {"toolName": tool}},
                "rawInput": input}),
            )
        };
        let now = Instant::now();
        let mut idle = agent("claude-agent-acp", now);
        let cron = serde_json::json!({"cron": "0 9 * * *", "recurring": true});
        idle.record(&schedule("CronCreate", cron), 0, now);
        assert!(!idle.expired(now + 359 * MINUTE) && idle.expired(now + 360 * MINUTE));

        let mut idle = agent("claude-agent-acp", now);
        let wake = serde_json::json!({"delaySeconds": 3000});
        idle.record(&schedule("ScheduleWakeup", wake), 0, now);
        assert!(
            !idle.expired(now + 79 * MINUTE),
            "50 minutes and then 30 more"
        );
        assert!(idle.expired(now + 81 * MINUTE));
    }

    #[test]
    fn codex_background_terminal_before_the_prompt_reply_keeps_the_session_busy() {
        let now = Instant::now();
        for (name, keeps) in [
            ("codex-acp", true),
            ("claude-agent-acp", true),
            ("antigravity", false),
        ] {
            let mut idle = agent(name, now);
            request(&mut idle, "foreground-prompt:a", 2, "session/prompt", now);
            let tool = |kind: &str, status: &str| {
                update(
                    serde_json::json!({"sessionUpdate": kind, "toolCallId": "server",
                    "status": status}),
                )
            };
            idle.record(&tool("tool_call", "in_progress"), 0, now);
            let reply = serde_json::json!({"jsonrpc": "2.0", "id": 2,
                "result": {"stopReason": "end_turn"}});
            idle.record(&inbound(reply), 0, now);
            assert_eq!(!idle.quiet(), keeps, "{name}");
            assert_eq!(!idle.expired(now + 600 * MINUTE), keeps, "{name}");
            assert!(idle.transferable(), "{name}");
            idle.record(&tool("tool_call_update", "completed"), 0, now);
            assert!(idle.expired(now + 600 * MINUTE), "{name}");
        }
    }

    #[test]
    fn cancelled_prompt_clears_only_its_session_tools_after_the_last_response() {
        let mut idle = Activity::new(Instant::now());
        idle.rpc(br#"{"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"sessionId":"target"}}"#, true, None);
        idle.rpc(br#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"target"}}"#, true, None);
        idle.tools.extend([
            ("target".into(), "one".into()),
            ("foreign".into(), "two".into()),
        ]);
        idle.rpc(
            br#"{"jsonrpc":"2.0","id":1,"result":{"stopReason":"cancelled"}}"#,
            false,
            None,
        );
        assert_eq!(idle.tools.len(), 2);
        idle.rpc(
            br#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"cancelled"}}"#,
            false,
            None,
        );
        assert_eq!(
            idle.tools,
            HashSet::from([("foreign".into(), "two".into())])
        );
    }

    #[test]
    fn sealed_setup_write_debt_releases_only_a_proven_unadmitted_relay() {
        use crate::services::agy_acp::relay::Relay;
        use serde_json::json;

        for (complete, prompt, unknown, impostor, sealed, quiet) in [
            (None, false, false, false, true, true),
            (Some(false), false, false, false, true, true),
            (None, true, false, false, true, false),
            (Some(false), true, false, false, true, false),
            (None, false, true, false, true, false),
            (Some(false), false, false, true, true, false),
            (None, false, false, false, false, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("relay");
            let header = Header::new(42, uuid::Uuid::new_v4(), "fixture".into());
            let relay = Relay::create(&dir, header.clone()).unwrap();
            let mut state = relay.state.0.lock().unwrap();
            let setup = state
                .append(Record::Accepted {
                    epoch: 1,
                    action: Action {
                        key: "setup:1".into(),
                        cause: 0,
                        members: Vec::new(),
                        direction: Direction::Request,
                        rpc_id: Some(json!(1)),
                        raw: serde_json::to_vec(&json!({
                            "jsonrpc":"2.0","id":1,
                            "method": if impostor { "unrelated" } else { "initialize" }
                        }))
                        .unwrap(),
                    },
                })
                .unwrap();
            if let Some(complete) = complete {
                state
                    .append(Record::WriteResult {
                        accepted_start: setup.start,
                        complete,
                        unsent: false,
                    })
                    .unwrap();
            }
            if unknown {
                state
                    .append(Record::WriteResult {
                        accepted_start: setup.start - 1,
                        complete: false,
                        unsent: false,
                    })
                    .unwrap();
            }
            if prompt {
                state
                    .append(Record::Inbound {
                        tool_images: Default::default(),
                        terminal_at: None,
                        raw: br#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_vec(),
                    })
                    .unwrap();
                let admitted = state.append(Record::Accepted {
                    epoch: 1,
                    action: Action {
                        key: "foreground-prompt:fixture".into(),
                        cause: 0,
                        members: Vec::new(),
                        direction: Direction::Request,
                        rpc_id: Some(json!(2)),
                        raw: br#"{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"s"}}"#.to_vec(),
                    },
                }).unwrap();
                state
                    .append(Record::WriteResult {
                        accepted_start: admitted.start,
                        complete: true,
                        unsent: false,
                    })
                    .unwrap();
                state
                    .append(Record::Inbound {
                        tool_images: Default::default(),
                        terminal_at: None,
                        raw: br#"{"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}}"#
                            .to_vec(),
                    })
                    .unwrap();
            }
            state
                .append(Record::Exit {
                    code: Some(0),
                    signal: None,
                })
                .unwrap();
            if sealed {
                state.append(Record::Seal).unwrap();
            }
            let end = state.log.end();
            drop(state);
            assert_eq!(
                sealed_quiet(Prefix::open(&dir, &header).unwrap(), end).unwrap(),
                quiet
            );
            assert_eq!(
                sealed_unadmitted(Prefix::open(&dir, &header).unwrap(), end).unwrap(),
                quiet
            );
        }
    }

    #[test]
    fn canceled_and_statusless_tool_patches_stay_quiet_in_the_sealed_relay() {
        use crate::services::agy_acp::relay::Relay;

        let root = tempfile::tempdir().unwrap();
        for (terminal, partial) in [("canceled", false), ("completed", true)] {
            let dir = root.path().join(terminal);
            let header = Header::new(42, uuid::Uuid::new_v4(), "fixture".into());
            let relay = Relay::create(&dir, header.clone()).unwrap();
            let mut state = relay.state.0.lock().unwrap();
            let update = |kind, status: Option<&str>| {
                let mut update = serde_json::json!({
                    "sessionUpdate": kind,
                    "toolCallId": "a"
                });
                if let Some(status) = status {
                    update["status"] = status.into();
                }
                Record::Inbound {
                    tool_images: Default::default(),
                    terminal_at: None,
                    raw: serde_json::to_vec(&serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": { "sessionId": "fixture", "update": update }
                    }))
                    .unwrap(),
                }
            };
            state.append(update("tool_call", None)).unwrap();
            assert!(!state.idle.quiet());
            state
                .append(update("tool_call_update", Some(terminal)))
                .unwrap();
            assert!(state.idle.quiet(), "{terminal}");
            if partial {
                state.append(update("tool_call_update", None)).unwrap();
                assert!(
                    state.idle.quiet(),
                    "partial update reopened a terminal tool"
                );
            }
            state
                .append(Record::Exit {
                    code: Some(0),
                    signal: None,
                })
                .unwrap();
            let end = state.append(Record::Seal).unwrap().end;
            drop(state);
            assert!(sealed_quiet(Prefix::open(&dir, &header).unwrap(), end).unwrap());
        }
    }
}
