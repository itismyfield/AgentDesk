use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::events::Connector;
use super::transport::{CoreSocket, READ_WAIT};
use crate::services::session_host::call_failure::{CallFailure, found};
use crate::services::session_host::event_stream::ReconnectingOscStream;
use crate::services::session_host::model::{
    CreateError, CreateSpec, CreatedSession, HostCapabilities, HostError, HostKey, HostKind,
    HostLiveness, HostMutation, HostSessionRef, HostStatusObservation, InterruptOutcome,
    Osc7501Record, Osc7501State, SubmitAck, TerminateOutcome,
};
use crate::services::session_host::traits::{
    HostOscEventStream, InteractiveSessionHost, SessionProcesses,
};

use crate::services::session_host::host_action_gate::CORE_MUTATION_WAIT as MUTATION_WAIT;
const OPERATION_LABEL: &str = "adk_op";

pub struct HcHost {
    socket: CoreSocket,
}

fn created(record: &Value) -> Option<CreatedSession> {
    let handle = record["address"].as_str()?.to_owned();
    Some(CreatedSession { handle })
}

impl HcHost {
    pub fn new(at: PathBuf, hc: fn(&Path) -> Option<PathBuf>) -> Self {
        Self {
            socket: CoreSocket { at, hc },
        }
    }

    fn available_name<'a>(&self, name: &'a str) -> Option<&'a str> {
        let valid = regex::Regex::new("^[a-z0-9][a-z0-9._-]{0,31}$").ok()?;
        let id = regex::Regex::new("^t[1-9][0-9bcdfghjkmnpqrstvwxyz]*$").ok()?;
        if !valid.is_match(name) || id.is_match(name) {
            return None;
        }
        let list = self
            .socket
            .call("terminal.list", json!({}), READ_WAIT)
            .ok()?;
        let used = list["terminals"]
            .as_array()?
            .iter()
            .any(|t| t["name"] == name);
        (!used).then_some(name)
    }

    fn record(&self, session: HostSessionRef<'_>) -> Result<Option<Value>, HostError> {
        let params = json!({"terminal": session.name});
        found(self.socket.call("terminal.get", params, READ_WAIT))
    }
}

impl InteractiveSessionHost for HcHost {
    fn kind(&self) -> HostKind {
        HostKind::HerdrCore
    }

    fn socket(&self) -> Option<&Path> {
        Some(&self.socket.at)
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities { create: true }
    }

    fn answers(&self) -> Result<(), HostError> {
        let params = json!({"labels": {OPERATION_LABEL: ""}});
        Ok(self
            .socket
            .call("terminal.list", params, READ_WAIT)
            .map(drop)?)
    }

    fn create(&self, spec: &CreateSpec<'_>) -> Result<CreatedSession, CreateError> {
        let mut labels: BTreeMap<_, _> = spec
            .labels
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        labels.insert(OPERATION_LABEL, spec.idempotency_key);
        if spec.host_name.chars().any(char::is_control) {
            labels.remove("where");
        } else {
            labels.insert("where", spec.host_name);
        }
        let env: BTreeMap<_, _> = spec.env.iter().map(|(k, v)| (k, v)).collect();
        let params = json!({
            "argv": spec.argv, "cwd": spec.cwd, "env": env, "name": self.available_name(spec.host_name),
            "labels": labels, "keep": false, "no_parent": true, "no_notify": true,
        });
        let record = self.socket.call("terminal.run", params, MUTATION_WAIT)?;
        created(&record)
            .ok_or_else(|| CreateError::Indeterminate("terminal.run named no terminal".into()))
    }

    fn find_by_idempotency_key(&self, key: &str) -> Result<Option<CreatedSession>, HostError> {
        let params = json!({"labels": {OPERATION_LABEL: key}});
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

    fn terminate(&self, session: HostSessionRef<'_>) -> Result<TerminateOutcome, HostError> {
        let terminal = session.name;
        tracing::info!(terminal, "hc terminal.kill");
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
        if let Err(failure) = self.socket.call("terminal.rm", params, READ_WAIT) {
            tracing::warn!(terminal, ?failure, "hc terminal record remains");
        }
        Ok(TerminateOutcome::Closed)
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
                let seen = Osc7501Record::root(&record["status"], record["turn"].as_u64());
                seen.map_or(HostStatusObservation::Silent, |mut seen| {
                    seen.reported_at = record["status_ms"].as_i64();
                    HostStatusObservation::Reported(seen)
                })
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
            opening: None,
        })))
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

    fn sessions(&self) -> Result<Vec<String>, HostError> {
        let reply = self.socket.call("terminal.list", json!({}), READ_WAIT)?;
        let listed = reply["terminals"].as_array().and_then(|all| {
            let live = all.iter().filter(|record| record["state"] == "live");
            live.map(|record| Some(created(record)?.handle)).collect()
        });
        listed.ok_or_else(|| HostError::Protocol("terminal.list named no terminals".into()))
    }

    fn processes(
        &self,
        session: HostSessionRef<'_>,
    ) -> Result<Option<SessionProcesses>, HostError> {
        let record = self.record(session)?;
        Ok(record.and_then(|record| SessionProcesses::of(&record, &record["foreground"])))
    }
}
