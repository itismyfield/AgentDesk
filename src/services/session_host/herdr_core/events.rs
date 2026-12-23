//! Decodes `events.subscribe` lines of one terminal for the shared event stream.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::transport::{CoreSocket, Lines, READ_WAIT};
use crate::services::session_host::call_failure::found;
use crate::services::session_host::event_stream::{
    OscConnection, OscRawConnection, OscRawConnector,
};
use crate::services::session_host::model::{HostError, HostOscEvent, Osc7501Record, Osc7501State};

/// The core sends a heartbeat every 15 s; three missed ones are a dead connection.
const SILENCE: Duration = Duration::from_secs(45);

pub(super) struct Connector {
    pub(super) socket: CoreSocket,
    pub(super) terminal: String,
}

struct Connection {
    lines: Lines,
    turn: Option<u64>,
    heard: Instant,
}

pub(super) fn status_record(status: &Value, turn: Option<u64>) -> Option<Osc7501Record> {
    let state = Osc7501State::from_reported(status["state"].as_str()?)?;
    Some(Osc7501Record { state, turn })
}

impl OscRawConnector for Connector {
    fn connect(&mut self) -> Result<OscConnection, HostError> {
        let params = json!({"terminal": self.terminal});
        let opened = self.socket.open("events.subscribe", params, READ_WAIT);
        let Some((snapshot, lines)) = found(opened)? else {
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
            status_record(&record["status"], turn),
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
    /// A finished turn arrives as `status` and then as `turn`; only the first is an event.
    fn event(&mut self, params: &Value) -> Option<HostOscEvent> {
        let data = &params["data"];
        self.turn = data["turn"].as_u64().or(self.turn);
        match params["type"].as_str()? {
            "status" | "restarted" => {
                status_record(&data["status"], self.turn).map(HostOscEvent::Status7501)
            }
            "finished" => Some(HostOscEvent::Exited {
                exit_code: data["exit_code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok()),
            }),
            "removed" => Some(HostOscEvent::Exited { exit_code: None }),
            _ => None,
        }
    }
}
