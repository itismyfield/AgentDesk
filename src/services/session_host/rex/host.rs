use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::cli::{MUTATION_WAIT, RexCli, Terminal};
use super::events::{Connector, STATUS};
use crate::services::session_host::call_failure::CallFailure;
use crate::services::session_host::event_stream::ReconnectingOscStream;
use crate::services::session_host::hosted::pane_probe::{HostOs, ProcessOs};
use crate::services::session_host::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostMutation, HostRefusal, HostResumeObservation, HostSessionRef, HostStatusObservation,
    InterruptOutcome, Osc7577ResumeRecord, SubmitAck, TerminateOutcome,
};
use crate::services::session_host::traits::{
    HostOscEventStream, InteractiveSessionHost, SessionProcesses,
};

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

fn named(listed: &Value) -> Result<&str, HostError> {
    session_id(listed).ok_or_else(|| HostError::Protocol("session.list named no session".into()))
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn ours(block: &Value, target: Terminal<'_>) -> bool {
    block["block_id"] == target.block
}

impl RexHost {
    pub fn new(binary: PathBuf, socket: PathBuf) -> Self {
        Self {
            cli: RexCli { binary, socket },
        }
    }

    fn blocks(&self, session: &str) -> Result<Option<Vec<Value>>, HostError> {
        let listed = self.cli.query(session, "session.list_blocks", false)?;
        Ok(listed.and_then(|(it, _)| it["blocks"].as_array().cloned()))
    }

    fn press(&self, session: HostSessionRef<'_>, keys: &[&str]) -> Result<(), CallFailure> {
        let target = Terminal::of(session.name)?;
        let mut args = vec!["send-key", "-s", target.session, "-b", target.block, "--"];
        args.extend(keys);
        self.cli.run(&args, None, MUTATION_WAIT).map(drop)
    }

    fn open(&self, spec: &CreateSpec<'_>) -> Result<Option<CreatedSession>, CallFailure> {
        let env: BTreeMap<_, _> = spec.env.iter().map(|(k, v)| (k, v)).collect();
        let request = json!({
            "idempotency_key": spec.idempotency_key, "label": spec.host_name,
            "initial_windows": [{"window_label": spec.window_name(), "layout": {"block": {
                "flavor": "com.superlogical.terminal.shell", "label": spec.idempotency_key,
                "options": {
                    "shell": "none", "login": false, "command": spec.argv,
                    "cwd": spec.cwd, "env": env,
                    "exit": {"on_completion": true, "quick_exit_threshold_ms": 0},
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
            .processes(HostSessionRef {
                kind: self.kind(),
                name: &handle,
            })
            .map_err(|error| CallFailure::Unknown(format!("{error:?}")))?;
        Ok(process.map(|_| CreatedSession { handle }))
    }

    fn view(&self, session: &str) -> Result<Option<Value>, HostError> {
        Ok(self
            .cli
            .query(session, "session.view", false)?
            .map(|(v, _)| v))
    }
    fn listed(&self) -> Result<Vec<Value>, HostError> {
        let mut reply = self
            .cli
            .query("", "session.list", false)?
            .map(|(v, _)| v)
            .unwrap_or_default();
        match reply["sessions"].take() {
            Value::Array(sessions) => Ok(sessions),
            _ => Err(HostError::Protocol("session.list named no sessions".into())),
        }
    }
}

impl InteractiveSessionHost for RexHost {
    fn kind(&self) -> HostKind {
        HostKind::Rex
    }

    fn socket(&self) -> Option<&std::path::Path> {
        Some(&self.cli.socket)
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities { create: true }
    }

    fn answers(&self) -> Result<(), HostError> {
        self.listed().map(drop)
    }

    fn create(&self, spec: &CreateSpec<'_>) -> Result<CreatedSession, CreateError> {
        self.open(spec)?.ok_or_else(|| {
            CreateError::NotSent(HostRefusal::Precondition(
                "the program ended as it started".into(),
            ))
        })
    }

    fn find_by_idempotency_key(&self, key: &str) -> Result<Option<CreatedSession>, HostError> {
        let mut matched = None;
        for listed in &self.listed()? {
            let session = named(listed)?;
            let Some(view) = self.view(session)? else {
                continue;
            };
            let blocks = view["windows"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|w| w["layers"].as_array().into_iter().flatten())
                .flat_map(|l| l["blocks"].as_array().into_iter().flatten());
            for block in blocks.filter(|b| b["label"] == key) {
                let Some(id) = block["block_id"].as_str() else {
                    return Err(HostError::Protocol("session.view named no terminal".into()));
                };
                if matched.is_some() {
                    return Err(HostError::Protocol("ambiguous operation label".into()));
                }
                matched = Some((session.to_owned(), id.to_owned()));
            }
        }
        match matched {
            Some((session, block)) => Ok(self.living(&session, &block)?),
            None => Ok(None),
        }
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

    fn terminate(&self, session: HostSessionRef<'_>) -> Result<TerminateOutcome, HostError> {
        let session = Terminal::of(session.name)?.session;
        tracing::info!(session, "rex session.destroy");
        let params = json!({"session_id": session, "undoable": false});
        self.cli
            .api("session.destroy", &params, MUTATION_WAIT)
            .map_or_else(CallFailure::terminate, |_| Ok(TerminateOutcome::Closed))
    }

    fn terminate_idle(
        &self,
        session: HostSessionRef<'_>,
        _key: &str,
    ) -> Result<TerminateOutcome, HostError> {
        let target = Terminal::of(session.name)?;
        let blocks = self.blocks(target.session)?;
        if !blocks.is_some_and(|all| all.iter().any(|block| ours(block, target))) {
            return Ok(TerminateOutcome::Refused(HostRefusal::TargetMissing));
        }
        let params = json!({"session_id": target.session, "block_id": target.block});
        let closed = self.cli.api("block.close", &params, MUTATION_WAIT);
        match closed.map_or_else(CallFailure::terminate, |_| Ok(TerminateOutcome::Closed))? {
            TerminateOutcome::Closed | TerminateOutcome::AlreadyGone => {}
            unclosed => return Ok(unclosed),
        }
        match self.blocks(target.session)? {
            Some(left) if left.is_empty() => self.terminate(session),
            _ => Ok(TerminateOutcome::Closed),
        }
    }

    fn left_idle(&self, session: HostSessionRef<'_>, _key: &str) -> Result<bool, HostError> {
        let target = Terminal::of(session.name)?;
        match self.blocks(target.session)?.as_deref() {
            Some([]) => return Ok(true),
            Some([only]) if ours(only, target) => {}
            _ => return Ok(false),
        }
        let now = self.processes(session)?;
        let Some(idle) = now.filter(|now| now.foreground == Some(now.root)) else {
            return Ok(false);
        };
        let busy = HostOs.has_children(idle.root);
        busy.map(|busy| !busy)
            .map_err(|why| HostError::Protocol(format!("{why:?}")))
    }

    fn observe_status(&self, session: HostSessionRef<'_>) -> HostStatusObservation {
        match self.cli.query(session.name, STATUS, false) {
            Err(error) => HostStatusObservation::Unavailable(error),
            Ok(None) => HostStatusObservation::Exited,
            Ok(Some((_, status))) => status.map_or(
                HostStatusObservation::Silent,
                HostStatusObservation::Reported,
            ),
        }
    }

    fn observe_resume_command(&self, session: HostSessionRef<'_>) -> HostResumeObservation {
        let reply = match self.cli.query(
            session.name,
            "com.superlogical.terminal.program_resume_records",
            false,
        ) {
            Ok(Some((reply, _))) => reply,
            Ok(None) => {
                return HostResumeObservation::Unavailable(HostError::Protocol(
                    "terminal missing".into(),
                ));
            }
            Err(error) => return HostResumeObservation::Unavailable(error),
        };
        let records = reply["records"].as_array().into_iter().flatten();
        let chosen = records
            .filter(|record| record["chosen"] == true && record["trusted"] == true)
            .filter(|record| record["source"].is_null())
            .find_map(|record| {
                let command = record["command"].as_array()?;
                Some(Osc7577ResumeRecord {
                    argv: command.iter().map(text).collect::<Option<_>>()?,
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

    fn snapshot(
        &self,
        session: HostSessionRef<'_>,
        with_status: bool,
    ) -> Result<Option<SessionProcesses>, HostError> {
        let Some((now, status)) = self.cli.query(
            session.name,
            "com.superlogical.terminal.process",
            with_status,
        )?
        else {
            return Ok(None);
        };
        if !now["last_exit"].is_null() || now.get("child").is_some_and(Value::is_null) {
            return Ok(None);
        }
        SessionProcesses::of(&now["child"], &now["foreground"], status).map(Some)
    }
}
