use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use std::{fs, io, path::Path};

use chrono::{DateTime, Local};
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
            Some(
                "initialize"
                    | "session/new"
                    | "session/resume"
                    | "session/set_config_option"
                    | "session/status"
                    | "session/close"
            )
        )
}

pub(super) const OPENED: &str = "recorded_opened";

type PendingChoice = (Value, Option<Value>);

#[derive(PartialEq)]
enum Owed {
    Untold,
    Told,
}

pub(super) struct Activity {
    since: Instant,
    outgoing: HashMap<Value, Outgoing>,
    incoming: HashMap<Value, Option<Value>>,
    writes: HashMap<u64, (bool, Option<PendingChoice>)>,
    setup_write_failed: bool,
    tools: HashMap<(String, String), Option<String>>,
    tasks: HashSet<String>,
    subagents: HashMap<String, Instant>,
    holds_turn: bool,
    owed_report: Option<Owed>,
    dialect: Dialect,
    repeating: bool,
    wakes_at: Option<Instant>,
    replayed: Option<(Instant, DateTime<Local>)>,
    setup: Option<SetupDeadline>,
    prompt_admitted: Option<u64>,
    unreadable: bool,
}

impl Activity {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            since: now,
            outgoing: HashMap::new(),
            incoming: HashMap::new(),
            writes: HashMap::new(),
            setup_write_failed: false,
            tools: HashMap::new(),
            tasks: HashSet::new(),
            subagents: HashMap::new(),
            holds_turn: false,
            owed_report: None,
            dialect: Dialect::default(),
            repeating: false,
            wakes_at: None,
            replayed: None,
            setup: None,
            prompt_admitted: None,
            unreadable: false,
        }
    }

    pub(super) fn has_open_prompt(&self) -> bool {
        self.outgoing
            .values()
            .any(|kind| matches!(kind, Outgoing::Prompt(_)))
    }

    pub(super) fn record(&mut self, record: &Record, start: u64, now: Instant) {
        if matches!(
            record,
            Record::Barrier { .. } | Record::Exit { .. } | Record::Seal | Record::Header { .. }
        ) {
            return;
        }
        self.since = now;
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
                let reply = action
                    .rpc_id
                    .as_ref()
                    .filter(|_| action.is_choice())
                    .and_then(|id| self.incoming.remove_entry(id));
                let setup = self.rpc(&action.raw, true, Some(action));
                if self.has_open_prompt() {
                    self.prompt_admitted.get_or_insert(start);
                    self.setup = None;
                }
                self.writes.insert(start, (setup, reply));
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
                Some((true, _)) => self.setup_write_failed |= !complete,
                Some((false, Some((id, prompt)))) if *unsent => {
                    self.incoming.entry(id).or_insert(prompt);
                }
                Some((false, _)) if *unsent && self.prompt_admitted == Some(*accepted_start) => {
                    self.prompt_admitted = None;
                    let sent = |kind: &Outgoing| !matches!(kind, Outgoing::Prompt(_));
                    self.outgoing.retain(|_, kind| sent(kind));
                }
                Some((false, _)) => self.unreadable |= !complete,
            },
            _ => {}
        }
    }

    fn prompts_for<'a>(&'a self, session: &'a str) -> impl Iterator<Item = &'a Value> {
        self.outgoing.iter().filter_map(move |(id, kind)| {
            matches!(kind, Outgoing::Prompt(owner) if owner == session).then_some(id)
        })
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
                    if setup && frame["method"] == "initialize" {
                        self.holds_turn = !wire::announces(
                            &frame["params"]["clientCapabilities"],
                            "backgroundSubagents",
                        );
                    }
                    let kind = if setup {
                        Outgoing::Setup
                    } else if frame["method"] == "session/prompt"
                        && let Some(session) = frame["params"]["sessionId"].as_str()
                    {
                        self.owed_report = None;
                        Outgoing::Prompt(session.to_owned())
                    } else {
                        Outgoing::Other
                    };
                    self.unreadable |= self.outgoing.insert(id.clone(), kind).is_some();
                }
                (false, true) => {
                    let prompt = frame["params"]["sessionId"].as_str().and_then(|session| {
                        let mut prompts = self.prompts_for(session);
                        let id = prompts.next()?;
                        (frame["method"] == "session/request_permission"
                            && prompts.next().is_none())
                        .then(|| id.clone())
                    });
                    self.unreadable |= self.incoming.insert(id.clone(), prompt).is_some();
                }
                (true, false) => {
                    self.incoming.remove(id);
                }
                (false, false) => match self.outgoing.remove(id) {
                    Some(Outgoing::Prompt(session)) => {
                        let reason = wire::parse_stop_reason(&frame["result"]);
                        if self.prompts_for(&session).next().is_none()
                            && !(self.dialect.streams() && reason.completed())
                        {
                            self.tools.retain(|(owner, _), _| owner != &session);
                        }
                        if reason == wire::StopReason::EndTurn {
                            self.owed_report.take_if(|owed| *owed == Owed::Told);
                        }
                        if self.holds_turn && reason.completed() {
                            self.subagents.clear();
                        }
                        if crate::services::agy_acp::rpc::exact_prompt_terminal(&frame)
                            && reason == wire::StopReason::Cancelled
                        {
                            self.subagents.clear();
                            self.incoming
                                .retain(|_, prompt| prompt.as_ref() != Some(id));
                            for (_, reply) in self.writes.values_mut() {
                                reply.take_if(|(_, prompt)| prompt.as_ref() == Some(id));
                            }
                        }
                    }
                    Some(Outgoing::Setup) if frame["result"]["agentInfo"].is_object() => {
                        self.dialect = Dialect::of_agent(&frame["result"]);
                    }
                    _ => {}
                },
            }
        }
        let params = &frame["params"];
        if !outgoing && frame["method"] == "$/cancel_request" {
            self.incoming.remove(&params["requestId"]);
            for (_, reply) in self.writes.values_mut() {
                reply.take_if(|(id, _)| *id == params["requestId"]);
            }
        }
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
        if self.dialect.turn_task(update) == Some(true) {
            self.owed_report = None;
        } else if self.dialect.handed_back(update).is_some()
            || (self.dialect.turn_task(update).is_none()
                && self.dialect.task(update).is_some_and(|(_, open)| !open))
        {
            self.owed_report = Some(Owed::Untold);
        }
        self.follow_subagent(update);
        if new_call || kind == Some("tool_call_update") {
            let (Some(session), Some(tool)) =
                (params["sessionId"].as_str(), update["toolCallId"].as_str())
            else {
                self.unreadable = true;
                return false;
            };
            let key = (session.to_owned(), tool.to_owned());
            let known = self.tools.get(&key).cloned().flatten();
            let name = self.dialect.tool_name(update).map(str::to_owned).or(known);
            let called = match self.replayed {
                Some((opened, wall)) => wall + self.since.saturating_duration_since(opened),
                None => Local::now() - self.since.elapsed(),
            };
            let input = &update["rawInput"];
            match name
                .as_deref()
                .and_then(|name| self.dialect.wake(name, input, called))
            {
                Some(Wake::Repeating) => self.repeating = true,
                Some(Wake::Once(after)) => {
                    self.wakes_at = self.wakes_at.max(self.since.checked_add(after));
                }
                None => {}
            }
            match wire::tool_open(new_call, update["status"].as_str()) {
                Some(true) => {
                    self.tools.insert(key, name);
                }
                Some(false) => {
                    if self.tools.remove(&key).is_some()
                        && !self.dialect.sent_by_subagent(update)
                        && let Some(owed) = &mut self.owed_report
                    {
                        *owed = Owed::Told;
                    }
                }
                None => {}
            }
        }
        setup
    }

    fn follow_subagent(&mut self, update: &Value) {
        if let Some(reported) = self.dialect.handed_back(update) {
            self.subagents.remove(reported);
        } else if let Some(worker) = update["_meta"]["claudeCode"]["parentToolUseId"].as_str()
            && let Some(seen) = self.subagents.get_mut(worker)
        {
            *seen = self.since;
        }
        if wire::launches_subagent(update)
            && let Some(worker) = update["toolCallId"].as_str()
        {
            self.subagents.insert(worker.to_owned(), self.since);
        }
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
                .keys()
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
            && self
                .writes
                .values()
                .all(|(setup, _)| allow_setup_debt && *setup)
    }

    fn background(&self, now: Instant) -> bool {
        !self.tasks.is_empty()
            || self
                .subagents
                .values()
                .any(|seen| now.saturating_duration_since(*seen) < LONG_IDLE)
    }

    fn resting(&self, now: Instant) -> bool {
        !self.background(now) && self.wakes_at.is_none_or(|wake| wake <= now)
    }

    fn expired_after(&self, now: Instant, limit: Duration) -> bool {
        let limit = if self.repeating { LONG_IDLE } else { limit };
        self.quiet() && self.resting(now) && now.saturating_duration_since(self.since) >= limit
    }
}

