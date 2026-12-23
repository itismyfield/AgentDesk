use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::{SessionOutput, StopReason, TurnOutput};
use crate::services::agy_acp::relay::{
    Controller, Direction, Entry, Header, Prefix, Record, invalid,
};
use crate::services::agy_acp::{
    rpc::{self, Inbound},
    wire,
};
use crate::services::tui_o::store::agy_delivery::TurnKey;

pub fn prompt_intent(key: TurnKey) -> Value {
    json!({"kind": "foreground_prompt", "destination": key.destination, "id": key.id, "nonce": key.nonce})
}

pub(in crate::services::agy_acp::relay) fn context_loss_intent(
    key: TurnKey,
    pairs: usize,
) -> Value {
    let mut body = json!({"kind": "resume_context_lost", "destination": key.destination, "id": key.id, "nonce": key.nonce});
    if pairs > 0 {
        body["recovery_pairs"] = json!(pairs);
    }
    body
}

pub(in crate::services::agy_acp::relay) fn system_intent(
    body: &Value,
) -> Option<(TurnKey, blake3::Hash)> {
    let hash = blake3::Hash::from_hex(body.get("system_hash")?.as_str()?).ok()?;
    let key = serde_json::from_value(body.clone()).ok()?;
    let mut expected = prompt_intent(key);
    expected["system_hash"] = hash.to_string().into();
    (*body == expected).then_some((key, hash))
}

pub fn prompt_action(key: TurnKey) -> String {
    format!("foreground-prompt:{}", key.nonce)
}

#[derive(Clone)]
pub enum RecordedTerminal {
    Stop(StopReason),
    Refused,
    Exited,
}

pub struct RecordedPrompt {
    eligible: bool,
    rpc_media: Option<String>,
    pub conversation: Uuid,
    pub start: u64,
    pub(in crate::services::agy_acp::relay) rpc_id: u64,
    pub(in crate::services::agy_acp::relay) session: String,
    pub terminal: Option<(u64, RecordedTerminal)>,
    pub(crate) terminal_at: Option<chrono::DateTime<chrono::Utc>>,
    pub output: TurnOutput,
    pub(crate) steered: BTreeSet<u64>,
    pub(crate) context_lost: bool,
    pub(crate) recovery_pairs: usize,
    key: TurnKey,
    execution_nonce: Uuid,
}

impl RecordedPrompt {
    fn media_intent(&self, trajectory: bool) -> Value {
        let mut body = prompt_intent(self.key);
        body["kind"] = json!("inline_media_recovery");
        if trajectory {
            body["trajectory"] = json!({"rpc_id":self.rpc_id,"conversation":self.conversation});
        }
        body
    }

    pub(in crate::services::agy_acp::relay) fn recovery_intent(
        &self,
        baseline: Option<&crate::services::agy_acp::turn_outcome::PromptBaseline>,
    ) -> Option<Value> {
        use crate::services::agy_acp::turn_outcome::{INLINE_MEDIA, prompt_failure};
        if !self.eligible {
            return None;
        }
        let result = match &self.terminal.as_ref()?.1 {
            RecordedTerminal::Stop(stop) => Ok(stop),
            RecordedTerminal::Refused => Err(self.rpc_media.as_deref()?),
            RecordedTerminal::Exited => return None,
        };
        let failure = prompt_failure(baseline, result)?;
        if failure.code.as_deref() != Some(INLINE_MEDIA) || !failure.retryable {
            return None;
        }
        Some(self.media_intent(result.is_ok()))
    }

    pub(crate) fn ownership(&self) -> (TurnKey, Uuid) {
        (self.key, self.execution_nonce)
    }

