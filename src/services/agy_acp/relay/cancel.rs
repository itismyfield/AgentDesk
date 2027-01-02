use std::{collections::HashMap, io, time::Duration};

use tokio::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Action, Direction, Header, Progress, Record, State};
use crate::services::agy_acp::{rpc, wire};

#[derive(Deserialize, Serialize)]
pub(crate) struct CancelExecution {
    pub destination: u64,
    pub execution_nonce: Uuid,
    pub log_id: Uuid,
    pub owner_node: String,
    pub turn_nonce: Uuid,
}

#[derive(Default)]
pub(super) struct Prompts {
    active: HashMap<u64, String>,
    foreground: Option<Prompt>,
    last_id: u64,
    stopping: Option<CancelWrite>,
}

struct Prompt {
    id: u64,
    key: String,
    session: String,
}

enum CancelWrite {
    Pending(u64),
    Finished,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct PromptStop {
    pub header: Header,
    pub epoch: u64,
    pub id: u64,
    pub key: String,
    pub force: bool,
    #[serde(default)]
    pub explicit: bool,
    #[serde(default)]
    pub clear: bool,
}

pub(super) enum PromptStopProgress {
    Rejected,
    Accepted,
    Writing(tokio::sync::watch::Receiver<Progress>),
}

pub(super) fn observe(prompts: &mut Prompts, record: &Record, message: Option<&Value>) {
    let sent = match record {
        Record::Accepted { .. } => true,
        Record::Inbound { .. } => false,
        Record::WriteResult { accepted_start, .. } => {
            if let Some(CancelWrite::Pending(start)) = &prompts.stopping
                && start == accepted_start
            {
                prompts.stopping = Some(CancelWrite::Finished);
            }
            return;
        }
        _ => return,
    };
    let Some(message) = message else {
        return;
    };
    if let Some(id) = message["id"].as_u64() {
        if sent {
            let Record::Accepted { action, .. } = record else {
                return;
            };
            if action.direction != Direction::Request
                || action.rpc_id.as_ref() != Some(&message["id"])
            {
                return;
            }
            prompts.last_id = prompts.last_id.max(id);
            if message["method"] == "session/prompt"
                && let Ok(session) = wire::parse_session_id(&message["params"])
            {
                prompts.active.insert(id, session.clone());
                if action.key.starts_with("foreground-prompt:") {
                    prompts.stopping = None;
                    prompts.foreground = Some(Prompt {
                        id,
                        key: action
                            .key
                            .strip_suffix(":media")
                            .unwrap_or(&action.key)
                            .to_owned(),
                        session,
                    });
                }
            }
        } else if rpc::exact_prompt_terminal(message) {
            prompts.active.remove(&id);
        }
    }
}

impl Prompts {
    pub(super) fn frame(&self, record: &mut Record) -> Option<Value> {
        match record {
            Record::Accepted { action, .. } => serde_json::from_slice(&action.raw).ok(),
            Record::Inbound {
                raw, terminal_at, ..
            } => {
                let frame: Value = serde_json::from_slice(raw).ok()?;
                if frame["id"]
                    .as_u64()
                    .is_some_and(|id| self.active.contains_key(&id))
                    && rpc::exact_prompt_terminal(&frame)
                {
                    *terminal_at = Some(chrono::Utc::now());
                }
                Some(frame)
            }
            _ => None,
        }
    }
    pub(super) fn owns_cancel(&self, id: u64) -> bool {
        self.stopping.is_some()
            && !self.active.is_empty()
            && self
                .foreground
                .as_ref()
                .is_some_and(|prompt| prompt.id == id)
    }