impl State {
    pub(super) fn retire_idle(
        &mut self,
        header: &Header,
        end: u64,
        now: Instant,
        limit: Duration,
    ) -> bool {
        let retiring = header == &self.header && self.progress.borrow().retiring;
        retiring
            || self
                .retire_if(self.idle.expired_after(now, limit) && self.can_retire_at(header, end))
    }

    pub(super) fn can_retire_quiet(&self, header: &Header, end: u64) -> bool {
        !self.idle.background(Instant::now()) && self.can_retire_at(header, end)
    }

    fn can_retire_at(&self, header: &Header, end: u64) -> bool {
        let progress = *self.progress.borrow();
        header == &self.header
            && end == progress.end
            && !progress.exited
            && !progress.retiring
            && !self.input_failed
            && self.idle.quiet()
    }

    pub(super) fn retire_quiet(&mut self, header: &Header, end: u64) -> bool {
        self.retire_if(self.can_retire_quiet(header, end))
    }

    fn retire_if(&self, ready: bool) -> bool {
        if ready {
            self.retire();
        }
        ready
    }
}

pub(in crate::services::agy_acp) fn background(
    relay: &Path,
    mut prefix: Prefix,
    end: u64,
) -> io::Result<bool> {
    if super::journal::exited(relay)? {
        return Ok(false);
    }
    let mut activity = Activity::new(Instant::now());
    while let Some(entry) = prefix.next_until(end)? {
        if matches!(entry.record, Record::Seal | Record::Exit { .. }) {
            return Ok(false);
        }
        activity.record(&entry.record, entry.span.start, Instant::now());
    }
    Ok(activity.background(Instant::now()))
}

