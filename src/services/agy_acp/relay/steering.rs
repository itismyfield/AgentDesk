use std::io;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Action, Direction, Header, Prefix, Record, State};
use crate::db::turns::discord_turn_id;
use crate::services::agy_acp::{
    rpc::{self, Inbound, RpcError},
    wire,
};
use crate::services::tui_o::store::agy_delivery::TurnKey;

#[derive(Serialize, Deserialize)]
pub struct SteerRequest {
    pub header: Header,
    pub epoch: u64,
    pub key: TurnKey,
    pub message: u64,
    pub original: String,
}

pub(super) fn intent(key: TurnKey, message: u64) -> Value {
    json!({
        "kind": "steering_prompt", "destination": key.destination, "id": key.id,
        "nonce": key.nonce, "message": message,
    })
}

pub(super) fn action_key(key: TurnKey, message: u64) -> String {
    format!("steering-prompt:{}:{message}", key.nonce)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steered {
    Absent,
    Silent,
    Joined,
    Started,
    Declined,
    Refused,
}

pub(super) fn steered(outcome: &Result<Value, RpcError>) -> Steered {
    match outcome.as_ref().map(|reply| reply["outcome"].as_str()) {
        Ok(Some("injected")) => Steered::Joined,
        Ok(Some("startedNewTurn")) => Steered::Started,
        Ok(Some("promptRequired" | "failed")) => Steered::Declined,
        _ => Steered::Refused,
    }
}

pub async fn steering_outcome(
    (dir, header, key): (&std::path::Path, &Header, TurnKey),
    message: u64,
    wait: std::time::Duration,
) -> io::Result<Steered> {
    let deadline = tokio::time::Instant::now() + wait;
    let action = action_key(key, message);
    let mut cursor = Prefix::open(dir, header)?;
    let mut request = None;
    loop {
        let expected = action.clone();
        let found;
        (cursor, request, found) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            let end = cursor.durable_end()?;
            while let Some(entry) = cursor.next_until(end)? {
                match &entry.record {
                    Record::Accepted { action, .. } if action.key == expected => {
                        request = action.rpc_id.as_ref().and_then(Value::as_u64);
                    }
                    Record::Inbound { raw, .. } if request.is_some() => {
                        if let Some(Inbound::Response { id, outcome }) = rpc::parse(raw)
                            && request == Some(id)
                        {
                            return Ok((cursor, request, Some(steered(&outcome))));
                        }
                    }
                    _ => {}
                }
            }
            Ok((cursor, request, None))
        })
        .await
        .map_err(io::Error::other)??;
        if let Some(outcome) = found {
            return Ok(outcome);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(if request.is_some() {
                Steered::Silent
            } else {
                Steered::Absent
            });
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

impl State {
    pub(super) fn fence_steering(
        &mut self,
        header: &Header,
        epoch: u64,
        key: TurnKey,
        message: u64,
    ) -> io::Result<u64> {
        if self.header != *header
            || key.destination.get() != header.destination
            || key.nonce.is_nil()
            || epoch > *self.seat.borrow()
            || message == 0
            || message == key.id.get()
        {
            return Err(super::invalid("foreign steering fence"));
        }
        if epoch == *self.seat.borrow() {
            self.accepted.insert(action_key(key, message));
        }
        self.log.confirmed_end()
    }

    pub(super) fn steer(&mut self, request: SteerRequest) -> io::Result<bool> {
        let SteerRequest {
            header,
            epoch,
            key,
            message,
            original,
        } = request;
        let action = action_key(key, message);
        if self.header != header
            || !self.steering
            || self.check_epoch(epoch).is_err()
            || key.destination.get() != header.destination
            || key.nonce.is_nil()
            || message == 0
            || message == key.id.get()
            || original.trim().is_empty()
            || self.input_failed
            || self.accepted.contains(&action)
        {
            return Ok(false);
        }
        let Some((id, session)) = self.prompts.steering(&super::output::prompt_action(key)) else {
            return Ok(false);
        };
        let message_key = discord_turn_id(key.destination.get(), message);
        let mut params = wire::prompt_params(&session, &original);
        let method = self.idle.dialect().steer(&mut params);
        let mut raw = serde_json::to_vec(&rpc::request(id, method, params))?;
        raw.push(b'\n');
        let cause = self.intent(epoch, intent(key, message))?.start;
        self.accept(
            epoch,
            Action {
                key: action,
                cause,
                members: vec![message_key],
                direction: Direction::Request,
                rpc_id: Some(json!(id)),
                raw,
            },
        )?;
        Ok(true)
    }
}

pub(crate) async fn observe_steering_at_barrier(
    dir: &std::path::Path,
    header: &Header,
    key: TurnKey,
    message: u64,
    epoch: u64,
    end: impl Into<Option<u64>>,
) -> io::Result<bool> {
    use super::invalid;
    let end = end.into();
    let (dir, header) = (dir.to_owned(), header.clone());
    tokio::task::spawn_blocking(move || {
        let mut cursor = Prefix::open(&dir, &header)?;
        let end = match end {
            Some(end) => end,
            None => cursor.durable_end()?,
        };
        let expected = intent(key, message);
        let action = action_key(key, message);
        let member = discord_turn_id(key.destination.get(), message);
        let mut cause = None;
        let mut admitted = false;
        while let Some(entry) = cursor.next_until(end)? {
            match entry.record {
                Record::Intent {
                    epoch: actual,
                    body,
                } if body == expected => {
                    if actual != epoch || cause.replace(entry.span.start).is_some() {
                        return Err(invalid("ambiguous steering need"));
                    }
                }
                Record::Accepted {
                    epoch: actual,
                    action: accepted,
                } if accepted.key == action => {
                    if admitted
                        || actual != epoch
                        || cause != Some(accepted.cause)
                        || accepted.members.as_slice() != std::slice::from_ref(&member)
                    {
                        return Err(invalid("ambiguous steering action"));
                    }
                    admitted = true;
                }
                _ => {}
            }
        }
        Ok(admitted)
    })
    .await
    .map_err(io::Error::other)?
}
