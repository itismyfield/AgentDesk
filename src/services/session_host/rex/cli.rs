//! One `rex` process per call. What a user typed and what an environment holds travel on stdin,
//! never in the arguments.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::services::process::output_within;
use crate::services::session_host::call_failure::CallFailure;
use crate::services::session_host::model::{HostRefusal, Osc7501Record, Osc7501State};

pub(super) const READ_WAIT: Duration = Duration::from_secs(5);
pub(super) const MUTATION_WAIT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(super) struct RexCli {
    pub binary: PathBuf,
    pub url: String,
}

/// The one terminal of a session; a handle is `<session>|<block>`.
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

fn failed(code: Option<i32>, stderr: &str) -> CallFailure {
    let why = stderr.trim().to_owned();
    let coded = |codes: &[&str]| {
        codes
            .iter()
            .any(|code| why.contains(&format!("code={code}")))
    };
    match code {
        Some(4) => CallFailure::NotSent(why),
        Some(3) if coded(&["not_found", "session_not_found"]) => {
            CallFailure::Refused(HostRefusal::TargetMissing)
        }
        Some(2 | 3) => CallFailure::Refused(HostRefusal::Precondition(why)),
        Some(1) if coded(&["bad_request", "conflict", "not_supported"]) => {
            CallFailure::Refused(HostRefusal::Precondition(why))
        }
        _ => CallFailure::Unknown(why),
    }
}

/// The program's own status; a task it reports under another `id` is not the turn.
pub(super) fn root_status(entry: &Value) -> Option<Osc7501Record> {
    if entry["id"].as_str().is_some_and(|id| !id.is_empty()) {
        return None;
    }
    let state = entry["record"]["state"].as_str();
    let state = Osc7501State::from_reported(state.or(entry["state"].as_str())?)?;
    Some(Osc7501Record { state, turn: None })
}

impl RexCli {
    pub(super) fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(["-S", &self.url, "--autostart=false"])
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

    /// A read of the terminal itself.
    pub(super) fn terminal(
        &self,
        target: Terminal<'_>,
        method: &str,
    ) -> Result<Value, CallFailure> {
        let input = json!({"session_id": target.session, "block_id": target.block, "args": {}});
        let method = format!("com.superlogical.terminal.{method}");
        self.api(&method, &input, READ_WAIT)
    }

    pub(super) fn status(
        &self,
        target: Terminal<'_>,
    ) -> Result<Option<Osc7501Record>, CallFailure> {
        let reply = self.terminal(target, "program_status")?;
        let records = reply["records"].as_array();
        Ok(records.into_iter().flatten().find_map(root_status))
    }
}
