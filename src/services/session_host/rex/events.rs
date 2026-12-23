//! Decodes `rex events --json` lines of one session for the shared event stream.

use std::io::{BufRead, BufReader};
use std::process::Child;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Instant;

use serde_json::Value;

use super::cli::{RexCli, Terminal, root_status};
use crate::services::session_host::call_failure::found;
use crate::services::session_host::event_stream::{
    OscConnection, OscRawConnection, OscRawConnector,
};
use crate::services::session_host::model::{HostError, HostOscEvent, Osc7501Record};

#[derive(Clone)]
pub(super) struct Connector {
    pub(super) cli: RexCli,
    pub(super) handle: String,
}

struct Connection {
    child: Child,
    lines: Receiver<String>,
    source: Connector,
    settled: bool,
}

impl Connector {
    fn status(&self) -> Result<Option<Option<Osc7501Record>>, HostError> {
        found(Terminal::of(&self.handle).and_then(|target| self.cli.status(target)))
    }
}

impl OscRawConnector for Connector {
    fn connect(&mut self) -> Result<OscConnection, HostError> {
        let session = Terminal::of(&self.handle)?.session;
        let mut child = self
            .cli
            .command(&["events", "-s", session, "--json"])
            .spawn()
            .map_err(|error| HostError::Transport(format!("rex events: {error}")))?;
        let stdout = child.stdout.take();
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            let lines = stdout
                .into_iter()
                .flat_map(|out| BufReader::new(out).lines());
            for line in lines.map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let connection = Connection {
            child,
            lines,
            source: self.clone(),
            settled: false,
        };
        Ok(match self.status()? {
            Some(status) => OscConnection::Open(status, Box::new(connection)),
            None => OscConnection::Gone,
        })
    }
}

impl OscRawConnection for Connection {
    /// `rex events` does not say when it began, so the first quiet wait reads the status again.
    fn next_raw(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError> {
        let left = deadline.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(left) {
            Ok(line) => Ok(self.event(&line)),
            Err(RecvTimeoutError::Disconnected) => {
                Err(HostError::Transport("rex events ended".into()))
            }
            Err(RecvTimeoutError::Timeout) if self.settled => Err(HostError::Timeout),
            Err(RecvTimeoutError::Timeout) => {
                self.settled = true;
                Ok(match self.source.status()? {
                    Some(status) => status.map(HostOscEvent::Status7501),
                    None => Some(HostOscEvent::Exited { exit_code: None }),
                })
            }
        }
    }
}

impl Connection {
    fn event(&self, line: &str) -> Option<HostOscEvent> {
        let message: Value = serde_json::from_str(line).ok()?;
        if message["type"] == "session_destroyed" {
            return Some(HostOscEvent::Exited { exit_code: None });
        }
        let event = &message["payload"]["event"];
        let payload = &event["payload"];
        let block = Terminal::of(&self.source.handle).ok()?.block;
        if payload["block_id"].as_str()? != block {
            return None;
        }
        if event["type"] == "block_closed" {
            return Some(HostOscEvent::Exited { exit_code: None });
        }
        let data = &payload["payload"];
        match payload["name"].as_str()? {
            "program_status_changed" => root_status(data).map(HostOscEvent::Status7501),
            "child_exited" => Some(HostOscEvent::Exited {
                exit_code: data["exit_code"]
                    .as_i64()
                    .and_then(|code| i32::try_from(code).ok()),
            }),
            _ => None,
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
