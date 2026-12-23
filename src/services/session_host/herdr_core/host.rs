use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::events::{Connector, status_record};
use super::transport::{CoreSocket, READ_WAIT};
use crate::services::session_host::call_failure::{CallFailure, found};
use crate::services::session_host::event_stream::ReconnectingOscStream;
use crate::services::session_host::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostPresence, HostSessionRef, HostStatusObservation,
    InterruptOutcome, Osc7501State, SubmitAck, TerminateOutcome, TerminateRequest,
};
use crate::services::session_host::traits::{HostOscEventStream, InteractiveSessionHost};

const MUTATION_WAIT: Duration = Duration::from_secs(15);
const OPERATION_LABEL: &str = "adk_op";

pub struct HerdrCoreHost {
    socket: CoreSocket,
}

fn created(record: &Value) -> Option<CreatedSession> {
    Some(CreatedSession {
        handle: record["address"].as_str()?.to_owned(),
        root_pid: record["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok()),
    })
}

impl HerdrCoreHost {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket: CoreSocket(socket),
        }
    }

    /// The terminal's record; `None` once the core no longer knows it.
    fn record(&self, session: HostSessionRef<'_>) -> Result<Option<Value>, HostError> {
        let params = json!({"terminal": session.name});
        found(self.socket.call("terminal.get", params, READ_WAIT))
    }
}

impl InteractiveSessionHost for HerdrCoreHost {
    fn kind(&self) -> HostKind {
        HostKind::HerdrCore
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities { create: true }
    }

    fn create(&self, spec: &CreateSpec<'_>) -> Result<CreatedSession, CreateError> {
        let mut labels: BTreeMap<_, _> = spec
            .labels
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        labels.insert(OPERATION_LABEL, spec.idempotency_key);
        let env: BTreeMap<_, _> = spec.env.iter().map(|(k, v)| (k, v)).collect();
        let params = json!({
            "argv": spec.argv, "cwd": spec.cwd, "env": env, "name": spec.host_name,
            "labels": labels, "keep": false, "no_parent": true, "no_notify": true,
        });
        let record = self.socket.call("terminal.run", params, MUTATION_WAIT)?;
        created(&record)
            .ok_or_else(|| CreateError::Indeterminate("terminal.run named no terminal".into()))
    }

    fn find_by_idempotency_key(
        &self,
        spec: &CreateSpec<'_>,
    ) -> Result<Option<CreatedSession>, HostError> {
        let params = json!({"labels": {OPERATION_LABEL: spec.idempotency_key}});
        let reply = self.socket.call("terminal.list", params, READ_WAIT)?;
        match reply["terminals"].as_array().map(Vec::as_slice) {
            Some([]) => Ok(None),
            Some([only]) if created(only).is_some() => Ok(created(only)),
            _ => Err(HostError::Protocol(
                "terminal.list is not one session for the operation".into(),
            )),
        }
    }

    fn submit_input(
        &self,
        session: HostSessionRef<'_>,
        text: &str,
    ) -> Result<SubmitAck, HostError> {
        let params = json!({"terminal": session.name, "text": text, "force": true});
        match self.socket.call("terminal.send", params, MUTATION_WAIT) {
            Ok(reply) => Ok(SubmitAck {
                mutation: HostMutation::Confirmed,
                turn: reply["turn"].as_u64(),
                started: reply["started"].as_bool(),
            }),
            Err(failure) => Ok(SubmitAck {
                mutation: failure.mutation()?,
                turn: None,
                started: None,
            }),
        }
    }

    fn send_keys(
        &self,
        session: HostSessionRef<'_>,
        keys: &[HostKey],
    ) -> Result<HostMutation, HostError> {
        let keys: Vec<_> = keys.iter().map(|key| key.as_str()).collect();
        let params = json!({"terminal": session.name, "keys": keys});
        self.socket
            .call("terminal.keys", params, MUTATION_WAIT)
            .map_or_else(CallFailure::mutation, |_| Ok(HostMutation::Confirmed))
    }

