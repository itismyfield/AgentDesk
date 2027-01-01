use std::collections::HashMap;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use parking_lot::Mutex;
use serde_json::{Value, json};
use tungstenite::{ClientRequestBuilder, Message, WebSocket};

use super::cli::{READ_WAIT, RexCli, Terminal, root_status};
use crate::services::session_host::event_stream::{
    OscConnection, OscRawConnection, OscRawConnector,
};
use crate::services::session_host::model::{HostError, HostOscEvent, Osc7501Record};
use crate::services::session_host::peer_read::limit_read_while_peer_open;

pub(super) struct Connector {
    pub(super) cli: RexCli,
    pub(super) handle: String,
}

struct Connection {
    wire: WebSocket<TimedSocket>,
    endpoint: (u64, u64),
    session: String,
    block: String,
    status: Option<Option<Osc7501Record>>,
    observed: Option<(Instant, Value)>,
}

type Reading = Result<Option<(Value, Option<Osc7501Record>)>, HostError>;
type Slot = Arc<Mutex<Option<Connection>>>;
type Pool = HashMap<(PathBuf, String), (Instant, Slot)>;

fn transport<T>(_: T) -> HostError {
    HostError::Transport("rex control disconnected".into())
}

struct TimedSocket {
    stream: UnixStream,
    deadline: Instant,
}

impl TimedSocket {
    fn left(&self) -> io::Result<std::time::Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| ErrorKind::TimedOut.into())
    }
}

impl Read for TimedSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        limit_read_while_peer_open(&self.stream, self.left()?)?;
        self.stream.read(buf)
    }
}

impl Write for TimedSocket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.left()?))?;
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn endpoint(path: &Path) -> Result<(u64, u64), HostError> {
    let info = path.metadata().map_err(transport)?;
    Ok((info.dev(), info.ino()))
}

impl RexCli {
    pub(super) fn query(&self, handle: &str, method: &str, tick: Option<Instant>) -> Reading {
        static POOL: LazyLock<Mutex<Pool>> = LazyLock::new(Default::default);
        let now = Instant::now();
        let deadline = now + READ_WAIT;
        let slot = {
            let mut pool = POOL.lock();
            pool.retain(|_, (at, slot)| {
                now.duration_since(*at) < std::time::Duration::from_secs(60)
                    || Arc::strong_count(slot) > 1
            });
            let (at, slot) = pool
                .entry((self.socket.clone(), handle.to_owned()))
                .or_insert_with(|| (now, Slot::default()));
            *at = now;
            slot.clone()
        };
        let mut held = slot.try_lock_until(deadline).ok_or(HostError::Timeout)?;
        let previous = held.take();
        let mut read = |mut conn: Connection| -> Reading {
            let reply = conn.read_query(handle, method, tick, deadline)?;
            if reply.is_some() {
                *held = Some(conn);
            }
            Ok(reply)
        };
        if let Some(conn) = previous
            && conn.endpoint == endpoint(&self.socket)?
        {
            match read(conn) {
                Err(HostError::Transport(_)) => {}
                answer => return answer,
            }
        }
        let Some(conn) = Connection::open(&self.socket, handle, deadline)? else {
            return Ok(None);
        };
        read(conn)
    }
}

impl Connection {
    fn open(path: &Path, handle: &str, deadline: Instant) -> Result<Option<Self>, HostError> {
        let endpoint = endpoint(path)?;
        let socket = TimedSocket {
            stream: UnixStream::connect(path).map_err(transport)?,
            deadline,
        };
        let request = ClientRequestBuilder::new("ws://rex/api/control".parse().unwrap())
            .with_sub_protocol("rex.control.v1");
        let (wire, _) = tungstenite::client(request, socket).map_err(transport)?;
        let (session, block) = handle.split_once('|').unwrap_or((handle, ""));
        let mut conn = Self {
            wire,
            endpoint,
            session: session.into(),
            block: block.into(),
            status: None,
            observed: None,
        };
        conn.send(
            json!({"type":"hello","client":{"kind":"cli","name":"agentdesk"},"api_revision":31}),
        )?;
        let welcome = conn.receive(deadline)?;
        if welcome["type"] != "welcome" || welcome["protocol"] != "rex.control.v1" {
            return Err(HostError::Protocol("rex welcome".into()));
        }
        if !session.is_empty()
            && conn
                .call("session.attach", json!({"session_id":session}), deadline)?
                .is_none()
        {
            return Ok(None);
        }
        Ok(Some(conn))
    }

    fn send(&mut self, body: Value) -> Result<(), HostError> {
        self.wire
            .send(Message::text(body.to_string()))
            .map_err(transport)
    }

    fn receive(&mut self, deadline: Instant) -> Result<Value, HostError> {
        loop {
            if Instant::now() >= deadline {
                return Err(HostError::Timeout);
            }
            self.wire.get_mut().deadline = deadline;
            match self.wire.read() {
                Ok(Message::Text(frame)) => {
                    return serde_json::from_str(&frame)
                        .map_err(|_| HostError::Protocol("invalid rex frame".into()));
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    return Err(HostError::Timeout);
                }
                _ => return Err(transport("closed")),
            }
        }
    }