    pub(crate) fn read_for_recovery(
        dir: &Path,
        header: &Header,
        key: TurnKey,
        relay_ended: bool,
    ) -> std::io::Result<(Option<Self>, bool)> {
        Ok(PromptReader::read(None, dir, header, key, relay_ended)?.into_result())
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
    RecordedPrompt::read_for_recovery(dir, header, key, false).map(|(prompt, _)| prompt)
}

pub(in crate::services::agy_acp::relay) struct PromptReader {
    prefix: Prefix,
    key: TurnKey,
    header: Header,
    intent: Option<(u64, u64)>,
    context_loss: Option<(u64, u64, usize)>,
    media_intent: Option<(u64, u64)>,
    recovered: bool,
    active: Option<(RecordedPrompt, Fold)>,
    exited: bool,
    sealed: bool,
    ready: bool,
}

impl PromptReader {
    pub(in crate::services::agy_acp::relay) fn read(
        previous: Option<Self>,
        dir: &Path,
        header: &Header,
        key: TurnKey,
        relay_ended: bool,
    ) -> std::io::Result<Self> {
        if key.destination.get() != header.destination || key.nonce.is_nil() {
            return Err(invalid("agy prompt belongs to another destination"));
        }
        let mut reader = match previous {
            Some(reader)
                if reader.key == key
                    && &reader.header == header
                    && !reader.prefix.changed(dir)? =>
            {
                reader
            }
            _ => Self {
                prefix: Prefix::open(dir, header)?,
                key,
                header: header.clone(),
                intent: None,
                context_loss: None,
                media_intent: None,
                recovered: false,
                active: None,
                exited: false,
                sealed: false,
                ready: false,
            },
        };
        let end = reader.prefix.durable_end()?;
        reader.swap_output();
        let intent_body = prompt_intent(key);
        let action_key = prompt_action(key);
        let mut media_body = intent_body.clone();
        media_body["kind"] = json!("inline_media_recovery");
        let media_key = format!("{action_key}:media");
        while let Some(entry) = reader.prefix.next_until(end)? {
            match &entry.record {
                Record::Intent { epoch, body }
                    if *body == media_body
                        || reader.active.as_ref().is_some_and(|(p, _)| {
                            body.get("trajectory").is_some() && *body == p.media_intent(true)
                        }) =>
                {
                    if body.get("trajectory").is_some()
                        && let Some((_, fold)) = &mut reader.active
                    {
                        fold.media = matches!(
                            fold.foreground,
                            Some((
                                _,
                                RecordedTerminal::Stop(
                                    StopReason::EndTurn
                                        | StopReason::MaxTokens
                                        | StopReason::MaxTurnRequests
                                )
                            ))
                        );
                    }
                    if reader.active.is_none()
                        || reader
                            .media_intent
                            .replace((entry.span.start, *epoch))
                            .is_some()
                    {
                        return Err(invalid("invalid media recovery intent"));
                    }
                }
                Record::Accepted { epoch, action } if action.key == media_key => {
                    let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw)
                    else {
                        return Err(invalid("invalid media recovery request"));
                    };
                    let rpc_id = id.as_u64().ok_or_else(|| invalid("invalid recovery id"))?;
                    let session = wire::parse_session_id(&params)
                        .map_err(|_| invalid("invalid recovery selector"))?;
                    let conversation = Uuid::parse_str(&session)
                        .ok()
                        .filter(|value| !value.is_nil())
                        .ok_or_else(|| invalid("invalid recovery session"))?;
                    let Some((previous, fold)) = &reader.active else {
                        return Err(invalid("media recovery lacks a prompt"));
                    };
                    if Some((action.cause, *epoch)) != reader.media_intent
                        || reader.recovered
                        || method != "session/prompt"
                        || action.direction != Direction::Request
                        || action.rpc_id.as_ref() != Some(&id)
                        || reader.sealed
                        || reader.exited
                        || !fold.recoverable()
                        || fold.written != Some(true)
                        || rpc_id <= previous.rpc_id
                        || conversation == previous.conversation
                    {
                        return Err(invalid("unsafe media recovery"));
                    }
                    let mut fold = Fold {
                        session: SessionOutput::new(session.clone()),
                        ..Fold::default()
                    };
                    let mut prompt = RecordedPrompt {
                        eligible: false,
                        rpc_media: None,
                        conversation,
                        start: entry.span.start,
                        rpc_id,
                        session,
                        terminal: None,
                        terminal_at: None,
                        output: TurnOutput::default(),
                        steered: BTreeSet::new(),
                        context_lost: previous.context_lost,
                        recovery_pairs: previous.recovery_pairs,
                        key,
                        execution_nonce: header.execution_nonce,
                    };
                    reader.prefix.replay_before(entry.span.start, |earlier| {
                        fold.observe(&mut prompt, &earlier)
                    })?;
                    reader.recovered = true;
                    reader.active = Some((prompt, fold));
                }
                Record::Intent { epoch, body } if body["kind"] == "resume_context_lost" => {
                    let pairs = body["recovery_pairs"]
                        .as_u64()
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or_default();
                    if *body == context_loss_intent(key, pairs)
                        && reader
                            .context_loss
                            .replace((entry.span.start, *epoch, pairs))
                            .is_some()
                    {
                        return Err(invalid("duplicate agy resume context notice"));
                    }
                }
                Record::Intent { epoch, body }
                    if *body == intent_body
                        || system_intent(body).is_some_and(|(owner, _)| owner == key) =>
                {
                    if reader.intent.replace((entry.span.start, *epoch)).is_some() {
                        return Err(invalid("duplicate agy prompt intent"));
                    }
                }
                Record::Accepted { epoch, action }
                    if Some((action.cause, *epoch)) == reader.intent =>
                {
                    let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw)
                    else {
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
                    if reader.active.is_some() {
                        return Err(invalid("duplicate admitted agy prompt"));
                    }
                    let mut fold = Fold {
                        session: SessionOutput::new(session.clone()),
                        ..Fold::default()
                    };
                    let recovery = reader.context_loss.zip(reader.intent).filter(
                        |((marker, written, _), (start, owner))| marker < start && written == owner,
                    );
                    let mut prompt = RecordedPrompt {
                        eligible: false,
                        rpc_media: None,
                        conversation,
                        start: entry.span.start,
                        rpc_id,
                        session,
                        terminal: None,
                        terminal_at: None,
                        output: TurnOutput::default(),
                        steered: BTreeSet::new(),
                        context_lost: recovery.is_some(),
                        recovery_pairs: recovery.map_or(0, |((_, _, pairs), _)| pairs),
                        key,
                        execution_nonce: header.execution_nonce,
                    };
                    reader.prefix.replay_before(entry.span.start, |earlier| {
                        fold.observe(&mut prompt, &earlier)
                    })?;
                    reader.active = Some((prompt, fold));
                }
                Record::Accepted { action, .. } if action.key == action_key => {
                    return Err(invalid("agy prompt lacks admission intent"));
                }
                Record::Exit { .. } => reader.exited = true,
                Record::Seal => reader.sealed = true,
                _ => {}
            }
            if let Some((prompt, fold)) = &mut reader.active {
                fold.observe(prompt, &entry)?;
            }
        }
        if let Some((prompt, fold)) = &mut reader.active {
            let ended = fold
                .ended
                .or_else(|| (fold.exited && relay_ended).then_some(end));
            prompt.terminal = match (fold.foreground.clone(), ended) {
                (Some((seq, stop)), Some(ended)) => Some((seq.max(ended), stop)),
                (terminal, None) if !fold.members.values().any(Steering::open) => terminal,
                (None, Some(ended)) => Some((ended, RecordedTerminal::Exited)),
                _ => None,
            };
            reader.ready = match (&prompt.terminal, fold.written) {
                (Some((_, RecordedTerminal::Exited)), _) | (_, Some(true)) => true,
                (_, Some(false)) => return Err(invalid("agy prompt write not confirmed")),
                (_, None) => false,
            };
            prompt.eligible = !fold.effects
                && fold.covered.is_empty()
                && !reader.exited
                && !reader.sealed
                && reader.media_intent.is_none();
        } else if relay_ended && reader.exited {
            reader.sealed = true;
        }
        reader.swap_output();
        Ok(reader)
    }

