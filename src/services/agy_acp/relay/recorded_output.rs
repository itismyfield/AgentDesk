use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::{SessionOutput, StopReason, TurnOutput};
use crate::services::agy_acp::relay::{Controller, Direction, Header, Prefix, Record, invalid};
use crate::services::agy_acp::{
    rpc::{self, Inbound},
    wire,
};
use crate::services::tui_o::store::agy_delivery::TurnKey;

pub fn prompt_intent(key: TurnKey) -> Value {
    json!({"kind": "foreground_prompt", "destination": key.destination, "id": key.id, "nonce": key.nonce})
}

pub fn prompt_action(key: TurnKey) -> String {
    format!("foreground-prompt:{}", key.nonce)
}

pub enum RecordedTerminal {
    Stop(StopReason),
    Refused,
    Exited,
}

pub struct RecordedPrompt {
    pub conversation: Uuid,
    pub start: u64,
    pub(in crate::services::agy_acp::relay) rpc_id: u64,
    pub(in crate::services::agy_acp::relay) session: String,
    pub terminal: Option<(u64, RecordedTerminal)>,
    pub output: TurnOutput,
    key: TurnKey,
    execution_nonce: Uuid,
}

impl RecordedPrompt {
    pub(crate) fn ownership(&self) -> (TurnKey, Uuid) {
        (self.key, self.execution_nonce)
    }

    pub(crate) fn read_for_recovery(
        dir: &Path,
        header: &Header,
        key: TurnKey,
        relay_ended: bool,
    ) -> std::io::Result<(Option<Self>, bool)> {
        read_recorded_prompt(dir, header, key, relay_ended)
    }

    pub(crate) async fn hold_if_unadmitted(
        dir: &Path,
        header: &Header,
        key: TurnKey,
    ) -> std::io::Result<Option<Controller>> {
        if key.destination.get() != header.destination || key.nonce.is_nil() {
            return Err(invalid("agy prompt belongs to another destination"));
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            let Some(controller) = Controller::attach_for_recovery(dir, header).await? else {
                return Ok(None);
            };
            let end = controller.barrier().end;
            let (dir, header) = (dir.to_owned(), header.clone());
            let present = tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
                let mut prefix = Prefix::open(&dir, &header)?;
                let intent = prompt_intent(key);
                let accepted = prompt_action(key);
                while let Some(entry) = prefix.next_until(end)? {
                    match entry.record {
                        Record::Intent { body, .. } if body == intent => return Ok(true),
                        Record::Accepted { action, .. } if action.key == accepted => {
                            return Ok(true);
                        }
                        _ => {}
                    }
                }
                Ok(false)
            })
            .await
            .map_err(std::io::Error::other)??;
            Ok((!present).then_some(controller))
        })
        .await?
    }
}

pub fn recorded_prompt(
    dir: &Path,
    header: &Header,
    key: TurnKey,
) -> std::io::Result<Option<RecordedPrompt>> {
    read_recorded_prompt(dir, header, key, false).map(|(prompt, _)| prompt)
}

