use std::{collections::HashMap, io};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Action, Direction, Record, State};
use crate::services::agy_acp::wire;

#[derive(Deserialize, Serialize)]
pub(crate) struct CancelExecution {
    pub destination: u64,
    pub nonce: Uuid,
    pub log_id: Uuid,
    pub owner_node: String,
}

pub(super) type Prompts = HashMap<u64, String>;
const CANCEL_KEY: &str = "http-session-cancel";

pub(super) fn observe(prompts: &mut Prompts, record: &Record) {
    let (sent, raw) = match record {
        Record::Accepted { action, .. } => (true, &action.raw),
        Record::Inbound { raw } => (false, raw),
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
            prompts.insert(id, session);
        } else if !sent && message.get("method").is_none() {
            prompts.remove(&id);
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
        let Some(session) = self.prompts.values().next() else {
            return Ok(false);
        };
        if self.prompts.values().any(|other| other != session) {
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