    fn swap_output(&mut self) {
        if let Some((prompt, fold)) = &mut self.active
            && fold.written == Some(true)
        {
            std::mem::swap(&mut prompt.output, &mut fold.session.turn);
        }
    }

    pub(in crate::services::agy_acp::relay) fn end(&self) -> u64 {
        self.prefix.position()
    }

    pub(in crate::services::agy_acp::relay) fn admitted(&self) -> Option<&RecordedPrompt> {
        self.active.as_ref().map(|(prompt, _)| prompt)
    }

    pub(in crate::services::agy_acp::relay) fn write_confirmed(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(_, fold)| fold.written == Some(true))
    }

    pub(in crate::services::agy_acp::relay) fn prompt(&self) -> Option<&RecordedPrompt> {
        self.admitted().filter(|_| self.ready)
    }

    pub(in crate::services::agy_acp::relay) fn into_result(self) -> (Option<RecordedPrompt>, bool) {
        let empty = self.active.is_none() && self.sealed;
        (
            self.active.filter(|_| self.ready).map(|(prompt, _)| prompt),
            empty,
        )
    }
}

#[derive(Default)]
struct Fold {
    session: SessionOutput<'static>,
    written: Option<bool>,
    foreground: Option<(u64, RecordedTerminal)>,
    exited: bool,
    ended: Option<u64>,
    needs: BTreeMap<u64, (u64, u64)>,
    members: BTreeMap<u64, Steering>,
    covered: BTreeSet<u64>,
    media: bool,
    effects: bool,
}

impl Fold {
    fn recoverable(&self) -> bool {
        self.media && !self.effects && self.covered.is_empty()
    }