fn read_recorded_prompt(
    dir: &Path,
    header: &Header,
    key: TurnKey,
    relay_ended: bool,
) -> std::io::Result<(Option<RecordedPrompt>, bool)> {
    if key.destination.get() != header.destination || key.nonce.is_nil() {
        return Err(invalid("agy prompt belongs to another destination"));
    }
    let mut cursor = Prefix::open(dir, header)?;
    let end = cursor.durable_end()?;
    let intent_body = prompt_intent(key);
    let action_key = prompt_action(key);
    let mut intent = None;
    let mut admitted = None;
    let mut relay_exit = false;
    let mut relay_seal = false;
    while let Some(entry) = cursor.next_until(end)? {
        match entry.record {
            Record::Intent { epoch, body } if body == intent_body => {
                if intent.replace((entry.span.start, epoch)).is_some() {
                    return Err(invalid("duplicate agy prompt intent"));
                }
            }
            Record::Accepted { epoch, action } if Some((action.cause, epoch)) == intent => {
                let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw) else {
                    return Err(invalid("invalid admitted agy prompt request"));
                };
                if action.key != action_key
                    || action.direction != Direction::Request
                    || action.rpc_id.as_ref() != Some(&id)
                    || method != "session/prompt"
                {
                    return Err(invalid("invalid admitted agy prompt"));
                }
                let rpc_id = id
                    .as_u64()
                    .ok_or_else(|| invalid("invalid agy prompt id"))?;
                let session = wire::parse_session_id(&params)
                    .map_err(|_| invalid("invalid agy conversation"))?;
                let conversation = Uuid::parse_str(&session)
                    .ok()
                    .filter(|value| !value.is_nil())
                    .ok_or_else(|| invalid("invalid agy conversation id"))?;
                if admitted
                    .replace((entry.span.start, rpc_id, session, conversation))
                    .is_some()
                {
                    return Err(invalid("duplicate admitted agy prompt"));
                }
            }
            Record::Accepted { action, .. } if action.key == action_key => {
                return Err(invalid("agy prompt lacks admission intent"));
            }
            Record::Exit { .. } => relay_exit = true,
            Record::Seal => relay_seal = true,
            _ => {}
        }
    }
    let Some((start, id, session, conversation)) = admitted else {
        return Ok((None, relay_seal || (relay_ended && relay_exit)));
    };

    let mut cursor = Prefix::open(dir, header)?;
    let mut session_output = SessionOutput::new(&session);
    let mut written = None;
    let mut exited = false;
    let mut terminal = None;
    let mut active = false;
    while let Some(entry) = cursor.next_until(end)? {
        if entry.span.start == start {
            active = true;
        }
        match &entry.record {
            Record::WriteResult {
                accepted_start,
                complete,
            } if *accepted_start == start => {
                if written.replace(*complete).is_some() {
                    return Err(invalid("duplicate agy prompt write result"));
                }
            }
            Record::Accepted { action, .. } if entry.span.start != start => {
                if let Some(Inbound::Request {
                    id: other_id,
                    method,
                    params,
                }) = rpc::parse(&action.raw)
                {
                    if other_id.as_u64() == Some(id)
                        || (active
                            && terminal.is_none()
                            && method == "session/prompt"
                            && params["sessionId"] == session)
                    {
                        return Err(invalid("ambiguous agy prompt ownership"));
                    }
                    if method == "session/prompt" {
                        continue;
                    }
                }
            }
            Record::Inbound { raw } => {
                if let Some(Inbound::Response {
                    id: response_id,
                    outcome,
                }) = rpc::parse(raw)
                    && response_id == id
                    && active
                {
                    let stop = match outcome {
                        Ok(result) => RecordedTerminal::Stop(wire::parse_stop_reason(&result)),
                        Err(_) => RecordedTerminal::Refused,
                    };
                    if terminal.replace((entry.span.end, stop)).is_some() {
                        return Err(invalid("duplicate agy prompt response"));
                    }
                    session_output.observe(&entry);
                    continue;
                }
            }
            Record::Exit { .. } if active => exited = true,
            Record::Seal if terminal.is_none() && active => {
                terminal = Some((entry.span.end, RecordedTerminal::Exited));
            }
            _ => {}
        }
        if terminal.is_none() {
            session_output.observe(&entry);
        }
    }
    if terminal.is_none() && exited && relay_ended {
        terminal = Some((end, RecordedTerminal::Exited));
    }
    if !matches!(terminal, Some((_, RecordedTerminal::Exited))) {
        match written {
            Some(true) => {}
            Some(false) => return Err(invalid("agy prompt write not confirmed")),
            None => return Ok((None, false)),
        }
    }
    let output = session_output.turn;
    Ok((
        Some(RecordedPrompt {
            conversation,
            start,
            rpc_id: id,
            session,
            terminal,
            output: if written == Some(true) {
                output
            } else {
                TurnOutput::default()
            },
            key,
            execution_nonce: header.execution_nonce,
        }),
        false,
    ))
}
