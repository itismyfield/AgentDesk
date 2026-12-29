use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::transport::{CoreSocket, Lines, READ_WAIT, answered};
use crate::services::session_host::call_failure::found;
use crate::services::session_host::event_stream::{
    OscConnection, OscRawConnection, OscRawConnector,
};
use crate::services::session_host::model::{HostError, HostOscEvent, Osc7501Record};

const SILENCE: Duration = Duration::from_secs(45);

pub(super) fn status(record: &Value, turn: Option<u64>) -> Option<Osc7501Record> {
    let active: Vec<_> = record["records"]
        .as_object()
        .into_iter()
        .flat_map(|r| r.iter())
        .filter(|(_, r)| r["state"] == "blocked")
        .collect();
    let mut status = record["status"].clone();
    let mut source = None;
    let mut stamp = record["status_ms"].as_i64();
    let blocked = status["state"] == "blocked";
    if active.len() + usize::from(blocked) > 1 {
        status = json!({"state":"blocked","kind":"permission","msg":"multiple prompts"});
        stamp = None;
    } else if let Some(&(id, child)) = active.first().filter(|(_, r)| r["kind"] == "permission") {
        if child["id"]
            .as_str()
            .is_some_and(|k| !k.is_empty() && k != id)
        {
            return None;
        }
        source = Some(id.clone());
        status = child.clone();
        status["id"] = Value::Null;
        if id == "startup/trust" {
            stamp = stamp.or_else(|| record["created_ms"].as_i64());
        }
    }
    let mut seen = Osc7501Record::root(&status, turn)?;
    seen.status_id = source;
    seen.reported_at = stamp;
    Some(seen)
}

pub(super) struct Connector {
    pub(super) socket: CoreSocket,
    pub(super) terminal: String,
    pub(super) opening: Option<(Instant, Lines)>,
}

struct Connection {
    lines: Lines,
    turn: Option<u64>,
    heard: Instant,
}

impl OscRawConnector for Connector {
    fn connect(&mut self, deadline: Instant) -> Result<OscConnection, HostError> {
        const METHOD: &str = "events.subscribe";
        let (until, mut lines) = match self.opening.take() {
            Some(opening) => opening,
            None => {
                let params = json!({"terminal": self.terminal});
                let until = Instant::now() + READ_WAIT;
                (until, self.socket.ask(METHOD, params, until)?)
            }
        };
        let reply = lines.next(deadline.min(until));
        if reply == Err(HostError::Timeout) && deadline < until {
            self.opening = Some((until, lines));
            return Err(HostError::Timeout);
        }
        let Some(snapshot) = found(answered(METHOD, reply))? else {
            return Ok(OscConnection::Gone);
        };
        let record = &snapshot["terminals"][0];
        if record["state"] != "live" {
            return Ok(OscConnection::Gone);
        }
        let turn = record["turn"].as_u64();
        let connection = Connection {
            lines,
            turn,
            heard: Instant::now(),
        };
        Ok(OscConnection::Open(
            status(record, turn),
            Box::new(connection),
        ))
    }
}

impl OscRawConnection for Connection {
    fn next_raw(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError> {
        let silent = self.heard + SILENCE;
        let message = match self.lines.next(deadline.min(silent)) {
            Err(HostError::Timeout) if silent <= deadline => {
                return Err(HostError::Transport("core heartbeat lost".into()));
            }
            message => message?,
        };
        self.heard = Instant::now();
        match message["method"].as_str() {
            Some("event") => Ok(self.event(&message["params"])),
            Some("missed") => Err(HostError::Transport("core events missed".into())),
            _ => Ok(None),
        }
    }
}

impl Connection {
    fn event(&mut self, params: &Value) -> Option<HostOscEvent> {
        let data = &params["data"];
        if let Some(turn) = data["turn"].as_u64() {
            if self.turn.is_some_and(|current| turn < current) {
                return None;
            }
            self.turn = Some(turn);
        }
        match params["type"].as_str()? {
            "status" | "restarted" => status(data, self.turn).map(HostOscEvent::Status7501),
            "finished" => Some(HostOscEvent::Exited {
                exit_code: data["exit_code"].as_i64(),
            }),
            "removed" => Some(HostOscEvent::Exited { exit_code: None }),
            _ => None,
        }
    }
}