    fn observe(&mut self, prompt: &mut RecordedPrompt, entry: &Entry) -> std::io::Result<()> {
        let (start, id, key) = (prompt.start, prompt.rpc_id, prompt.key);
        let active = entry.span.start >= start;
        if active
            && let Record::Accepted { action, .. } = &entry.record
            && action.direction == Direction::Notification
            && let Some(Inbound::Notification { method, params }) = rpc::parse(&action.raw)
            && method == "session/cancel"
            && params["sessionId"] == prompt.session
        {
            self.effects = true;
        }
        let open = self.foreground.is_none()
            || self.written.is_none()
            || self.members.values().any(Steering::open);
        if !active || !open {
            if !active {
                self.session.observe_config(entry);
            }
            if let Record::Accepted { action, .. } = &entry.record
                && action
                    .key
                    .starts_with(&format!("steering-prompt:{}:", key.nonce))
            {
                return Err(invalid("agy steering action passed a closed turn"));
            }
            return Ok(());
        }
        match &entry.record {
            Record::Intent { epoch, body } if body["kind"] == "steering_prompt" => {
                if let Some(message) = body["message"].as_u64()
                    && *body == crate::services::agy_acp::relay::steering::intent(key, message)
                {
                    if message == 0 || message == key.id.get() || !self.covered.insert(message) {
                        return Err(invalid("duplicate agy steering intent"));
                    }
                    self.needs.insert(entry.span.start, (*epoch, message));
                }
            }
            Record::WriteResult {
                accepted_start,
                complete,
            } if *accepted_start == start => {
                if self.written.replace(*complete).is_some() {
                    return Err(invalid("duplicate agy prompt write result"));
                }
            }
            Record::WriteResult {
                accepted_start,
                complete,
            } => {
                if let Some(member) = self
                    .members
                    .values_mut()
                    .find(|member| member.start == *accepted_start)
                {
                    if member.written.replace(*complete).is_some() {
                        return Err(invalid("duplicate agy steering write result"));
                    }
                    member.confirm(&mut prompt.steered);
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
                        || self.members.contains_key(&other_id.as_u64().unwrap_or(0))
                    {
                        return Err(invalid("duplicate agy prompt id"));
                    }
                    if method == "session/prompt" && params["sessionId"] == prompt.session {
                        let Some((expected_epoch, message)) = self.needs.remove(&action.cause)
                        else {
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
                        self.members.insert(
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
            Record::Inbound { raw, terminal_at } => {
                let inbound = rpc::parse(raw);
                self.effects |= match &inbound {
                    Some(Inbound::Request { .. }) => true,
                    Some(Inbound::Notification { method, params }) => {
                        method == "session/update"
                            && wire::session_update(params, &prompt.session)
                                .is_some_and(|update| update.is_progress())
                    }
                    _ => false,
                };
                if let Some(Inbound::Response {
                    id: response_id,
                    outcome,
                }) = inbound
                    && (response_id == id || self.members.contains_key(&response_id))
                    && serde_json::from_slice(raw)
                        .is_ok_and(|frame| rpc::exact_prompt_terminal(&frame))
                {
                    prompt.terminal_at = *terminal_at;
                    if response_id == id {
                        let stop = match outcome {
                            Ok(result) => RecordedTerminal::Stop(wire::parse_stop_reason(&result)),
                            Err(error) => {
                                self.media = crate::services::agy_acp::turn_outcome::media_failure(
                                    &error.message,
                                    false,
                                )
                                .is_some();
                                prompt.rpc_media = self.media.then_some(error.message);
                                RecordedTerminal::Refused
                            }
                        };
                        if self.foreground.replace((entry.span.end, stop)).is_some() {
                            return Err(invalid("duplicate agy prompt response"));
                        }
                    } else if let Some(member) = self.members.get_mut(&response_id) {
                        let ok =
                            outcome.is_ok_and(|reply| wire::parse_stop_reason(&reply).completed());
                        if member.result.replace(ok).is_some() {
                            return Err(invalid("duplicate agy steering response"));
                        }
                        member.confirm(&mut prompt.steered);
                    }
                }
            }
            Record::Exit { .. } => self.exited = true,
            Record::Seal => self.ended = Some(entry.span.end),
            _ => {}
        }
        self.session.observe(entry);
        if self.foreground.is_some()
            && !self.members.values().any(Steering::open)
            && let Some((seq, _)) = self.foreground.as_mut()
        {
            *seq = entry.span.end;
        }
        Ok(())
    }
}
struct Steering {
    message: u64,
    start: u64,
    written: Option<bool>,
    result: Option<bool>,
}

impl Steering {
    fn confirm(&self, steered: &mut BTreeSet<u64>) {
        if self.written == Some(true) && self.result == Some(true) {
            steered.insert(self.message);
        }
    }

    fn open(&self) -> bool {
        self.written.is_none() || (self.written == Some(true) && self.result.is_none())
    }
}
