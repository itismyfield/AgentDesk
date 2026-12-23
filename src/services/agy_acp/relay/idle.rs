use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use std::{fs, io, path::Path};

use serde_json::Value;

use super::{Action, Direction, Header, Prefix, Record, State};

const MIN_IDLE: Duration = Duration::from_secs(6 * 60 * 60);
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

pub(super) struct Activity {
    since: Instant,
    outgoing: HashMap<String, Outgoing>,
    incoming: HashSet<String>,
    writes: HashMap<u64, bool>,
    setup_write_failed: bool,
    tools: HashSet<(String, String)>,
    setup: Option<SetupDeadline>,
    prompt_admitted: bool,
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
            setup: None,
            prompt_admitted: false,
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
            Record::Intent { .. } => self.since = now,
            Record::Accepted { action, epoch } => {
                self.since = now;
                if action.key.starts_with("foreground-prompt:") {
                    self.prompt_admitted = true;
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
                self.writes.insert(start, setup);
            }
            Record::Inbound { raw, .. } => {
                self.since = now;
                self.rpc(raw, false, None);
                if self.prompt_admitted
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
            } => {
                self.since = now;
                match self.writes.remove(accepted_start) {
                    None => self.unreadable = true,
                    Some(true) => self.setup_write_failed |= !complete,
                    Some(false) => self.unreadable |= !complete,
                }
            }
            Record::Barrier { .. } | Record::Exit { .. } | Record::Seal | Record::Header { .. } => {
            }
        }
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
        let setup =
            !self.has_open_prompt() && action.is_some_and(|action| recorded_setup(action, &frame));
        if let Some(id) = frame.get("id") {
            let key = match (id.as_u64(), id.as_str()) {
                (Some(number), None) => number.to_string(),
                (None, Some(text)) => format!("s:{text}"),
                _ => {
                    self.unreadable = true;
                    return false;
                }
            };
            let request = frame["method"].is_string();
            if outgoing && frame["method"] == "session/prompt" {
                self.prompt_admitted = true;
                self.setup = None;
            }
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
                    self.unreadable |= self.outgoing.insert(key, kind).is_some();
                }
                (false, true) => self.unreadable |= !self.incoming.insert(key),
                (true, false) => {
                    self.incoming.remove(&key);
                }
                (false, false) => {
                    if let Some(Outgoing::Prompt(session)) = self.outgoing.remove(&key)
                        && !self.outgoing.values().any(
                            |kind| matches!(kind, Outgoing::Prompt(owner) if owner == &session),
                        )
                    {
                        self.tools.retain(|(owner, _)| owner != &session);
                    }
                }
            }
        }
        if !outgoing && frame["method"] == "session/update" {
            let params = &frame["params"];
            let update = &params["update"];
            if matches!(
                update["sessionUpdate"].as_str(),
                Some("tool_call" | "tool_call_update")
            ) {
                let (Some(session), Some(tool)) =
                    (params["sessionId"].as_str(), update["toolCallId"].as_str())
                else {
                    self.unreadable = true;
                    return false;
                };
                let key = (session.to_owned(), tool.to_owned());
                match update["status"].as_str() {
                    Some("completed" | "failed" | "cancelled" | "canceled") => {
                        self.tools.remove(&key);
                    }
                    status
                        if update["sessionUpdate"] == "tool_call"
                            || matches!(status, Some("pending" | "in_progress")) =>
                    {
                        self.tools.insert(key);
                    }
                    _ => {}
                }
            }
        }
        setup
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

    pub(super) fn quiet(&self) -> bool {
        self.quiet_with_setup_debt(false)
    }

    fn quiet_with_setup_debt(&self, allow_setup_debt: bool) -> bool {
        !self.unreadable
            && self.incoming.is_empty()
            && self.tools.is_empty()
            && if allow_setup_debt {
                self.outgoing
                    .values()
                    .all(|kind| matches!(kind, Outgoing::Setup))
                    && self.writes.values().all(|setup| *setup)
            } else {
                !self.setup_write_failed && self.outgoing.is_empty() && self.writes.is_empty()
            }
    }

    fn expired(&self, now: Instant) -> bool {
        self.quiet() && now.saturating_duration_since(self.since) >= MIN_IDLE
    }
}

impl State {
    pub(super) fn retire_idle(&mut self, header: &Header, end: u64, now: Instant) -> bool {
        self.idle.expired(now) && self.retire_quiet(header, end)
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

pub(in crate::services::agy_acp) fn sealed_quiet(
    prefix: Prefix,
    end: u64,
) -> std::io::Result<bool> {
    inactive(prefix, end, false, true)
}

pub(super) fn sealed_unadmitted(prefix: Prefix, end: u64) -> std::io::Result<bool> {
    inactive(prefix, end, true, true)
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

pub(super) fn unadmitted(prefix: Prefix, end: u64) -> std::io::Result<bool> {
    inactive(prefix, end, true, false)
}

fn inactive(
    mut prefix: Prefix,
    end: u64,
    require_no_prompt: bool,
    require_seal: bool,
) -> std::io::Result<bool> {
    let first = prefix.position();
    let mut never_started = false;
    let mut exited = false;
    let mut activity = Activity::new(Instant::now());
    while let Some(entry) = prefix.next_until(end)? {
        match &entry.record {
            Record::Seal => {
                return Ok((!require_seal
                    || never_started
                    || exited
                        && activity.quiet_with_setup_debt(
                            !activity.prompt_admitted || activity.setup.is_some(),
                        ))
                    && !(require_no_prompt && (activity.prompt_admitted || activity.unreadable))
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
        && !activity.prompt_admitted
        && !activity.unreadable
        && prefix.durable_end()? == end)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(!state.retire_idle(&header, end, now));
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
            },
            10,
            now,
        );
        let tool = |status| {
            Record::Inbound {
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
            let root = tempfile::tempdir_in("/tmp").unwrap();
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
                    })
                    .unwrap();
            }
            if unknown {
                state
                    .append(Record::WriteResult {
                        accepted_start: setup.start - 1,
                        complete: false,
                    })
                    .unwrap();
            }
            if prompt {
                state
                    .append(Record::Inbound {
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
                    })
                    .unwrap();
                state
                    .append(Record::Inbound {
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
