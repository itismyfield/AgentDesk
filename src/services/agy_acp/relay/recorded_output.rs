use std::collections::{BTreeMap, BTreeSet};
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

fn before_output(turn: &TurnOutput) -> bool {
    turn.body.is_empty() && turn.activity.is_empty() && turn.tools.is_empty()
}

pub enum RecordedTerminal {
    Stop(StopReason),
    Refused,
    Exited,
}

pub struct RecordedPrompt {
    pub(in crate::services::agy_acp::relay) recoverable_media: bool,
    pub conversation: Uuid,
    pub start: u64,
    pub(in crate::services::agy_acp::relay) rpc_id: u64,
    pub(in crate::services::agy_acp::relay) session: String,
    pub terminal: Option<(u64, RecordedTerminal)>,
    pub output: TurnOutput,
    pub(crate) steered: BTreeSet<u64>,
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
                let accepted = prompt_action(key);
                while let Some(entry) = prefix.next_until(end)? {
                    match entry.record {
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
    let mut recovery_body = intent_body.clone();
    recovery_body["kind"] = json!("inline_media_recovery");
    let recovery_key = format!("{action_key}:media");
    let mut recovery_intent = None;
    let mut recovery = None;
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
            Record::Intent { epoch, body } if body == recovery_body => {
                if admitted.is_none()
                    || recovery_intent.replace((entry.span.start, epoch)).is_some()
                {
                    return Err(invalid("invalid media recovery intent"));
                }
            }
            Record::Accepted { epoch, action } if action.key == recovery_key => {
                let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw) else {
                    return Err(invalid("invalid media recovery request"));
                };
                if Some((action.cause, epoch)) != recovery_intent
                    || recovery.is_some()
                    || method != "session/prompt"
                    || action.direction != Direction::Request
                    || action.rpc_id.as_ref() != Some(&id)
                    || relay_seal
                    || relay_exit
                {
                    return Err(invalid("invalid media recovery admission"));
                }
                let session = wire::parse_session_id(&params)
                    .map_err(|_| invalid("invalid recovery selector"))?;
                let conversation = Uuid::parse_str(&session)
                    .ok()
                    .filter(|v| !v.is_nil())
                    .ok_or_else(|| invalid("invalid recovery session"))?;
                recovery = Some((
                    entry.span.start,
                    id.as_u64().ok_or_else(|| invalid("invalid recovery id"))?,
                    session,
                    conversation,
                ));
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
    let (mut start, mut id, mut session, mut conversation) = (start, id, session, conversation);
    let mut media = false;
    let mut effects = false;
    let initial = session.clone();
    let mut replacement = recovery.as_ref().map(|r| SessionOutput::new(&r.2));
    let mut session_output = SessionOutput::new(&initial);
    let mut written = None;
    let mut foreground = None;
    let mut exited = false;
    let mut ended = None;
    let mut active = false;
    let mut needs = BTreeMap::new();
    let mut members = BTreeMap::<u64, Steering>::new();
    let mut covered = BTreeSet::new();
    while let Some(entry) = cursor.next_until(end)? {
        if let Some((next, rpc, fresh, uuid)) = &recovery
            && *next == entry.span.start
        {
            if !media
                || effects
                || written != Some(true)
                || !covered.is_empty()
                || *rpc <= id
                || *uuid == conversation
                || !before_output(&session_output.turn)
            {
                return Err(invalid("unsafe media recovery"));
            }
            start = *next;
            id = *rpc;
            session.clone_from(fresh);
            conversation = *uuid;
            session_output = replacement
                .take()
                .ok_or_else(|| invalid("missing recovery selector"))?;
            written = None;
            foreground = None;
            media = false;
        } else if let Some(output) = &mut replacement {
            output.observe_config(&entry);
        }
        if entry.span.start == start {
            active = true;
        }
        if active
            && let Record::Accepted { action, .. } = &entry.record
            && action.direction == Direction::Notification
            && let Some(Inbound::Notification { method, params }) = rpc::parse(&action.raw)
            && method == "session/cancel"
            && params["sessionId"] == session
        {
            effects = true;
        }
        let open =
            foreground.is_none() || written.is_none() || members.values().any(Steering::open);
        if !active || !open {
            if !active {
                session_output.observe_config(&entry);
            }
            if let Record::Accepted { action, .. } = &entry.record
                && action
                    .key
                    .starts_with(&format!("steering-prompt:{}:", key.nonce))
            {
                return Err(invalid("agy steering action passed a closed turn"));
            }
            continue;
        }
        match &entry.record {
            Record::Intent { epoch, body } if body["kind"] == "steering_prompt" => {
                if let Some(message) = body["message"].as_u64()
                    && *body == crate::services::agy_acp::relay::steering::intent(key, message)
                {
                    if message == 0 || message == key.id.get() || !covered.insert(message) {
                        return Err(invalid("duplicate agy steering intent"));
                    }
                    needs.insert(entry.span.start, (*epoch, message));
                }
            }
            Record::WriteResult {
                accepted_start,
                complete,
            } if *accepted_start == start => {
                if written.replace(*complete).is_some() {
                    return Err(invalid("duplicate agy prompt write result"));
                }
            }
            Record::WriteResult {
                accepted_start,
                complete,
            } => {
                if let Some(member) = members
                    .values_mut()
                    .find(|member| member.start == *accepted_start)
                    && member.written.replace(*complete).is_some()
                {
                    return Err(invalid("duplicate agy steering write result"));
                }
            }
            Record::Accepted { epoch, action } if entry.span.start != start => {
                if let Some(Inbound::Request {
                    id: other_id,
                    method,
                    params,
                }) = rpc::parse(&action.raw)
                {
                    if other_id.as_u64() == Some(id)
                        || members.contains_key(&other_id.as_u64().unwrap_or(0))
                    {
                        return Err(invalid("duplicate agy prompt id"));
                    }
                    if method == "session/prompt" && params["sessionId"] == session {
                        let Some((expected_epoch, message)) = needs.remove(&action.cause) else {
                            return Err(invalid("ambiguous agy prompt ownership"));
                        };
                        let member =
                            crate::db::turns::discord_turn_id(key.destination.get(), message);
                        if *epoch != expected_epoch
                            || action.key
                                != crate::services::agy_acp::relay::steering::action_key(
                                    key, message,
                                )
                            || action.direction != Direction::Request
                            || action.rpc_id.as_ref() != Some(&other_id)
                            || action.members.as_slice() != std::slice::from_ref(&member)
                        {
                            return Err(invalid("invalid agy steering receipt"));
                        }
                        let rpc_id = other_id
                            .as_u64()
                            .filter(|id| *id > 0)
                            .ok_or_else(|| invalid("invalid agy steering id"))?;
                        members.insert(
                            rpc_id,
                            Steering {
                                message,
                                start: entry.span.start,
                                written: None,
                                result: None,
                            },
                        );
                    }
                }
            }
            Record::Inbound { raw } => {
                let inbound = rpc::parse(raw);
                effects |= matches!(&inbound, Some(Inbound::Request { .. }));
                if let Some(Inbound::Response {
                    id: response_id,
                    outcome,
                }) = inbound
                {
                    if response_id == id {
                        let stop = match outcome {
                            Ok(result) => RecordedTerminal::Stop(wire::parse_stop_reason(&result)),
                            Err(error) => {
                                media = crate::services::agy_acp::turn_outcome::media_failure(
                                    &error.message,
                                    false,
                                )
                                .is_some();
                                RecordedTerminal::Refused
                            }
                        };
                        if foreground.replace((entry.span.end, stop)).is_some() {
                            return Err(invalid("duplicate agy prompt response"));
                        }
                    } else if let Some(member) = members.get_mut(&response_id) {
                        let ok = outcome.is_ok_and(|reply| {
                            matches!(
                                wire::parse_stop_reason(&reply),
                                StopReason::EndTurn
                                    | StopReason::MaxTokens
                                    | StopReason::MaxTurnRequests
                            )
                        });
                        if member.result.replace(ok).is_some() {
                            return Err(invalid("duplicate agy steering response"));
                        }
                    }
                }
            }
            Record::Exit { .. } => exited = true,
            Record::Seal => ended = Some(entry.span.end),
            _ => {}
        }
        session_output.observe(&entry);
        if foreground.is_some()
            && !members.values().any(Steering::open)
            && let Some((seq, _)) = foreground.as_mut()
        {
            *seq = entry.span.end;
        }
    }
    let ended = ended.or_else(|| (exited && relay_ended).then_some(end));
    let terminal = match (foreground, ended) {
        (Some((seq, terminal)), Some(ended)) => Some((seq.max(ended), terminal)),
        (terminal, None) if !members.values().any(Steering::open) => terminal,
        (None, Some(ended)) => Some((ended, RecordedTerminal::Exited)),
        _ => None,
    };
    if !matches!(terminal, Some((_, RecordedTerminal::Exited))) {
        match written {
            Some(true) => {}
            Some(false) => return Err(invalid("agy prompt write not confirmed")),
            None => return Ok((None, false)),
        }
    }
    let steered = members
        .into_values()
        .filter_map(|member| {
            (member.written == Some(true) && member.result == Some(true)).then_some(member.message)
        })
        .collect();
    Ok((
        Some(RecordedPrompt {
            recoverable_media: media
                && !effects
                && !relay_exit
                && !relay_seal
                && recovery_intent.is_none()
                && covered.is_empty()
                && before_output(&session_output.turn),
            conversation,
            start,
            rpc_id: id,
            terminal,
            output: if written == Some(true) {
                session_output.turn
            } else {
                TurnOutput::default()
            },
            session,
            steered,
            key,
            execution_nonce: header.execution_nonce,
        }),
        false,
    ))
}

struct Steering {
    message: u64,
    start: u64,
    written: Option<bool>,
    result: Option<bool>,
}

impl Steering {
    fn open(&self) -> bool {
        self.written.is_none() || (self.written == Some(true) && self.result.is_none())
    }
}
