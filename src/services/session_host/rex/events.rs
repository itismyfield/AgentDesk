use std::io::{BufRead, BufReader};
use std::process::Child;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::cli::{RexCli, Terminal, root_status};
use crate::services::session_host::call_failure::found;
use crate::services::session_host::event_stream::{
    OscConnection, OscRawConnection, OscRawConnector,
};
use crate::services::session_host::model::{HostError, HostOscEvent, Osc7501Record};

const STATUS_READS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(100),
    Duration::from_secs(1),
];

pub(super) struct Connector {
    pub(super) cli: RexCli,
    pub(super) handle: String,
    pub(super) opening: Option<Box<Connection>>,
}

type Status = Option<Option<Osc7501Record>>;

enum Heard {
    Line(String),
    Status(Result<Status, HostError>),
}

pub(super) struct Connection {
    child: Child,
    heard: Receiver<Heard>,
    early: Option<String>,
    block: String,
    follows: bool,
}

impl Connector {
    fn open(&self) -> Result<Connection, HostError> {
        let target = Terminal::of(&self.handle)?;
        let mut child = self
            .cli
            .command(&["events", "-s", target.session, "--json"])
            .spawn()
            .map_err(|error| HostError::Transport(format!("rex events: {error}")))?;
        let stdout = child.stdout.take();
        let (sender, heard) = channel();
        let (cli, handle, read) = (self.cli.clone(), self.handle.clone(), sender.clone());
        std::thread::spawn(move || {
            for pause in STATUS_READS {
                std::thread::sleep(pause);
                let status = Terminal::of(&handle).and_then(|target| cli.status(target));
                if read.send(Heard::Status(found(status))).is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            let lines = stdout
                .into_iter()
                .flat_map(|out| BufReader::new(out).lines());
            for line in lines.map_while(Result::ok) {
                if sender.send(Heard::Line(line)).is_err() {
                    break;
                }
            }
        });
        Ok(Connection {
            child,
            heard,
            early: None,
            block: target.block.to_owned(),
            follows: false,
        })
    }
}

impl OscRawConnector for Connector {
    fn connect(&mut self, deadline: Instant) -> Result<OscConnection, HostError> {
        let mut connection = match self.opening.take() {
            Some(opening) => opening,
            None => Box::new(self.open()?),
        };
        loop {
            match connection.next(deadline) {
                Ok(Heard::Line(line)) => {
                    if connection.event(&line).is_some() {
                        connection.early = Some(line);
                        return Ok(OscConnection::Open(None, connection));
                    }
                }
                Ok(Heard::Status(status)) => {
                    return Ok(match status? {
                        Some(status) => OscConnection::Open(status, connection),
                        None => OscConnection::Gone,
                    });
                }
                Err(HostError::Timeout) => {
                    self.opening = Some(connection);
                    return Err(HostError::Timeout);
                }
                Err(ended) => return Err(ended),
            }
        }
    }
}

impl OscRawConnection for Connection {
    fn next_raw(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError> {
        match self.next(deadline)? {
            Heard::Line(line) => {
                let event = self.event(&line);
                self.follows |= event.is_some();
                Ok(event)
            }
            Heard::Status(_) if self.follows => Ok(None),
            Heard::Status(status) => Ok(match status? {
                Some(status) => status.map(HostOscEvent::Status7501),
                None => Some(HostOscEvent::Exited { exit_code: None }),
            }),
        }
    }
}

impl Connection {
    fn next(&mut self, deadline: Instant) -> Result<Heard, HostError> {
        if let Some(line) = self.early.take() {
            return Ok(Heard::Line(line));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        self.heard.recv_timeout(left).map_err(|error| match error {
            RecvTimeoutError::Timeout => HostError::Timeout,
            RecvTimeoutError::Disconnected => HostError::Transport("rex events ended".into()),
        })
    }

    fn event(&self, line: &str) -> Option<HostOscEvent> {
        let message: Value = serde_json::from_str(line).ok()?;
        if message["type"] == "session_destroyed" {
            return Some(HostOscEvent::Exited { exit_code: None });
        }
        let event = &message["payload"]["event"];
        let payload = &event["payload"];
        if payload["block_id"].as_str()? != self.block {
            return None;
        }
        if event["type"] == "block_closed" {
            return Some(HostOscEvent::Exited { exit_code: None });
        }
        let data = &payload["payload"];
        match payload["name"].as_str()? {
            "program_status_changed" => root_status(data).map(HostOscEvent::Status7501),
            "child_exited" => Some(HostOscEvent::Exited {
                exit_code: data["exit_code"].as_i64(),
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
