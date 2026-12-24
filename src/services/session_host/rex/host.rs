use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::cli::{MUTATION_WAIT, READ_WAIT, RexCli, Terminal};
use super::events::Connector;
use crate::services::session_host::call_failure::{CallFailure, found};
use crate::services::session_host::event_stream::ReconnectingOscStream;
use crate::services::session_host::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostPresence, HostRefusal, HostResumeObservation, HostSessionRef,
    HostStatusObservation, InterruptOutcome, Osc7577ResumeRecord, SubmitAck, TerminateOutcome,
    TerminateRequest,
};
use crate::services::session_host::traits::{HostOscEventStream, InteractiveSessionHost};

pub struct RexHost {
    cli: RexCli,
}

fn key_name(key: HostKey) -> &'static str {
    match key {
        HostKey::Escape => "escape",
        key => key.as_str(),
    }
}

fn session_id(reply: &Value) -> Option<&str> {
    let nested = reply["session"]["session_id"].as_str();
    reply["session_id"].as_str().or(nested)
}

fn first_block(view: &Value) -> Option<&str> {
    match view {
        Value::Object(fields) => fields
            .get("block_id")
            .and_then(Value::as_str)
            .or_else(|| fields.values().find_map(first_block)),
        Value::Array(items) => items.iter().find_map(first_block),
        _ => None,
    }
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn pid(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|pid| u32::try_from(pid).ok())
}

impl RexHost {
    pub fn new(binary: PathBuf, socket: PathBuf) -> Self {
        Self {
            cli: RexCli {
                binary,
                url: format!("unix://{}", socket.display()),
            },
        }
    }

    /// The terminal's processes; `None` once its program ended and the block closed.
    fn process(&self, handle: &str) -> Result<Option<Value>, HostError> {
        found(Terminal::of(handle).and_then(|target| self.cli.terminal(target, "process")))
    }

    fn press(&self, session: HostSessionRef<'_>, keys: &[&str]) -> Result<(), CallFailure> {
        let target = Terminal::of(session.name)?;
        let mut args = vec!["send-key", "-s", target.session, "-b", target.block, "--"];
        args.extend(keys);
        self.cli.run(&args, None, MUTATION_WAIT).map(drop)
    }

    /// The key of a destroyed session answers with that session, so its life is read too.
    fn open(&self, spec: &CreateSpec<'_>) -> Result<Option<CreatedSession>, CallFailure> {
        let env: BTreeMap<_, _> = spec.env.iter().map(|(k, v)| (k, v)).collect();
        let request = json!({
            "idempotency_key": spec.idempotency_key, "label": spec.host_name,
            "initial_windows": [{"layout": {"block": {
                "flavor": "com.superlogical.terminal.shell",
                "options": {
                    "shell": "none", "login": false, "command": spec.argv,
                    "cwd": spec.cwd, "env": env,
                },
            }}}],
        });
        let reply = self.cli.api("session.create", &request, MUTATION_WAIT)?;
        let block = reply["initial_windows"][0]["block_ids"][0].as_str();
        let Some((session, block)) = session_id(&reply).zip(block) else {
            return Err(CallFailure::Unknown(
                "session.create named no terminal".into(),
            ));
        };
        self.living(session, block)
    }

    fn living(&self, session: &str, block: &str) -> Result<Option<CreatedSession>, CallFailure> {
        let handle = format!("{session}|{block}");
        let process = self
            .process(&handle)
            .map_err(|error| CallFailure::Unknown(format!("{error:?}")))?;
        Ok(process.map(|process| CreatedSession {
            handle,
            root_pid: pid(&process["child"]["pid"]),
        }))
    }

    fn labelled(&self, label: &str) -> Result<Option<CreatedSession>, CallFailure> {
        let reply = self.cli.api("session.list", &json!({}), READ_WAIT)?;
        let sessions = reply["sessions"].as_array();
        let mut named = sessions
            .into_iter()
            .flatten()
            .filter(|session| session["label"] == label);
        let (Some(session), None) = (named.next(), named.next()) else {
            return match sessions {
                Some(all) if all.iter().all(|session| session["label"] != label) => Ok(None),
                _ => Err(CallFailure::Unknown(format!(
                    "{label} names more than one session"
                ))),
            };
        };
        let id = session_id(session).unwrap_or_default();
        let view = self
            .cli
            .api("session.view", &json!({"session_id": id}), READ_WAIT)?;
        match first_block(&view) {
            Some(block) => self.living(id, block),
            None => Ok(None),
        }
    }
}

impl InteractiveSessionHost for RexHost {
    fn kind(&self) -> HostKind {
        HostKind::Rex
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities { create: true }
    }

    fn create(&self, spec: &CreateSpec<'_>) -> Result<CreatedSession, CreateError> {
        self.open(spec)?.ok_or_else(|| {
            CreateError::NotSent(HostRefusal::Precondition(
                "the program ended as it started".into(),
            ))
        })
    }