pub fn sealed_quiet(prefix: Prefix, end: u64) -> io::Result<bool> {
    inactive(prefix, end, false, true, |_| {})
}

pub(in crate::services::agy_acp) fn at_rest(mut prefix: Prefix, end: u64) -> io::Result<bool> {
    let (opened, wall) = (Instant::now(), chrono::Utc::now().timestamp_millis());
    let after = |from: i64, to: i64| {
        opened + Duration::from_millis(u64::try_from(to - from).unwrap_or_default())
    };
    let (mut first, mut at) = (None, opened);
    let mut activity = Activity::new(opened);
    while let Some(entry) = prefix.next_until(end)? {
        if let Some(observed) = entry.observed_ms {
            let first = *first.get_or_insert(observed);
            activity.replayed =
                DateTime::from_timestamp_millis(first).map(|wall| (opened, wall.into()));
            at = after(first, observed);
        }
        activity.record(&entry.record, entry.span.start, at);
    }
    let now = first.map_or(opened, |first| after(first, wall));
    Ok(activity.quiet()
        && !activity.repeating
        && activity.owed_report.is_none()
        && activity.resting(now))
}

pub(in crate::services::agy_acp) fn ended(
    (relay, channel, agy): (&Path, u64, bool),
    mut prefix: Prefix,
    end: u64,
) -> io::Result<bool> {
    let (mut sealed, mut accepted) = (false, false);
    while let Some(entry) = prefix.next_until(end)? {
        sealed = matches!(entry.record, Record::Seal);
        accepted |= matches!(entry.record, Record::Accepted { .. });
    }
    if sealed && !agy {
        return Ok(true);
    }
    #[cfg(windows)]
    let _ = (channel, agy);
    #[cfg(windows)]
    if sealed || super::journal::exited(relay)? {
        return Ok(true);
    }
    #[cfg(unix)]
    match super::journal::open_private(&relay.with_file_name(super::CHILD)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        child => {
            let group: crate::services::process::tree::OwnedGroup =
                serde_json::from_reader(child?)?;
            if !sealed && !group.end()? {
                return Ok(false);
            }
            crate::services::process::tree::end_orphaned_tools(channel, agy.then_some(&group))?;
            return Ok(true);
        }
    }
    Ok(sealed || !accepted)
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

    impl Activity {
        fn expired(&self, now: Instant) -> bool {
            self.expired_after(
                now,
                crate::config::SessionIdleConfig::default().close_after(),
            )
        }
    }

    const MIN_IDLE: Duration = Duration::from_secs(30 * 60);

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
        assert!(!state.retire_idle(&foreign, end, now, MIN_IDLE));
        assert!(!state.retire_idle(&header, end - 1, now, MIN_IDLE));
        assert!(state.retire_idle(&header, end, now, MIN_IDLE));
        assert!(state.retire_idle(&header, end, now, MIN_IDLE));
        assert!(!state.retire_idle(&foreign, end, now, MIN_IDLE));
        assert!(state.attach(header, true).is_err());
        assert_eq!(state.log.end(), end);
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

    fn sent(key: &str, id: u64, method: &str, holds: bool) -> Record {
        let mut params = Dialect::Claude.declare(wire::initialize_params());
        params["sessionId"] = "s".into();
        if holds {
            params["clientCapabilities"]["_meta"]["jetbrains"]["air"]["capabilities"] =
                serde_json::json!(["asyncTasks"]);
        }
        let frame =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let action = Action {
            key: key.into(),
            cause: 0,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(id.into()),
            raw: serde_json::to_vec(&frame).unwrap(),
        };
        Record::Accepted { epoch: 1, action }
    }

    fn written(accepted_start: u64) -> Record {
        Record::WriteResult {
            accepted_start,
            complete: true,
            unsent: false,
        }
    }

    fn request(idle: &mut Activity, key: &str, id: u64, method: &str, now: Instant) {
        idle.record(&sent(key, id, method, false), id, now);
        idle.record(&written(id), id, now);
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
        for name in ["claude-agent-acp", "codex-acp", "antigravity"] {
            let idle = agent(name, now);
            assert!(!idle.expired(now + 29 * MINUTE), "{name}");
            assert!(idle.expired(now + 30 * MINUTE), "{name}");
            assert!(!idle.expired_after(now + 4 * MINUTE, 5 * MINUTE));
            assert!(idle.expired_after(now + 5 * MINUTE, 5 * MINUTE));
        }

        let mut idle = agent("claude-agent-acp", now);
        let task = |kind: &str, state: &str| {
            update(serde_json::json!({"sessionUpdate": kind, "asyncTaskId": "a", "state": state}))
        };
        idle.record(&task("async_task_spawned", "running"), 0, now);
        assert!(idle.quiet() && !idle.expired(now + 600 * MINUTE));
        assert!(!idle.expired_after(now + 600 * MINUTE, 5 * MINUTE));
        idle.record(&task("async_task_state_update", "completed"), 0, now);
        assert!(!idle.expired(now + 29 * MINUTE) && idle.expired(now + 30 * MINUTE));
    }

    #[test]
    fn a_live_subagent_keeps_its_connection_until_it_reports_or_is_stopped() {
        let launch = update(
            serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "worker",
            "status": "completed", "_meta": {"claudeCode": {"toolName": "Agent",
                "toolResponse": {"status": "async_launched", "isAsync": true}}}}),
        );
        let report = update(
            serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "report",
            "status": "completed", "_meta": {"claudeCode": {"toolName": "SubagentHandback",
                "parentToolUseId": "worker"}}}),
        );
        for stopped in [false, true] {
            let now = Instant::now();
            let mut idle = agent("claude-agent-acp", now);
            request(&mut idle, "foreground-prompt:a", 2, "session/prompt", now);
            idle.record(&launch, 0, now);
            let reply = |id: u64, reason: &str| {
                inbound(serde_json::json!({"jsonrpc": "2.0", "id": id,
                    "result": {"stopReason": reason}}))
            };
            idle.record(&reply(2, "end_turn"), 0, now);
            assert!(!idle.resting(now) && !idle.expired(now + 300 * MINUTE));
            if stopped {
                request(&mut idle, "foreground-prompt:b", 3, "session/prompt", now);
                idle.record(&reply(3, "cancelled"), 0, now);
            } else {
                idle.record(&report, 0, now);
            }
            assert!(idle.resting(now) && idle.expired(now + 30 * MINUTE));
        }
    }

    #[test]
    fn a_recorded_connection_rests_only_after_its_background_work_ends() {
        let call = |id: &str, meta: Value, input: Value| {
            update(
                serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": id,
                "status": "completed", "rawInput": input, "_meta": {"claudeCode": meta}}),
            )
        };
        let launch = || {
            let response = serde_json::json!({"status": "async_launched"});
            let meta = serde_json::json!({"toolName": "Agent", "toolResponse": response});
            call("worker", meta, Value::Null)
        };
        let wake = || {
            let meta = serde_json::json!({"toolName": "ScheduleWakeup"});
            call("wake", meta, serde_json::json!({"delaySeconds": 60}))
        };
        let once = || {
            let at = Local::now() - chrono::Duration::minutes(50);
            let cron = at.format("%-M %-H * * *").to_string();
            let meta = serde_json::json!({"toolName": "CronCreate"});
            let input = serde_json::json!({"cron": cron, "recurring": false});
            call("once", meta, input)
        };
        let over = || {
            update(serde_json::json!({"sessionUpdate": "usage_update",
                "cost": {"amount": 0.1, "currency": "USD"}}))
        };
        let task = |kind: &str, id: &str, state: &str| {
            update(serde_json::json!({"sessionUpdate": kind, "asyncTaskId": id, "state": state}))
        };
        let spawned = || task("async_task_spawned", "a", "running");
        let finished = || task("async_task_state_update", "a", "completed");
        let answer = "autonomous-turn-1";
        let answers = || task("async_task_spawned", answer, "running");
        let answered = || task("async_task_state_update", answer, "completed");
        let prompt = || sent("foreground-prompt:a", 2, "session/prompt", false);
        let ended = || {
            inbound(serde_json::json!({"jsonrpc": "2.0", "id": 2,
                "result": {"stopReason": "end_turn"}}))
        };
        let tool = |status: &str| {
            update(
                serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "t", "status": status}),
            )
        };
        let hour = 60 * 60 * 1000;
        for (case, age, holds, records, rests) in [
            ("nothing ran", 0, false, vec![], true),
            ("shell runs", 0, false, vec![spawned()], false),
            (
                "answered",
                0,
                false,
                vec![spawned(), finished(), answers(), answered(), over()],
                true,
            ),
            (
                "told in its turn",
                0,
                false,
                vec![
                    prompt(),
                    spawned(),
                    tool("pending"),
                    finished(),
                    tool("completed"),
                    ended(),
                ],
                true,
            ),
            (
                "not told yet",
                0,
                false,
                vec![
                    prompt(),
                    spawned(),
                    tool("pending"),
                    tool("completed"),
                    finished(),
                    ended(),
                ],
                false,
            ),
            ("worker runs", hour, false, vec![launch(), over()], false),
            (
                "worker is long gone",
                7 * hour,
                false,
                vec![launch(), over()],
                true,
            ),
            ("wakes soon", 0, false, vec![wake(), over()], false),
            ("woke long ago", hour, false, vec![wake(), over()], true),
            ("one cron fired", hour, false, vec![once(), over()], true),
            ("held turn runs", 0, true, vec![prompt(), launch()], false),
            (
                "held turn ended",
                0,
                true,
                vec![prompt(), launch(), ended()],
                true,
            ),
            (
                "outlives its turn",
                0,
                false,
                vec![prompt(), launch(), ended()],
                false,
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("relay");
            let header = Header::new(42, uuid::Uuid::new_v4(), "fixture".into());
            let mut journal = super::super::Journal::create(&dir, &header).unwrap();
            let named = serde_json::json!({"jsonrpc": "2.0", "id": 1,
                "result": {"agentInfo": {"name": "@agentclientprotocol/claude-agent-acp"}}});
            let opening = [sent("setup:1", 1, "initialize", holds), inbound(named)];
            let at = chrono::Utc::now().timestamp_millis() - age;
            for record in opening.iter().chain(&records) {
                let span = journal.append_at(record, Some(at)).unwrap();
                if matches!(record, Record::Accepted { .. }) {
                    journal.append_at(&written(span.start), Some(at)).unwrap();
                }
            }
            let prefix = Prefix::open(&dir, &header).unwrap();
            assert_eq!(at_rest(prefix, journal.end()).unwrap(), rests, "{case}");
        }
    }

    #[test]
    fn cron_session_outlives_the_thirty_minute_idle_limit() {
        use crate::services::agy_acp::relay::Relay;
        let now = Instant::now();
        let scheduled = |tool: &str, input: Value| {
            let mut idle = agent("claude-agent-acp", now);
            let named = |id: &str, tool: &str| {
                update(
                    serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": id,
                    "status": "pending", "rawInput": {},
                    "_meta": {"claudeCode": {"toolName": tool}}}),
                )
            };
            let patch = |mut patch: Value| {
                patch["sessionUpdate"] = "tool_call_update".into();
                update(patch)
            };
            for record in [
                named("t", tool),
                named("other", "Bash"),
                patch(serde_json::json!({"toolCallId": "other", "rawInput": {"command": "ls"}})),
                patch(serde_json::json!({"toolCallId": "t", "rawInput": input})),
                patch(serde_json::json!({"toolCallId": "other", "status": "completed"})),
                patch(serde_json::json!({"toolCallId": "t", "status": "completed"})),
            ] {
                idle.record(&record, 0, now);
            }
            idle
        };
        let cron = serde_json::json!({"cron": "0 9 * * *", "recurring": true});
        let mut idle = scheduled("CronCreate", cron.clone());
        assert!(!idle.expired(now + 359 * MINUTE) && idle.expired(now + 360 * MINUTE));
        assert!(!idle.expired_after(now + 5 * MINUTE, 5 * MINUTE));
        let late = serde_json::json!({"sessionUpdate": "tool_call_update", "toolCallId": "t",
            "rawInput": {"delaySeconds": 3000}});
        idle.record(&update(late), 0, now);
        assert!(idle.tools.is_empty() && idle.wakes_at.is_none());
        assert!(scheduled("Bash", cron.clone()).expired(now + 30 * MINUTE));

        let whole = serde_json::json!({"sessionUpdate": "tool_call", "toolCallId": "t",
            "status": "completed", "_meta": {"claudeCode": {"toolName": "CronCreate"}},
            "rawInput": cron});
        let mut idle = agent("claude-agent-acp", now);
        idle.record(&update(whole), 0, now);
        assert!(!idle.expired(now + 359 * MINUTE) && idle.expired(now + 360 * MINUTE));

        let mut agy = agent("antigravity", now);
        agy.repeating = true;
        assert!(!agy.expired(now + 359 * MINUTE) && agy.expired(now + 360 * MINUTE));

        let wakes = || scheduled("ScheduleWakeup", serde_json::json!({"delaySeconds": 3000}));
        assert!(
            !wakes().expired(now + 79 * MINUTE),
            "50 minutes and then 30 more"
        );
        assert!(wakes().expired(now + 81 * MINUTE));

        let root = tempfile::tempdir().unwrap();
        let header = Header::new(42, uuid::Uuid::new_v4(), "fixture".into());
        let relay = Relay::create(&root.path().join("relay"), header.clone()).unwrap();
        let mut state = relay.state.0.lock().unwrap();
        let end = state.log.end();
        for chosen in [idle, wakes()] {
            state.idle = chosen;
            assert!(!state.retire_idle(&header, end, now + MIN_IDLE, MIN_IDLE));
            assert!(
                state.can_retire_quiet(&header, end),
                "a person's move waits for a schedule"
            );
        }
        let task = serde_json::json!({"sessionUpdate": "async_task_spawned", "asyncTaskId": "a"});
        state.idle.record(&update(task), 0, now);
        assert!(!state.can_retire_quiet(&header, end));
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
            (("target".into(), "one".into()), None),
            (("foreign".into(), "two".into()), None),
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
            HashMap::from([(("foreign".into(), "two".into()), None)])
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