    fn request(&mut self, method: &str, payload: Value) -> Result<(), HostError> {
        self.send(json!({"type":"request","id":method,"method":method,"payload":payload}))
    }

    fn call(
        &mut self,
        method: &str,
        payload: Value,
        deadline: Instant,
    ) -> Result<Option<Value>, HostError> {
        self.wire.get_mut().deadline = deadline;
        self.request(method, payload)?;
        loop {
            let frame = self.receive(deadline)?;
            if frame["type"] != "event" {
                return response(frame, method);
            }
            if matches!(
                self.event(&frame["payload"]),
                Some(HostOscEvent::Exited { .. })
            ) {
                return Ok(None);
            }
        }
    }

    fn read_query(
        &mut self,
        handle: &str,
        method: &str,
        tick: Option<Instant>,
        deadline: Instant,
    ) -> Reading {
        if let Some((at, sample)) = &self.observed
            && Some(*at) == tick
        {
            return Ok(Some((sample.clone(), self.status.clone().flatten())));
        }
        let input = if method == "session.list" {
            json!({})
        } else if method.starts_with("session.") {
            json!({"session_id":handle})
        } else {
            terminal(handle)?
        };
        let Some(reply) = self.call(method, input.clone(), deadline)? else {
            return Ok(None);
        };
        if method == STATUS {
            self.status = Some(status(&reply)?);
        } else if tick.is_some() && self.status.is_none() {
            let Some(initial) = self.call(STATUS, input, deadline)? else {
                return Ok(None);
            };
            self.status = Some(status(&initial)?);
        }
        self.observed = tick.map(|at| (at, reply.clone()));
        Ok(Some((reply, self.status.clone().flatten())))
    }

    fn event(&mut self, message: &Value) -> Option<HostOscEvent> {
        if message["payload"]["session_id"] != self.session {
            return None;
        }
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
            "program_status_changed"
                if matches!(data["id"].as_str(), None | Some("" | "startup/trust")) =>
            {
                let next = root_status(data);
                self.status = next.clone().map(Some);
                next.map(HostOscEvent::Status7501)
            }
            "child_exited" => Some(HostOscEvent::Exited {
                exit_code: data["exit_code"].as_i64(),
            }),
            _ => None,
        }
    }
}

pub(super) const STATUS: &str = "com.superlogical.terminal.program_status";

fn terminal(handle: &str) -> Result<Value, HostError> {
    let target = Terminal::of(handle)?;
    Ok(json!({"session_id":target.session,"block_id":target.block,"args":{}}))
}

fn response(mut frame: Value, method: &str) -> Result<Option<Value>, HostError> {
    if frame["type"] == "response" && frame["id"] == method {
        let error = &frame["error"];
        if error.is_null() && frame["payload"].is_object() {
            return Ok(Some(frame["payload"].take()));
        }
        if error["status"] == 404
            && matches!(
                error["code"].as_str(),
                Some("not_found" | "session_not_found")
            )
        {
            return Ok(None);
        }
    }
    Err(HostError::Protocol(format!("rex {method} failed")))
}

fn status(reply: &Value) -> Result<Option<Osc7501Record>, HostError> {
    let records = reply["records"]
        .as_array()
        .ok_or_else(|| HostError::Protocol("rex status missing".into()))?;
    let blocked = records
        .iter()
        .filter(|r| r.get("record").unwrap_or(r)["state"] == "blocked")
        .count();
    let mut status = records.iter().filter_map(root_status).max_by_key(|r| {
        (
            r.state == crate::services::session_host::model::Osc7501State::Blocked,
            r.status_id.is_none(),
        )
    });
    if blocked > 1
        && let Some(r) = status.as_mut()
    {
        r.reported_at = None;
    }
    Ok(status)
}

impl OscRawConnector for Connector {
    fn connect(&mut self, deadline: Instant) -> Result<OscConnection, HostError> {
        let Some(mut conn) = Connection::open(&self.cli.socket, &self.handle, deadline)? else {
            return Ok(OscConnection::Gone);
        };
        conn.request(STATUS, terminal(&self.handle)?)?;
        Ok(OscConnection::Open(None, Box::new(conn)))
    }
}

impl OscRawConnection for Connection {
    fn next_raw(&mut self, deadline: Instant) -> Result<Option<HostOscEvent>, HostError> {
        let frame = self.receive(deadline)?;
        if frame["type"] == "event" {
            return Ok(self.event(&frame["payload"]));
        }
        let reply = response(frame, STATUS)?;
        if self.status.is_some() && reply.is_some() {
            return Ok(None);
        }
        Ok(match reply {
            Some(reply) => status(&reply)?.map(HostOscEvent::Status7501),
            None => Some(HostOscEvent::Exited { exit_code: None }),
        })
    }
}
