use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::services::platform::binary_resolver::apply_runtime_path;
use crate::services::process::{configure_child_process_group, output_within};
use crate::services::session_host::autostart::spawn::server_env;
use crate::services::session_host::call_failure::CallFailure;
use crate::services::session_host::model::{HostError, HostRefusal};

pub(super) const READ_WAIT: Duration = Duration::from_secs(2);
const WAKE_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(super) struct CoreSocket {
    pub(super) at: PathBuf,
    pub(super) hc: fn(&Path) -> Option<PathBuf>,
}

pub(super) struct Lines {
    reader: BufReader<UnixStream>,
    partial: Vec<u8>,
}

fn refused(error: &Value) -> CallFailure {
    let kind = error["data"]["kind"].as_str().unwrap_or_default();
    let why = format!("{kind}: {}", error["message"].as_str().unwrap_or_default());
    let hint = error["data"]["hint"].as_str().unwrap_or_default();
    match kind {
        "unavailable"
            if why.contains("still starting") && hint.starts_with("nothing was typed") =>
        {
            CallFailure::Refused(HostRefusal::NotReady(why))
        }
        "not_found" | "finished" => CallFailure::Refused(HostRefusal::TargetMissing),
        "name_taken" | "invalid_params" | "invalid_template" | "spawn_failed" | "config"
        | "machine_unknown" | "unknown_method" | "blocked" => {
            CallFailure::Refused(HostRefusal::Precondition(why))
        }
        _ => CallFailure::Unknown(why),
    }
}

impl CoreSocket {
    fn connect(&self, deadline: Instant) -> std::io::Result<UnixStream> {
        let first = UnixStream::connect(&self.at);
        let asleep = first.as_ref().is_err_and(|error| {
            matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            )
        });
        if asleep && self.wake(deadline).is_some() {
            return UnixStream::connect(&self.at);
        }
        first
    }

    fn wake(&self, deadline: Instant) -> Option<()> {
        let hc = (self.hc)(&self.at)?;
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let mut command = Command::new(hc);
        command.arg("ls").env_clear().envs(server_env(&home));
        command.env("HC_SOCKET", &self.at);
        command.stdin(Stdio::null());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        apply_runtime_path(&mut command);
        configure_child_process_group(&mut command);
        let left = deadline.saturating_duration_since(Instant::now());
        let ran = command
            .spawn()
            .and_then(|child| output_within(child, left.min(WAKE_WAIT), "hc ls"));
        tracing::info!(socket = %self.at.display(), ?ran, "hc ls ran for a core that took no connection");
        ran.ok().map(drop)
    }

    pub(super) fn call(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<Value, CallFailure> {
        let deadline = Instant::now() + wait;
        let mut lines = self.ask(method, params, deadline)?;
        answered(method, lines.next(deadline))
    }

    pub(super) fn ask(
        &self,
        method: &str,
        params: Value,
        deadline: Instant,
    ) -> Result<Lines, CallFailure> {
        let not_sent = |error: std::io::Error| CallFailure::NotSent(error.to_string());
        let stream = self.connect(deadline).map_err(not_sent)?;
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let request = format!("{request}\n");
        let mut unsent = request.as_bytes();
        while !unsent.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            let written = stream
                .set_write_timeout(Some(left.max(Duration::from_nanos(1_000))))
                .and_then(|()| (&stream).write(unsent));
            match written {
                Ok(sent) if sent > 0 => unsent = &unsent[sent..],
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                stopped => return Err(CallFailure::Unknown(format!("{method}: {stopped:?}"))),
            }
        }
        Ok(Lines {
            reader: BufReader::new(stream),
            partial: Vec::new(),
        })
    }
}

pub(super) fn answered(
    method: &str,
    reply: Result<Value, HostError>,
) -> Result<Value, CallFailure> {
    let mut reply = reply.map_err(|error| CallFailure::Unknown(format!("{method}: {error:?}")))?;
    if let Some(error) = reply.get("error") {
        return Err(refused(error));
    }
    match reply.get_mut("result") {
        Some(result) if !result.is_null() => Ok(result.take()),
        _ => Err(CallFailure::Unknown(format!(
            "{method}: reply has no result"
        ))),
    }
}

impl Lines {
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
            let taken = match self.reader.fill_buf() {
                Ok([]) => return Err(HostError::Transport("core closed the connection".into())),
                Ok(read) => {
                    let end = read.iter().position(|byte| *byte == b'\n');
                    let taken = end.map_or(read.len(), |end| end + 1);
                    self.partial.extend_from_slice(&read[..taken]);
                    taken
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(transport(error)),
            };
            self.reader.consume(taken);
            if self.partial.ends_with(b"\n") {
                let line = std::mem::take(&mut self.partial);
                return serde_json::from_slice(&line)
                    .map_err(|error| HostError::Protocol(error.to_string()));
            }
        }
    }
}