    /// The core calls a blocked program that ignored the key `stopped` too.
    fn interrupt(
        &self,
        session: HostSessionRef<'_>,
        timeout: Duration,
    ) -> Result<InterruptOutcome, HostError> {
        let params = json!({"terminal": session.name, "timeout": timeout.as_secs_f64()});
        let wait = timeout + Duration::from_secs(5);
        let reply = match self.socket.call("terminal.interrupt", params, wait) {
            Ok(reply) => reply,
            Err(failure) => return failure.interrupt(),
        };
        Ok(match reply["outcome"].as_str() {
            Some("stopped") => match self.observe_status(session) {
                HostStatusObservation::Reported(now) if now.state == Osc7501State::Blocked => {
                    InterruptOutcome::SentUnverified
                }
                _ => InterruptOutcome::Stopped,
            },
            Some("exited") => InterruptOutcome::Exited,
            Some("still_working") => InterruptOutcome::StillWorking,
            _ => InterruptOutcome::SentUnverified,
        })
    }

    fn terminate(
        &self,
        session: HostSessionRef<'_>,
        request: &TerminateRequest<'_>,
    ) -> Result<TerminateOutcome, HostError> {
        let terminal = session.name;
        tracing::info!(terminal, reason = request.reason, "hc terminal.kill");
        let params = json!({"terminal": terminal});
        match self
            .socket
            .call("terminal.kill", params.clone(), MUTATION_WAIT)
        {
            Ok(record) if record["state"] == "live" => {
                return Ok(TerminateOutcome::Indeterminate("still live".into()));
            }
            Ok(_) => {}
            Err(failure) => return failure.terminate(),
        }
        if request.cleanup_record
            && let Err(failure) = self.socket.call("terminal.rm", params, READ_WAIT)
        {
            tracing::warn!(terminal, ?failure, "hc terminal record remains");
        }
        Ok(TerminateOutcome::Closed)
    }

    fn presence(&self, session: HostSessionRef<'_>) -> HostPresence {
        match self.record(session) {
            Ok(Some(_)) => HostPresence::Present,
            Ok(None) => HostPresence::Missing,
            Err(_) => HostPresence::ProbeFailed,
        }
    }

    fn liveness(&self, session: HostSessionRef<'_>) -> HostLiveness {
        match self.record(session) {
            Ok(record) => record
                .is_some_and(|record| record["state"] == "live")
                .into(),
            Err(_) => HostLiveness::ProbeError,
        }
    }

    fn observe_status(&self, session: HostSessionRef<'_>) -> HostStatusObservation {
        match self.record(session) {
            Err(error) => HostStatusObservation::Unavailable(error),
            Ok(Some(record)) if record["state"] == "live" => {
                status_record(&record["status"], record["turn"].as_u64()).map_or(
                    HostStatusObservation::Silent,
                    HostStatusObservation::Reported,
                )
            }
            Ok(_) => HostStatusObservation::Exited,
        }
    }

    fn subscribe_osc_events(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Box<dyn HostOscEventStream>, HostError> {
        Ok(Box::new(ReconnectingOscStream::new(Connector {
            socket: self.socket.clone(),
            terminal: session.name.to_owned(),
        })))
    }

    fn capture_screen(
        &self,
        session: HostSessionRef<'_>,
        history_lines: u32,
    ) -> Result<String, HostError> {
        let params = json!({"terminal": session.name, "lines": history_lines});
        let reply = self.socket.call("terminal.read", params, MUTATION_WAIT)?;
        reply["text"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| HostError::Protocol("terminal.read has no text".into()))
    }

    fn current_working_dir(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<PathBuf>, HostError> {
        Ok(self.record(session)?.and_then(|record| {
            let cwd = record["foreground"]["cwd"].as_str();
            cwd.or(record["cwd"].as_str()).map(PathBuf::from)
        }))
    }

    fn execution_pid(&self, session: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
        let record = self.record(session)?;
        Ok(record.as_ref().and_then(created).and_then(|it| it.root_pid))
    }
}