    pub(super) fn steering(&self, key: &str) -> Option<(u64, String)> {
        let front = self
            .foreground
            .as_ref()
            .filter(|prompt| prompt.key == key)?;
        if self.stopping.is_some()
            || self.active.is_empty()
            || self
                .active
                .values()
                .any(|session| session != &front.session)
        {
            return None;
        }
        let id = self
            .last_id
            .checked_add(1)
            .filter(|id| *id < (1_u64 << 53) - 32)?;
        Some((id, front.session.clone()))
    }
}

impl State {
    pub(super) fn cancel(&mut self, target: CancelExecution) -> io::Result<bool> {
        let header = &self.header;
        if header.destination != target.destination
            || header.execution_nonce != target.execution_nonce
            || header.log_id != target.log_id
            || header.owner_node.as_deref() != Some(&target.owner_node)
            || target.turn_nonce.is_nil()
            || (self.steering && self.seat.receiver_count() != 0)
            || self.prompts.stopping.is_some()
        {
            return Ok(false);
        }
        let key = format!("foreground-prompt:{}", target.turn_nonce);
        let Some(prompt) = self.prompts.foreground.as_ref().filter(|prompt| {
            let turn = prompt.key.strip_suffix(":answer-retry");
            turn.unwrap_or(&prompt.key) == key
        }) else {
            return Ok(false);
        };
        let epoch = *self.seat.borrow();
        let stop = PromptStop {
            header: header.clone(),
            epoch,
            id: prompt.id,
            key: prompt.key.clone(),
            force: false,
            explicit: true,
            clear: false,
        };
        self.stop_prompt(&stop)
            .map(|progress| matches!(progress, PromptStopProgress::Accepted))
    }

    pub(super) fn close(&mut self, header: &Header) -> io::Result<bool> {
        if header != &self.header {
            return Ok(false);
        }
        let open = self.prompts.foreground.as_ref().map(|prompt| PromptStop {
            header: header.clone(),
            epoch: *self.seat.borrow(),
            id: prompt.id,
            key: prompt.key.clone(),
            force: false,
            explicit: false,
            clear: false,
        });
        let cancelling = match open {
            Some(stop) => matches!(self.stop_prompt(&stop)?, PromptStopProgress::Accepted),
            None => false,
        };
        if !cancelling {
            self.retire();
        }
        Ok(true)
    }

    pub(super) fn retire(&self) {
        self.progress
            .send_modify(|progress| progress.retiring = true);
    }

    fn matches_stop(&self, stop: &PromptStop) -> bool {
        self.header == stop.header
            && self.check_epoch(stop.epoch).is_ok()
            && self.prompts.foreground.as_ref().is_some_and(|prompt| {
                prompt.id == stop.id
                    && prompt.key == stop.key
                    && self
                        .prompts
                        .active
                        .values()
                        .all(|session| session == &prompt.session)
            })
    }

    pub(super) fn stop_prompt(&mut self, stop: &PromptStop) -> io::Result<PromptStopProgress> {
        use PromptStopProgress::{Accepted, Rejected, Writing};
        if !self.matches_stop(stop) {
            return Ok(Rejected);
        }
        let session = self.prompts.active.values().next().cloned();
        if session.is_none() || (self.input_failed && stop.force) {
            return Ok(if stop.force {
                self.progress
                    .send_modify(|progress| progress.retiring = true);
                Accepted
            } else {
                Rejected
            });
        }
        if self.input_failed {
            self.prompts.stopping.get_or_insert(CancelWrite::Finished);
            if self.progress.borrow().cancel_at.is_none() {
                self.arm_soft_cancel(stop.id);
            }
            return Ok(Accepted);
        }
        if let Some(session) = session
            && self.prompts.stopping.is_none()
        {
            let mut raw = serde_json::to_vec(&wire::cancel_notification(&session))?;
            raw.push(b'\n');
            let cause = self
                .intent(
                    stop.epoch,
                    json!({"kind": "recorded_cancel", "prompt": stop.id, "explicit": stop.explicit, "clear": stop.clear}),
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
            self.prompts.stopping = Some(CancelWrite::Pending(span.start));
            if !stop.force {
                self.arm_soft_cancel(stop.id);
            }
        }
        Ok(if !stop.force {
            Accepted
        } else if self.finish_prompt_stop(stop, false) == Some(true) {
            Accepted
        } else {
            Writing(self.progress.subscribe())
        })
    }

    fn arm_soft_cancel(&self, id: u64) {
        self.progress.send_modify(|progress| {
            progress.cancel_at = Some((id, Instant::now() + Duration::from_secs(15)));
        });
    }

    pub(super) fn finish_prompt_stop(&mut self, stop: &PromptStop, expired: bool) -> Option<bool> {
        if !stop.force || !self.matches_stop(stop) {
            return Some(false);
        }
        let complete = matches!(self.prompts.stopping, Some(CancelWrite::Finished));
        if expired || complete || self.prompts.active.is_empty() {
            self.progress
                .send_modify(|progress| progress.retiring = true);
            Some(true)
        } else {
            None
        }
    }
}
