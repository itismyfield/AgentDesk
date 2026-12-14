use std::{collections::HashMap, io};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Action, Direction, Header, Progress, Record, State};
use crate::services::agy_acp::wire;

#[derive(Deserialize, Serialize)]
pub(crate) struct CancelExecution {
    pub destination: u64,
    pub nonce: Uuid,
    pub log_id: Uuid,
    pub owner_node: String,
}

#[derive(Default)]
pub(super) struct Prompts {
    active: HashMap<u64, String>,
    latest: Option<Prompt>,
    stopping: Option<CancelWrite>,
}

struct Prompt {
    id: u64,
    epoch: u64,
    key: String,
}

struct CancelWrite {
    start: u64,
    finished: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct PromptStop {
    pub header: Header,
    pub epoch: u64,
    pub id: u64,
    pub key: String,
    pub force: bool,
}

pub(super) enum PromptStopProgress {
    Rejected,
    Accepted,
    Writing(tokio::sync::watch::Receiver<Progress>),
}

const CANCEL_KEY: &str = "http-session-cancel";

pub(super) fn observe(prompts: &mut Prompts, record: &Record) {
    let (sent, raw) = match record {
        Record::Accepted { action, .. } => (true, &action.raw),
        Record::Inbound { raw } => (false, raw),
        Record::WriteResult { accepted_start, .. } => {
            if let Some(write) = prompts
                .stopping
                .as_mut()
                .filter(|write| write.start == *accepted_start)
            {
                write.finished = true;
            }
            return;
        }
        _ => return,
    };
    let Ok(message) = serde_json::from_slice::<Value>(raw) else {
        return;
    };
    if let Some(id) = message["id"].as_u64() {
        if sent
            && message["method"] == "session/prompt"
            && let Ok(session) = wire::parse_session_id(&message["params"])
        {
            prompts.active.insert(id, session);
            prompts.stopping = None;
            prompts.latest = match record {
                Record::Accepted { epoch, action }
                    if action.direction == Direction::Request
                        && action.rpc_id.as_ref() == Some(&message["id"]) =>
                {
                    Some(Prompt {
                        id,
                        epoch: *epoch,
                        key: action.key.clone(),
                    })
                }
                _ => None,
            };
        } else if !sent && message.get("method").is_none() {
            prompts.active.remove(&id);
        }
    }
}

impl State {
    pub(super) fn cancel(&mut self, target: CancelExecution) -> io::Result<bool> {
        let header = &self.header;
        let epoch = *self.seat.borrow();
        if header.destination != target.destination
            || header.execution_nonce != target.nonce
            || header.log_id != target.log_id
            || header.owner_node.as_deref() != Some(&target.owner_node)
            || self.input_failed
            || self.accepted.contains(CANCEL_KEY)
            || self.check_epoch(epoch).is_err()
        {
            return Ok(false);
        }
        let Some(session) = self.prompts.active.values().next() else {
            return Ok(false);
        };
        if self.prompts.active.values().any(|other| other != session) {
            return Ok(false);
        }
        let mut raw = serde_json::to_vec(&wire::cancel_notification(session))?;
        raw.push(b'\n');
        let cause = self.intent(epoch, json!({"kind": "http_cancel"}))?.start;
        self.accept(
            epoch,
            Action {
                key: CANCEL_KEY.into(),
                cause,
                members: Vec::new(),
                direction: Direction::Notification,
                rpc_id: None,
                raw,
            },
        )?;
        Ok(true)
    }
}

impl State {
    fn matches_stop(&self, stop: &PromptStop) -> bool {
        self.header == stop.header
            && self.check_epoch(stop.epoch).is_ok()
            && self.prompts.latest.as_ref().is_some_and(|prompt| {
                prompt.id == stop.id && prompt.epoch == stop.epoch && prompt.key == stop.key
            })
            && self.prompts.active.keys().all(|id| *id == stop.id)
    }

    pub(super) fn stop_prompt(&mut self, stop: &PromptStop) -> io::Result<PromptStopProgress> {
        use PromptStopProgress::{Accepted, Rejected, Writing};
        if !self.matches_stop(stop) {
            return Ok(Rejected);
        }
        let session = self.prompts.active.get(&stop.id).cloned();
        if session.is_none() || self.input_failed {
            return Ok(if stop.force {
                self.progress
                    .send_modify(|progress| progress.retiring = true);
                Accepted
            } else {
                Rejected
            });
        }
        if let Some(session) = session
            && self.prompts.stopping.is_none()
        {
            let mut raw = serde_json::to_vec(&wire::cancel_notification(&session))?;
            raw.push(b'\n');
            let cause = self
                .intent(
                    stop.epoch,
                    json!({"kind": "recorded_cancel", "prompt": stop.id}),
                )?
                .start;
            let span = self.accept(
                stop.epoch,
                Action {
                    key: format!("cancel:{}", stop.key),
                    cause,
                    members: Vec::new(),
                    direction: Direction::Notification,
                    rpc_id: None,
                    raw,
                },
            )?;
            self.prompts.stopping = Some(CancelWrite {
                start: span.start,
                finished: false,
            });
        }
        Ok(if !stop.force {
            Accepted
        } else if self.finish_prompt_stop(stop, false) == Some(true) {
            Accepted
        } else {
            Writing(self.progress.subscribe())
        })
    }

    pub(super) fn finish_prompt_stop(&mut self, stop: &PromptStop, expired: bool) -> Option<bool> {
        if !stop.force || !self.matches_stop(stop) {
            return Some(false);
        }
        let complete = self
            .prompts
            .stopping
            .as_ref()
            .is_some_and(|write| write.finished);
        if expired || complete || !self.prompts.active.contains_key(&stop.id) {
            self.progress
                .send_modify(|progress| progress.retiring = true);
            Some(true)
        } else {
            None
        }
    }
}
