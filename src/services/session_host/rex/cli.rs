use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use crate::services::process::output_within;
use crate::services::session_host::call_failure::CallFailure;
use crate::services::session_host::model::{HostRefusal, Osc7501Record};

pub(super) const READ_WAIT: Duration = Duration::from_secs(5);
pub(super) use crate::services::session_host::host_action_gate::CORE_MUTATION_WAIT as MUTATION_WAIT;

#[derive(Clone)]
pub(super) struct RexCli {
    pub binary: PathBuf,
    pub socket: PathBuf,
}

#[derive(Clone, Copy)]
pub(super) struct Terminal<'a> {
    pub session: &'a str,
    pub block: &'a str,
}

impl<'a> Terminal<'a> {
    pub(super) fn of(handle: &'a str) -> Result<Self, CallFailure> {
        let (session, block) = handle
            .split_once('|')
            .ok_or_else(|| CallFailure::NotSent(format!("{handle} is not a rex handle")))?;
        Ok(Self { session, block })
    }
}

fn failed(exit: Option<i32>, stderr: &str) -> CallFailure {
    let why = stderr.trim().to_owned();
    let code = stderr
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '(' | ')'))
        .find_map(|word| word.strip_prefix("code="));
    match (exit, code) {
        (Some(4), _) => CallFailure::NotSent(why),
        (Some(3), Some("not_found" | "session_not_found")) => {
            CallFailure::Refused(HostRefusal::TargetMissing)
        }
        (Some(2 | 3), _) | (Some(1), Some("bad_request" | "conflict" | "not_supported")) => {
            CallFailure::Refused(HostRefusal::Precondition(why))
        }
        _ => CallFailure::Unknown(why),
    }
}

pub(super) fn root_status(entry: &Value) -> Option<Osc7501Record> {
    let record = entry.get("record").unwrap_or(entry);
    let mut trust;
    let id = entry["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| record["id"].as_str());
    let record = match id {
        None | Some("") => record,
        Some("startup/trust")
            if record["id"]
                .as_str()
                .is_none_or(|k| k.is_empty() || k == "startup/trust")
                && (record["kind"] == "permission" && record["state"] == "blocked"
                    || matches!(record["state"].as_str(), Some("done" | "idle"))) =>
        {
            trust = record.clone();
            trust["id"] = Value::Null;
            &trust
        }
        _ => return None,
    };
    let mut seen = Osc7501Record::root(record, None)?;
    let at = chrono::DateTime::parse_from_rfc3339(record["updated_at"].as_str().unwrap_or(""));
    seen.status_id = id.filter(|s| !s.is_empty()).map(str::to_owned);
    seen.rex_micros = at.as_ref().ok().map(|at| at.timestamp_micros());
    seen.reported_at = at.ok().map(|at| at.timestamp_millis());
    Some(seen)
}

impl RexCli {
    pub(super) fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.binary);
        let url = format!("unix://{}", self.socket.display());
        command
            .args(["-S", &url, "--autostart=false"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    pub(super) fn run(
        &self,
        args: &[&str],
        input: Option<&Value>,
        wait: Duration,
    ) -> Result<Vec<u8>, CallFailure> {
        let mut child = self
            .command(args)
            .stdin(input.map_or_else(Stdio::null, |_| Stdio::piped()))
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| CallFailure::NotSent(format!("rex: {error}")))?;
        if let Some((mut stdin, input)) = child.stdin.take().zip(input) {
            let input = input.to_string();
            std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        }
        let output = output_within(child, wait, "rex")
            .map_err(|error| CallFailure::Unknown(error.to_string()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(failed(output.status.code(), &stderr));
        }
        Ok(output.stdout)
    }

    pub(super) fn api(
        &self,
        method: &str,
        input: &Value,
        wait: Duration,
    ) -> Result<Value, CallFailure> {
        let reply = self.run(&["api", "call", method, "-"], Some(input), wait)?;
        if reply.trim_ascii().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&reply)
            .map_err(|error| CallFailure::Unknown(format!("rex {method}: {error}")))
    }
}