    fn find_by_idempotency_key(
        &self,
        spec: &CreateSpec<'_>,
    ) -> Result<Option<CreatedSession>, HostError> {
        if !spec.argv.is_empty() {
            match self.open(spec) {
                Err(CallFailure::Unknown(_)) => {}
                opened => return Ok(opened?),
            }
        }
        Ok(self.labelled(spec.host_name)?)
    }

    fn submit_input(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<SubmitAck, HostError> {
        let acked = |mutation| SubmitAck {
            mutation,
            turn: None,
            started: None,
        };
        let target = Terminal::of(session.name)?;
        let paste = json!({
            "session_id": target.session, "block_id": target.block,
            "event": {"type": "paste", "payload": {"text": text}},
        });
        if let Err(failure) = self.cli.api("block.event", &paste, MUTATION_WAIT) {
            return failure.mutation().map(acked);
        }
        Ok(acked(match self.press(session, &["enter"]) {
            Ok(()) => HostMutation::Confirmed,
            Err(failure) => HostMutation::Indeterminate(format!("pasted, no enter: {failure:?}")),
        }))
    }

    fn send_keys(
        &self,
        session: HostSessionRef<'_>,
        keys: &[HostKey],
    ) -> Result<HostMutation, HostError> {
        let keys: Vec<_> = keys.iter().copied().map(key_name).collect();
        self.press(session, &keys)
            .map_or_else(CallFailure::mutation, |()| Ok(HostMutation::Confirmed))
    }

    fn interrupt(
        &self,
        session: HostSessionRef<'_>,
        _timeout: Duration,
    ) -> Result<InterruptOutcome, HostError> {
        self.press(session, &[key_name(HostKey::Escape)])
            .map_or_else(CallFailure::interrupt, |()| {
                Ok(InterruptOutcome::SentUnverified)
            })
    }

    fn terminate(
        &self,
        session: HostSessionRef<'_>,
        request: &TerminateRequest<'_>,
    ) -> Result<TerminateOutcome, HostError> {
        let session = Terminal::of(session.name)?.session;
        tracing::info!(session, reason = request.reason, "rex session.destroy");
        let params = json!({"session_id": session, "undoable": false});
        self.cli
            .api("session.destroy", &params, MUTATION_WAIT)
            .map_or_else(CallFailure::terminate, |_| Ok(TerminateOutcome::Closed))
    }

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        match self.process(session.name) {
            Ok(Some(_)) => HostPresence::Present,
            Ok(None) => HostPresence::Missing,
            Err(_) => HostPresence::ProbeFailed,
        }
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        match self.process(session.name) {
            Ok(process) => process.is_some().into(),
            Err(_) => HostLiveness::ProbeError,
        }
    }

    fn observe_status(&self, session: HostSessionRef<'_>) -> HostStatusObservation {
        let read = Terminal::of(session.name).and_then(|target| self.cli.status(target));
        match found(read) {
            Err(error) => HostStatusObservation::Unavailable(error),
            Ok(None) => HostStatusObservation::Exited,
            Ok(Some(status)) => status.map_or(
                HostStatusObservation::Silent,
                HostStatusObservation::Reported,
            ),
        }
    }

    fn observe_resume_command(&self, session: HostSessionRef<'_>) -> HostResumeObservation {
        let read = Terminal::of(session.name)
            .and_then(|target| self.cli.terminal(target, "program_resume_records"));
        let reply = match read {
            Ok(reply) => reply,
            Err(failure) => return HostResumeObservation::Unavailable(failure.into()),
        };
        let records = reply["records"].as_array().into_iter().flatten();
        let chosen = records
            .filter(|record| record["chosen"] == true && record["trusted"] == true)
            .find_map(|record| {
                let command = record["command"].as_array()?;
                Some(Osc7577ResumeRecord {
                    argv: command.iter().map(text).collect::<Option<_>>()?,
                    cwd: record["cwd"].as_str().map(PathBuf::from),
                })
            });
        chosen.map_or(
            HostResumeObservation::NoneReported,
            HostResumeObservation::Available,
        )
    }

    fn subscribe_osc_events(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Box<dyn HostOscEventStream>, HostError> {
        Ok(Box::new(ReconnectingOscStream::new(Connector {
            cli: self.cli.clone(),
            handle: session.name.to_owned(),
        })))
    }

    fn capture_screen(
        &self,
        session: HostSessionRef<'_>,
        history_lines: u32,
    ) -> Result<String, HostError> {
        let target = Terminal::of(session.name)?;
        let reply = self.cli.terminal(target, "format")?;
        let screen = reply["content"]
            .as_str()
            .ok_or_else(|| HostError::Protocol("format has no content".into()))?;
        let lines: Vec<_> = screen.trim_end().lines().collect();
        let from = lines.len().saturating_sub(history_lines as usize);
        Ok(lines[from..].join("\n"))
    }

    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        Ok(self.process(session.name)?.and_then(|process| {
            let cwd = process["foreground"]["cwd"].as_str();
            cwd.or(process["child"]["cwd"].as_str()).map(PathBuf::from)
        }))
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        let process = self.process(session.name)?;
        Ok(process.and_then(|process| pid(&process["child"]["pid"])))
    }
}
