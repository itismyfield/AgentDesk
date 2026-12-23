//! One JSON message per line on the core's socket; every call dials its own connection.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::services::session_host::call_failure::CallFailure;
use crate::services::session_host::model::{HostError, HostRefusal};

pub(super) const READ_WAIT: Duration = Duration::from_secs(2);
const WRITE_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(super) struct CoreSocket(pub PathBuf);

pub(super) struct Lines {
    reader: BufReader<UnixStream>,
    partial: Vec<u8>,
}

fn refused(error: &Value) -> CallFailure {
    let kind = error["data"]["kind"].as_str().unwrap_or_default();
    let why = format!("{kind}: {}", error["message"].as_str().unwrap_or_default());
    match kind {
        "not_found" | "finished" => CallFailure::Refused(HostRefusal::TargetMissing),
        "name_taken" | "invalid_params" | "invalid_template" | "spawn_failed" | "config"
        | "machine_unknown" | "unknown_method" | "blocked" => {
            CallFailure::Refused(HostRefusal::Precondition(why))
        }
        _ => CallFailure::Unknown(why),
    }
}

impl CoreSocket {
    pub(super) fn call(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<Value, CallFailure> {
        self.open(method, params, wait).map(|(result, _)| result)
    }

    /// The call's result and the connection it came on, for a method that keeps notifying.
    pub(super) fn open(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<(Value, Lines), CallFailure> {
        let not_sent = |error: std::io::Error| CallFailure::NotSent(error.to_string());
        let stream = UnixStream::connect(&self.0).map_err(not_sent)?;
        stream
            .set_write_timeout(Some(WRITE_WAIT))
            .map_err(not_sent)?;
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        (&stream)
            .write_all(format!("{request}\n").as_bytes())
            .map_err(|error| CallFailure::Unknown(error.to_string()))?;
        let mut lines = Lines {
            reader: BufReader::new(stream),
            partial: Vec::new(),
        };
        let mut reply = lines
            .next(Instant::now() + wait)
            .map_err(|error| CallFailure::Unknown(format!("{method}: {error:?}")))?;
        if let Some(error) = reply.get("error") {
            return Err(refused(error));
        }
        match reply.get_mut("result") {
            Some(result) if !result.is_null() => Ok((result.take(), lines)),
            _ => Err(CallFailure::Unknown(format!(
                "{method}: reply has no result"
            ))),
        }
    }
}

impl Lines {
    /// The next message; one cut by `deadline` is kept for the following read.
    pub(super) fn next(&mut self, deadline: Instant) -> Result<Value, HostError> {
        let transport = |error: std::io::Error| HostError::Transport(error.to_string());
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(HostError::Timeout);
            }
            self.reader
                .get_ref()
                .set_read_timeout(Some(left))
                .map_err(transport)?;
            match self.reader.read_until(b'\n', &mut self.partial) {
                Ok(_) if self.partial.ends_with(b"\n") => {
                    let line = std::mem::take(&mut self.partial);
                    return serde_json::from_slice(&line)
                        .map_err(|error| HostError::Protocol(error.to_string()));
                }
                Ok(_) => return Err(HostError::Transport("core closed the connection".into())),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(transport(error)),
            }
        }
    }
}
