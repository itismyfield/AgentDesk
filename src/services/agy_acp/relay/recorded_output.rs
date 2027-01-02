use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Outcome, Phase, SessionOutput, StopReason, TurnOutput};
type Question = (Value, String, Value);
pub(in super::super) type PermissionFrames = BTreeMap<u64, Question>;
use crate::services::agy_acp::relay::{
    Controller, Direction, Entry, Header, Prefix, Record, invalid, journal,
    steering::{Steered, steered},
};
use crate::services::agy_acp::{
    dialect::Dialect,
    rpc::{self, Inbound},
    turn_outcome::{
        INLINE_MEDIA, PromptBaseline, TurnFailure, answer_retry_tool_blocked, prompt_failure,
    },
    wire::{self, SessionUpdate},
};
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{
    TranscriptSource, TurnKey, TurnLease, active, archived_clear, known_inputs, survey,
};

const REFUSAL: &str = "\n권한을 확인할 수 없어 요청을 거절했어요.\n";

type Replies = BTreeMap<u64, Reply>;

struct Reply {
    cause: u64,
    question: Question,
    retry: bool,
    denied: bool,
    timed_out: bool,
}

fn finish_reply(
    replies: &mut Replies,
    pending: &mut PermissionFrames,
    start: u64,
    unsent: bool,
) -> (bool, bool) {
    let Some(reply) = replies.remove(&start) else {
        return (false, false);
    };
    if unsent && reply.retry {
        pending.insert(reply.cause, reply.question);
    }
    (!unsent && reply.denied, !unsent && reply.timed_out)
}

fn reply_notice(
    dialect: Dialect,
    method: &str,
    params: &Value,
    action: &journal::Action,
    session: &str,
) -> Option<String> {
    let reply: Value = serde_json::from_slice(&action.raw).ok()?;
    let result = &reply["result"];
    match method {
        "session/request_permission"
            if action.expired() || result["outcome"]["outcome"] == "cancelled" =>
        {
            Some(REFUSAL.into())
        }
        "elicitation/create"
            if wire::opens_link(params) && (action.expired() || result["action"] == "cancel") =>
        {
            Some(REFUSAL.into())
        }
        "elicitation/create" if result["action"] == "cancel" && params["sessionId"] == session => {
            let why = if dialect.questions(params).is_some() {
                "이 질문의 답을 받지 못해 양식을 취소했어요. 필요하면 대화에서 다시 물어보도록 요청해 주세요."
            } else {
                "이 질문은 카드로 답할 수 없어 양식을 취소했어요. 비밀번호, 로그인, 결제가 필요하면 실행 컴퓨터에서 직접 해 주세요. 그 밖의 질문은 대화에서 다시 물어보도록 요청해 주세요."
            };
            let message = params["message"]
                .as_str()
                .filter(|s| s.chars().count() <= 900)
                .map(super::notice_text)
                .map(|text| format!("\n{text}"))
                .unwrap_or_default();
            Some(format!("\n{why}{message}\n"))
        }
        _ => None,
    }
}

impl Record {
    pub(in crate::services::agy_acp::relay) fn cancels(&self, session: Option<&str>) -> bool {
        matches!(self, Self::Accepted{action,..} if action.direction==Direction::Notification && session.is_some() && matches!(rpc::parse(&action.raw),Some(Inbound::Notification{method,params}) if method=="session/cancel" && params["sessionId"].as_str()==session))
    }
}

pub fn prompt_intent(key: TurnKey) -> Value {
    json!({"kind": "foreground_prompt", "destination": key.destination, "id": key.id, "nonce": key.nonce})
}

pub(in crate::services::agy_acp::relay) const ROUTINE_ANSWER_RETRY_PROMPT: &str = "방금 마지막 답변을 만드는 중 오류가 났어요. 도구나 명령을 다시 실행하지 말고, 이미 이 대화에서 확인하고 처리한 결과만 바탕으로 최종 답변만 작성해 주세요.";

pub(in crate::services::agy_acp::relay) fn answer_retry_intent(key: TurnKey) -> Value {
    json!({"kind": "routine_answer_retry", "destination": key.destination, "id": key.id, "nonce": key.nonce})
}

pub(in crate::services::agy_acp::relay) fn session_start_intent(
    key: TurnKey,
    context_lost: bool,
    pairs: usize,
) -> Value {
    let kind = if context_lost {
        "resume_context_lost"
    } else {
        "recent_context_restored"
    };
    let mut body =
        json!({"kind": kind, "destination": key.destination, "id": key.id, "nonce": key.nonce});
    if pairs > 0 {
        body["recovery_pairs"] = json!(pairs);
    }
    body
}

impl wire::SystemHash {
    pub(in crate::services::agy_acp::relay) fn record(&self, intent: &mut Value) {
        if let Some(full) = self.full {
            intent["system_hash"] = full.to_string().into();
            if !self.sections.is_empty() {
                intent["system_sections"] = json!(self.sections);
            }
        }
    }
}

pub(in crate::services::agy_acp::relay) fn system_intent(
    body: &Value,
) -> Option<(TurnKey, wire::SystemHash)> {
    let mut body = body.clone();
    take_baseline(&mut body);
    let hash = wire::SystemHash {
        full: Some(blake3::Hash::from_hex(body.get("system_hash")?.as_str()?).ok()?),
        sections: body
            .get("system_sections")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .ok()?
            .unwrap_or_default(),
    };
    let key = serde_json::from_value(body.clone()).ok()?;
    let mut expected = prompt_intent(key);
    hash.record(&mut expected);
    (body == expected).then_some((key, hash))
}

fn take_baseline(body: &mut Value) -> Option<PromptBaseline> {
    serde_json::from_value(body.as_object_mut()?.remove("baseline")?).ok()
}

pub(crate) const UNSENT: &str = "prompt_unsent";

fn prompt_text(params: &Value) -> String {
    let text = params["prompt"][0]["text"].as_str();
    text.unwrap_or_default().to_owned()
}

pub fn prompt_action(key: TurnKey) -> String {
    format!("foreground-prompt:{}", key.nonce)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedTerminal {
    Stop(StopReason),
    Refused,
    Exited,
}

pub fn transcript_start(source: &TranscriptSource) -> Option<chrono::DateTime<chrono::Utc>> {
    source
        .started_at
        .parse()
        .ok()
        .or_else(|| crate::services::turn_summary_line::quota::legacy_started(&source.started_at))
}

pub type AnswerTimes = (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>);

pub struct RecordedPrompt {
    eligible: bool,
    rpc_error: Option<rpc::RpcError>,
    baseline: Option<PromptBaseline>,
    pub failure: Option<TurnFailure>,
    pub answer_retry: bool,
    pub retry_tool_attempted: bool,
    pub followup: bool,
    pub compact: bool,
    pub conversation: Uuid,
    pub start: u64,
    pub(in crate::services::agy_acp::relay) instruction: Option<u64>,
    pub(in crate::services::agy_acp::relay) rpc_id: u64,
    pub session: String,
    pub terminal: Option<(u64, RecordedTerminal)>,
    pub terminal_at: Option<chrono::DateTime<chrono::Utc>>,
    pub output: TurnOutput,
    pub text: String,
    pub steered: BTreeSet<u64>,
    pub stopped_inputs: BTreeSet<u64>,
    last_generation: u64,
    pub screen_pending: Option<Vec<u64>>,
    pub unproven: BTreeMap<u64, String>,
    pub declined: BTreeMap<u64, String>,
    pub accepted_ms: Option<i64>,
    launched_ms: Option<i64>,
    pub parent_action: Option<String>,
    pub unconfirmed: bool,
    explicit_stop: Option<bool>,
    cleared: bool,
    permission_denied: bool,
    pub(in crate::services::agy_acp::relay) permission_timeout: bool,
    pub context_lost: bool,
    pub recovery_pairs: usize,
    key: TurnKey,
    execution_nonce: Uuid,
}

impl RecordedPrompt {
    pub fn background(&self) -> bool {
        self.key.is_autonomous(self.execution_nonce) && self.output.screen_inputs.is_empty()
    }

    pub fn closing(
        &self,
        root: &Path,
        own: Option<TranscriptSource>,
    ) -> Result<(Option<AnswerTimes>, bool, Option<TranscriptSource>), StoreError> {
        let sent = own.as_ref().and_then(transcript_start);
        let dated = sent.is_some() || self.key.is_autonomous(self.execution_nonce);
        let started = self
            .launched_ms
            .or(self.accepted_ms)
            .and_then(chrono::DateTime::from_timestamp_millis)
            .or(sent);
        let ended = self
            .terminal_at
            .or_else(|| sent.map(|_| chrono::Utc::now()));
        let times = started.zip(ended).filter(|(start, end)| start <= end);
        let parent = self.parent_action.as_ref();
        let source = match own {
            None => survey(root, self.key.destination.get())?
                .into_iter()
                .filter(|state| parent.is_none_or(|id| *id == prompt_action(state.lease().key)))
                .filter_map(|state| state.live)
                .filter(|live| live.execution_nonce == self.execution_nonce)
                .find_map(|live| live.transcript),
            own => own,
        };
        Ok((times, dated, source))
    }

    pub fn permission_timeout(&self) -> bool {
        self.permission_timeout
            && !self.explicit_stop.unwrap_or(self.permission_denied)
            && matches!(
                self.terminal,
                Some((_, RecordedTerminal::Stop(StopReason::Cancelled)))
            )
    }

    pub fn user_stopped(&self) -> bool {
        self.explicit_stop == Some(true)
            && matches!(
                self.terminal,
                Some((_, RecordedTerminal::Stop(StopReason::Cancelled)))
            )
    }

    pub fn interruption(&self) -> Option<Outcome> {
        if self.retry_tool_attempted {
            return None;
        }
        let denied = match &self.terminal.as_ref()?.1 {
            RecordedTerminal::Stop(StopReason::Cancelled) => self.permission_denied,
            RecordedTerminal::Exited => false,
            _ => return None,
        };
        Some(if self.explicit_stop.unwrap_or(denied) {
            Outcome::Cancelled
        } else {
            Outcome::Interrupted
        })
    }

    pub fn should_retry_routine_answer(&self) -> bool {
        if self.answer_retry
            || self.followup
            || self.compact
            || self.user_stopped()
            || self.permission_denied
            || self.permission_timeout
            || self.unconfirmed
        {
            return false;
        }
        let Some((_, terminal)) = &self.terminal else {
            return false;
        };
        match (terminal, &self.failure) {
            (RecordedTerminal::Exited, _) | (RecordedTerminal::Stop(StopReason::Cancelled), _) => {
                false
            }
            (_, Some(failure)) => failure.retryable_routine_answer(),
            (RecordedTerminal::Refused, None) => true,
            (RecordedTerminal::Stop(stop), None) if stop.completed() => {
                self.output.final_answer_text().trim().is_empty()
            }
            _ => false,
        }
    }

    pub fn claude_model_missing(&self) -> bool {
        self.output.dialect == Dialect::Claude
            && matches!(&self.rpc_error, Some(e) if e.exact && e.data["errorKind"] == "model_not_found")
    }

    pub(in crate::services::agy_acp::relay) fn begun(
        (key, execution_nonce): (TurnKey, Uuid),
        (conversation, session): (Uuid, String),
        (start, rpc_id): (u64, u64),
    ) -> Self {
        Self {
            eligible: false,
            rpc_error: None,
            baseline: None,
            failure: None,
            answer_retry: false,
            retry_tool_attempted: false,
            followup: false,
            compact: false,
            conversation,
            start,
            instruction: None,
            rpc_id,
            session,
            terminal: None,
            terminal_at: None,
            output: TurnOutput::default(),
            text: String::new(),
            steered: BTreeSet::new(),
            stopped_inputs: BTreeSet::new(),
            last_generation: 0,
            screen_pending: None,
            unproven: BTreeMap::new(),
            declined: BTreeMap::new(),
            accepted_ms: None,
            launched_ms: None,
            parent_action: None,
            unconfirmed: false,
            explicit_stop: None,
            cleared: false,
            permission_denied: false,
            permission_timeout: false,
            context_lost: false,
            recovery_pairs: 0,
            key,
            execution_nonce,
        }
    }

    fn media_intent(&self, trajectory: bool) -> Value {
        let mut body = prompt_intent(self.key);
        body["kind"] = json!("inline_media_recovery");
        if trajectory {
            body["trajectory"] = json!({"rpc_id":self.rpc_id,"conversation":self.conversation});
        }
        body
    }

    fn classify(&mut self) {
        if self.retry_tool_attempted && self.terminal.is_some() {
            self.failure = Some(answer_retry_tool_blocked());
            return;
        }
        let result = match (&self.terminal, &self.rpc_error) {
            (Some((_, RecordedTerminal::Stop(stop))), _) => Ok(stop),
            (Some((_, RecordedTerminal::Refused)), Some(error)) => Err(error),
            _ => return,
        };
        self.failure = prompt_failure(
            self.output.dialect,
            &self.session,
            self.baseline.as_ref(),
            result,
            self.terminal_at,
            Some(self.output.final_answer_text()),
        );
    }

    fn recovery_intent(&self) -> Option<Value> {
        let failure = self.failure.as_ref().filter(|_| self.eligible)?;
        if failure.code.as_deref() != Some(INLINE_MEDIA) || !failure.retryable {
            return None;
        }
        let stopped = matches!(self.terminal, Some((_, RecordedTerminal::Stop(_))));
        Some(self.media_intent(stopped))
    }

    pub fn ownership(&self) -> (TurnKey, Uuid) {
        (self.key, self.execution_nonce)
    }

    pub fn completed(&self) -> bool {
        matches!(&self.terminal, Some((_, RecordedTerminal::Stop(stop))) if stop.completed())
    }

    pub fn read_for_recovery(
        dir: &Path,
        header: &Header,
        key: TurnKey,
        relay_ended: bool,
    ) -> std::io::Result<(Option<Self>, bool)> {
        let ended = relay_ended && journal::exited(dir)?;
        Ok(PromptReader::read(None, dir, header, key, ended)?.into_result())
    }

    pub async fn hold_if_unadmitted(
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
                    if matches!(entry.record, Record::Accepted { action, .. } if action.key == accepted) { return Ok(true) }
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
    intent: Option<(u64, u64, TurnKey)>,
    session_start: Option<(u64, u64, bool, usize)>,
    media_intent: Option<(u64, u64)>,
    retry_intent: Option<(u64, u64)>,
    baseline: Option<PromptBaseline>,
    recovered: bool,
    retried: bool,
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
                session_start: None,
                media_intent: None,
                retry_intent: None,
                baseline: None,
                recovered: false,
                retried: false,
                active: None,
                exited: false,
                sealed: false,
                ready: false,
            },
        };
        let end = reader.prefix.durable_end()?;
        reader.swap_output();
        let action_key = prompt_action(key);
        let media_key = format!("{action_key}:media");
        let retry_key = format!("{action_key}:answer-retry");
        while let Some(mut entry) = reader.prefix.next_until(end)? {
            let baseline = match &mut entry.record {
                Record::Intent { body, .. } => take_baseline(body),
                _ => None,
            };
            match &entry.record {
                Record::Intent { epoch, body }
                    if reader.active.as_ref().is_some_and(|(p, _)| {
                        body["kind"] == "routine_answer_retry"
                            && *body == answer_retry_intent(p.key)
                    }) =>
                {
                    if reader
                        .retry_intent
                        .replace((entry.span.start, *epoch))
                        .is_some()
                    {
                        return Err(invalid("invalid answer retry intent"));
                    }
                    reader.baseline = baseline;
                }
                Record::Intent { epoch, body }
                    if reader.active.as_ref().is_some_and(|(p, _)| {
                        body["kind"] == "inline_media_recovery"
                            && *body == p.media_intent(body.get("trajectory").is_some())
                    }) =>
                {
                    if body.get("trajectory").is_some()
                        && let Some((_, fold)) = &mut reader.active
                    {
                        fold.media = matches!(
                            fold.stopped(),
                            Some((_,RecordedTerminal::Stop(ref stop))) if stop.completed()
                        );
                    }
                    if reader
                        .media_intent
                        .replace((entry.span.start, *epoch))
                        .is_some()
                    {
                        return Err(invalid("invalid media recovery intent"));
                    }
                    reader.baseline = baseline;
                }
                Record::Intent { epoch, body }
                    if matches!(
                        body["kind"].as_str(),
                        Some(
                            "resume_context_lost" | "recent_context_restored" | "foreground_prompt"
                        )
                    ) =>
                {
                    let Ok(owner) = serde_json::from_value::<TurnKey>(body.clone()) else {
                        continue;
                    };
                    if (owner.destination, owner.nonce) != (key.destination, key.nonce) {
                        if let Some((prompt, _)) = &mut reader.active {
                            prompt.baseline = None;
                        }
                        continue;
                    }
                    let pairs = body["recovery_pairs"]
                        .as_u64()
                        .and_then(|value| usize::try_from(value).ok())
                        .unwrap_or_default();
                    let context_lost = body["kind"] == "resume_context_lost";
                    if *body == session_start_intent(owner, context_lost, pairs)
                        && reader
                            .session_start
                            .replace((entry.span.start, *epoch, context_lost, pairs))
                            .is_some()
                    {
                        return Err(invalid("duplicate agy session start notice"));
                    }
                    if body["kind"] == "foreground_prompt"
                        && (*body == prompt_intent(owner)
                            || system_intent(body).is_some_and(|(k, _)| k == owner))
                        && reader
                            .intent
                            .replace((entry.span.start, *epoch, owner))
                            .is_some()
                    {
                        return Err(invalid("duplicate agy prompt intent"));
                    }
                    reader.baseline = baseline;
                }
                Record::Accepted { epoch, action }
                    if action.key == retry_key
                        || action.key == media_key
                        || reader
                            .intent
                            .is_some_and(|(start, e, _)| (start, e) == (action.cause, *epoch)) =>
                {
                    let Some(Inbound::Request { id, method, params }) = rpc::parse(&action.raw)
                    else {
                        return Err(invalid("invalid admitted agy prompt request"));
                    };
                    let rpc_id = id
                        .as_u64()
                        .ok_or_else(|| invalid("invalid agy prompt id"))?;
                    let session = wire::parse_session_id(&params)
                        .map_err(|_| invalid("invalid agy conversation"))?;
                    let conversation = Uuid::parse_str(&session)
                        .ok()
                        .filter(|v| !v.is_nil())
                        .ok_or_else(|| invalid("invalid agy conversation id"))?;
                    let retry = action.key == retry_key;
                    let media = action.key == media_key;
                    let Some((start, owner, key)) = reader.intent else {
                        return Err(invalid("agy prompt lacks admission intent"));
                    };
                    let recovery = reader
                        .session_start
                        .filter(|(marker, written, ..)| *marker < start && *written == owner);
                    if action.direction != Direction::Request
                        || action.rpc_id.as_ref() != Some(&id)
                        || method != "session/prompt"
                        || if retry {
                            Some((action.cause, *epoch)) != reader.retry_intent
                                || reader.retried
                                || reader.sealed
                                || reader.exited
                                || !reader.active.as_ref().is_some_and(|(p, f)| {
                                    f.written == Some(true)
                                        && f.stopped().is_some()
                                        && rpc_id > p.rpc_id
                                        && conversation == p.conversation
                                        && session == p.session
                                })
                        } else if media {
                            Some((action.cause, *epoch)) != reader.media_intent
                                || reader.recovered
                                || reader.sealed
                                || reader.exited
                                || !reader.active.as_ref().is_some_and(|(p, f)| {
                                    f.recoverable()
                                        && f.written == Some(true)
                                        && rpc_id > p.rpc_id
                                        && conversation != p.conversation
                                })
                        } else {
                            action.key != action_key || reader.active.is_some()
                        }
                    {
                        return Err(invalid("invalid admitted agy prompt"));
                    }
                    if retry {
                        if let Some((prompt, fold)) = &mut reader.active {
                            prompt.start = entry.span.start;
                            prompt.rpc_id = rpc_id;
                            prompt.baseline = reader.baseline.take();
                            prompt.terminal = None;
                            prompt.terminal_at = None;
                            prompt.rpc_error = None;
                            prompt.failure = None;
                            prompt.answer_retry = true;
                            prompt.retry_tool_attempted = false;
                            prompt.permission_denied = false;
                            prompt.permission_timeout = false;
                            prompt.output.dialect = fold.session.turn.dialect;
                            *fold = Fold {
                                session: std::mem::take(&mut fold.session),
                                covered: std::mem::take(&mut fold.covered),
                                effects: fold.effects,
                                ..Fold::default()
                            };
                        }
                        reader.retried = true;
                    } else {
                        let mut fold = Fold {
                            session: SessionOutput::new(session.clone()),
                            ..Fold::default()
                        };
                        let mut prompt = RecordedPrompt {
                            text: prompt_text(&params),
                            accepted_ms: entry.observed_ms,
                            baseline: reader.baseline.take(),
                            compact: params["prompt"]
                                == json!([{"type": "text", "text": "/compact"}]),
                            context_lost: recovery.is_some_and(|(_, _, lost, _)| lost),
                            recovery_pairs: recovery.map_or(0, |(.., pairs)| pairs),
                            ..RecordedPrompt::begun(
                                (key, header.execution_nonce),
                                (conversation, session),
                                (entry.span.start, rpc_id),
                            )
                        };
                        reader.prefix.replay_before(entry.span.start, |earlier| {
                            if let Record::Accepted { epoch: of, action } = &earlier.record
                                && of == epoch
                                && action.direction == Direction::Request
                            {
                                prompt.launched_ms = prompt.launched_ms.or(earlier.observed_ms);
                            }
                            fold.observe(&mut prompt, &earlier)
                        })?;
                        prompt.output.dialect = fold.session.turn.dialect;
                        reader.recovered |= media;
                        reader.active = Some((prompt, fold));
                    }
                }
                Record::Accepted { action, .. } if action.key == action_key => {
                    return Err(invalid("agy prompt lacks admission intent"));
                }
                Record::Exit { .. } => reader.exited = true,
                Record::Seal => reader.sealed = true,
                _ => {}
            }
            if let Some((prompt, fold)) = &mut reader.active {
                if !fold.frozen {
                    if let Some((parent, next)) = timer_key(&entry)
                        && parent == prompt.key
                        && fold.parkable(&fold.session.turn)
                    {
                        if parent == key {
                            use Steered::{Declined, Refused};
                            prompt.steered.extend(
                                fold.members
                                    .values()
                                    .filter(|s| s.written == Some(true))
                                    .filter(|s| !matches!(s.result, Some(Declined | Refused)))
                                    .map(|s| s.message),
                            );
                            fold.finish(entry.span.end);
                        } else {
                            prompt.key = next;
                            prompt.baseline = None;
                            prompt.followup = true;
                            prompt.instruction = None;
                            prompt.steered.clear();
                            prompt.stopped_inputs.clear();
                            prompt.context_lost = false;
                            prompt.recovery_pairs = 0;
                            fold.session.reset_turn();
                        }
                    } else if prompt.followup
                        && fold.listening()
                        && matches!(&entry.record,Record::Accepted{action,..} if action.key.starts_with("foreground-prompt:") && action.key!=action_key)
                    {
                        fold.finish(entry.span.start);
                    } else {
                        fold.observe(prompt, &entry)?;
                    }
                }
            }
        }
        if let Some((prompt, fold)) = &mut reader.active {
            let ended = fold
                .ended
                .or((relay_ended && fold.listening()).then_some(end));
            prompt.terminal = match (fold.stopped(), ended) {
                (Some((seq, stop)), Some(ended)) => Some((seq.max(ended), stop)),
                (terminal, None) if !fold.members.values().any(Steering::open) => terminal,
                (None, Some(ended)) => Some((ended, RecordedTerminal::Exited)),
                _ => None,
            };
            if prompt.user_stopped() {
                let early = !prompt.cleared;
                let cancelled = |m: &&mut Steering| m.cancelled.is_some_and(|late| late || early);
                for member in fold.members.values_mut().filter(cancelled) {
                    member.result = Some(Steered::Joined);
                    member.confirm(prompt, fold.session.turn.dialect);
                }
            }
            reader.ready = prompt.key == key
                && match (&prompt.terminal, fold.written) {
                    _ if fold.unsent && !relay_ended => return Err(invalid(UNSENT)),
                    (Some((_, RecordedTerminal::Exited)), _) | (_, Some(true)) => true,
                    (_, Some(false)) => return Err(invalid("agy prompt write not confirmed")),
                    (_, None) => false,
                };
            if fold.written == Some(true) && !prompt.followup {
                prompt.instruction.get_or_insert(prompt.start);
            }
            prompt.unconfirmed = matches!(prompt.terminal, Some((_, RecordedTerminal::Exited)))
                && fold.written != Some(true)
                && !fold.unsent;
            prompt.eligible = !prompt.followup
                && !prompt.answer_retry
                && !fold.effects
                && fold.covered.is_empty()
                && !reader.exited
                && !reader.sealed
                && reader.media_intent.is_none();
        } else if relay_ended && reader.exited {
            reader.sealed = true;
        }
        reader.swap_output();
        if let Some((prompt, _)) = &mut reader.active {
            prompt.classify();
        }
        Ok(reader)
    }

    pub(in crate::services::agy_acp::relay) fn recovery_intent(&self) -> Option<Value> {
        self.active.as_ref()?.0.recovery_intent()
    }

    fn swap_output(&mut self) {
        if let Some((prompt, fold)) = &mut self.active
            && fold.written == Some(true)
        {
            std::mem::swap(&mut prompt.output, &mut fold.session.turn);
        }
    }

    pub(in crate::services::agy_acp::relay) fn commands(&self) -> (PermissionFrames, bool, u64) {
        self.active
            .as_ref()
            .map(|(p, f)| {
                let after = f.members.values().map(|s| s.start).max().unwrap_or(p.start);
                (f.pending.clone(), f.cancelling, after)
            })
            .unwrap_or_default()
    }

    pub(in crate::services::agy_acp::relay) fn caught_up(
        &mut self,
        dir: &Path,
    ) -> std::io::Result<bool> {
        Ok(!self.prefix.changed(dir)? && self.prefix.durable_end()? == self.end())
    }

    pub(in crate::services::agy_acp::relay) fn parkable(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(p, f)| self.ready && p.terminal.is_none() && f.parkable(&p.output))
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
    unsent: bool,
    foreground: Option<(u64, RecordedTerminal)>,
    exited: bool,
    ended: Option<u64>,
    needs: BTreeMap<u64, (u64, u64)>,
    members: BTreeMap<u64, Steering>,
    covered: BTreeSet<u64>,
    media: bool,
    effects: bool,
    frozen: bool,
    cancelling: bool,
    cancel: Option<(u64, u64, bool, bool)>,
    replies: Replies,
    pending: PermissionFrames,
}

impl Fold {
    fn finish(&mut self, end: u64) {
        self.foreground = Some((end, RecordedTerminal::Stop(super::StopReason::EndTurn)));
        self.members.clear();
        self.frozen = true;
    }

    fn stopped(&self) -> Option<(u64, RecordedTerminal)> {
        let (seq, stop) = self.foreground.clone()?;
        let cancelled = matches!(stop, RecordedTerminal::Stop(_))
            && self
                .members
                .values()
                .any(|member| member.cancelled == Some(true));
        Some(match cancelled {
            true => (seq, RecordedTerminal::Stop(StopReason::Cancelled)),
            false => (seq, stop),
        })
    }

    fn listening(&self) -> bool {
        self.foreground.is_none() || self.members.values().any(Steering::open)
    }

    fn parkable(&self, output: &TurnOutput) -> bool {
        self.written == Some(true)
            && !self.frozen
            && !self.exited
            && self.ended.is_none()
            && !self.cancelling
            && self.replies.is_empty()
            && self.pending.is_empty()
            && self.needs.is_empty()
            && self.listening()
            && self.members.values().all(|s| s.written.is_some())
            && output.timer_ready()
    }

    fn recoverable(&self) -> bool {
        self.media && !self.effects && self.covered.is_empty()
    }

    fn observe(&mut self, prompt: &mut RecordedPrompt, entry: &Entry) -> std::io::Result<()> {
        let (start, id, key) = (prompt.start, prompt.rpc_id, prompt.key);
        let active = entry.span.start >= start;
        if active && entry.record.cancels(Some(&prompt.session)) {
            self.effects = true;
            self.cancelling = true;
            if let Record::Accepted { epoch, action } = &entry.record
                && let Some((at, owner, explicit, clear)) = self.cancel.take()
                && (*epoch, action.cause) == (owner, at)
                && (action.key == format!("cancel:{}", prompt_action(key))
                    || action.key == format!("cancel:{}:answer-retry", prompt_action(key)))
            {
                prompt.explicit_stop = Some(explicit);
                prompt.cleared = clear;
            }
        }
        let open = self.written.is_none() || self.listening();
        if !active || !open {
            if !active {
                self.session.observe_entry(entry, Phase::History);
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
            Record::Intent { epoch, body }
                if body["kind"] == "recorded_cancel" && body["prompt"] == id =>
            {
                self.cancel = body
                    .get("explicit")
                    .map_or(Some(true), Value::as_bool)
                    .map(|v| (entry.span.start, *epoch, v, body["clear"] == true));
            }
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
                unsent,
            } if *accepted_start == start => {
                if self.written.replace(*complete).is_some() {
                    return Err(invalid("duplicate agy prompt write result"));
                }
                self.unsent = *unsent;
            }
            Record::WriteResult {
                accepted_start,
                complete,
                unsent,
            } => {
                if *complete || *unsent {
                    let (denied, timed_out) = finish_reply(
                        &mut self.replies,
                        &mut self.pending,
                        *accepted_start,
                        *unsent,
                    );
                    prompt.permission_denied |= denied;
                    prompt.permission_timeout |= timed_out;
                }
                if let Some(member) = self
                    .members
                    .values_mut()
                    .find(|member| member.start == *accepted_start)
                {
                    if member.written.replace(*complete).is_some() {
                        return Err(invalid("duplicate agy steering write result"));
                    }
                    member.confirm(prompt, self.session.turn.dialect);
                }
            }
            Record::Accepted { epoch, action } if entry.span.start != start => {
                if action.direction == Direction::Response
                    && let Some((id, method, params)) = self.pending.remove(&action.cause)
                {
                    if action.rpc_id.as_ref() != Some(&id)
                        || action.dedup_key() != format!("reply:{}", action.cause)
                    {
                        return Err(invalid("agy recovered reply changed its cause"));
                    }
                    use crate::services::agent_protocol::choice::ChoiceRequest;
                    let denied = if wire::asks_permission(&method, &params)
                        && params["sessionId"] == prompt.session
                        && let ChoiceRequest::Approval { deny: Some(id), .. } =
                            wire::approval(&params)
                        && let Ok(reply) = serde_json::from_slice::<Value>(&action.raw)
                    {
                        !action.expired()
                            && reply["result"] == wire::approval_outcome(&params, Some(&id))
                    } else {
                        false
                    };
                    if !prompt.answer_retry
                        && let Some(notice) = reply_notice(
                            self.session.turn.dialect,
                            &method,
                            &params,
                            action,
                            &prompt.session,
                        )
                    {
                        self.session.turn.body.push_str(&notice);
                    }
                    self.replies.insert(
                        entry.span.start,
                        Reply {
                            cause: action.cause,
                            retry: action.is_choice() && wire::plan_exit(&params).is_none(),
                            question: (id, method, params),
                            denied,
                            timed_out: action.expired(),
                        },
                    );
                }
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
                    if matches!(method.as_str(), "session/prompt" | "_session/steering")
                        && params["sessionId"] == prompt.session
                    {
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
                                cancelled: None,
                                text: prompt_text(&params),
                            },
                        );
                    }
                }
            }
            Record::Inbound {
                raw, terminal_at, ..
            } => {
                let inbound = rpc::parse(raw);
                self.effects |= match &inbound {
                    Some(Inbound::Request { id, method, params }) => {
                        if prompt.answer_retry
                            && wire::asks_permission(method, params)
                            && params["sessionId"] == prompt.session
                        {
                            prompt.retry_tool_attempted = true;
                        }
                        self.pending.insert(
                            entry.span.start,
                            (
                                id.clone(),
                                method.clone(),
                                self.session
                                    .request_params(params.clone(), entry.observed_ms),
                            ),
                        );
                        true
                    }
                    Some(Inbound::Notification { method, params }) => {
                        if method == "$/cancel_request" {
                            self.replies
                                .retain(|_, reply| reply.question.0 != params["requestId"]);
                            self.pending
                                .retain(|_, (id, _, _)| *id != params["requestId"]);
                        }
                        method == "session/update"
                            && wire::session_update(params, &prompt.session).is_some_and(|update| {
                                let output = &self.session.turn;
                                if match &update {
                                    SessionUpdate::Text(t, _) | SessionUpdate::Thought(t) => {
                                        !t.is_empty()
                                    }
                                    SessionUpdate::Tool(call) => {
                                        if prompt.answer_retry
                                            && call["sessionUpdate"] == "tool_call"
                                        {
                                            prompt.retry_tool_attempted = true;
                                        }
                                        call["sessionUpdate"] == "tool_call"
                                            || !call["toolCallId"]
                                                .as_str()
                                                .is_some_and(|id| output.open_tools.contains(id))
                                    }
                                    SessionUpdate::Subagent(_)
                                        if prompt.answer_retry
                                            && output.dialect == Dialect::Codex =>
                                    {
                                        prompt.retry_tool_attempted = true;
                                        false
                                    }
                                    _ => false,
                                } {
                                    prompt.stopped_inputs.clear();
                                    prompt.last_generation = entry.span.start;
                                }
                                update.is_progress(output.dialect)
                            })
                    }
                    _ => false,
                };
                let dialect = self.session.turn.dialect;
                if let Some(Inbound::Response {
                    id: response_id,
                    outcome,
                }) = inbound
                    && (response_id == id || self.members.contains_key(&response_id))
                    && (dialect.streams() && response_id != id
                        || serde_json::from_slice(raw)
                            .is_ok_and(|frame| rpc::exact_prompt_terminal(&frame)))
                {
                    prompt.terminal_at = terminal_at.or(prompt.terminal_at);
                    if response_id == id {
                        let stop = match outcome {
                            Ok(result) => RecordedTerminal::Stop(wire::parse_stop_reason(&result)),
                            Err(error) if dialect.streams() && rpc::process_exit(&error, raw) => {
                                RecordedTerminal::Exited
                            }
                            Err(_) if prompt.explicit_stop == Some(true) && !prompt.cleared => {
                                RecordedTerminal::Stop(StopReason::Cancelled)
                            }
                            Err(error) => {
                                self.media = crate::services::agy_acp::turn_outcome::media_failure(
                                    &error.message,
                                    false,
                                )
                                .is_some();
                                prompt.rpc_error = Some(error);
                                RecordedTerminal::Refused
                            }
                        };
                        if self.foreground.replace((entry.span.end, stop)).is_some() {
                            return Err(invalid("duplicate agy prompt response"));
                        }
                    } else if let Some(member) = self.members.get_mut(&response_id) {
                        let cancelled = !dialect.streams()
                            && outcome.as_ref().is_ok_and(|reply| {
                                wire::parse_stop_reason(reply) == StopReason::Cancelled
                            });
                        member.cancelled =
                            cancelled.then_some(self.cancelling || self.foreground.is_some());
                        let answer = match &outcome {
                            _ if dialect.streams() => steered(&outcome),
                            Ok(reply) if wire::parse_stop_reason(reply).completed() => {
                                Steered::Started
                            }
                            _ => Steered::Refused,
                        };
                        if member.result.replace(answer).is_some() {
                            return Err(invalid("duplicate agy steering response"));
                        }
                        member.confirm(prompt, dialect);
                    }
                }
            }
            Record::Exit { .. } => self.exited = true,
            Record::Seal => self.ended = Some(entry.span.end),
            _ => {}
        }
        let phase = if prompt.explicit_stop == Some(true) {
            Phase::AfterStop
        } else {
            Phase::Live
        };
        self.session.observe_entry(entry, phase);
        if !self.listening()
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
    result: Option<Steered>,
    cancelled: Option<bool>,
    text: String,
}

impl Steering {
    fn confirm(&self, prompt: &mut RecordedPrompt, dialect: Dialect) {
        let answer = self.result.filter(|_| self.written == Some(true));
        if matches!(answer, Some(Steered::Joined)) && self.start > prompt.last_generation {
            prompt.stopped_inputs.insert(self.message);
        }
        let texts = match answer {
            Some(Steered::Joined) if dialect == Dialect::Codex => &mut prompt.unproven,
            Some(Steered::Declined) => &mut prompt.declined,
            Some(Steered::Joined | Steered::Started) => {
                prompt.steered.insert(self.message);
                prompt.instruction = prompt.instruction.max(Some(self.start));
                return;
            }
            _ => return,
        };
        texts.insert(self.message, self.text.clone());
    }

    fn open(&self) -> bool {
        self.written.is_none() || (self.written == Some(true) && self.result.is_none())
    }
}

pub(in crate::services::agy_acp::relay) const AUTONOMOUS_STOP: &str = "autonomous_stop";
const OVER: RecordedTerminal = RecordedTerminal::Stop(StopReason::EndTurn);

pub struct Segments {
    prefix: Prefix,
    destination: NonZeroU64,
    execution: Uuid,
    session: SessionOutput<'static>,
    pub requests: BTreeSet<u64>,
    turn_task: bool,
    ends_with: Option<String>,
    stopping: bool,
    pub unanswered: PermissionFrames,
    replies: Replies,
    pub(crate) last_input: u64,
    pub foreground: Option<(String, u64)>,
    pub current: Option<RecordedPrompt>,
    pub closed: VecDeque<RecordedPrompt>,
    pub ended: bool,
}

impl Segments {
    pub fn open(dir: &Path, header: &Header) -> std::io::Result<Self> {
        Ok(Self {
            prefix: Prefix::open(dir, header)?,
            destination: NonZeroU64::new(header.destination)
                .ok_or_else(|| invalid("agy relay names no destination"))?,
            execution: header.execution_nonce,
            session: SessionOutput::default(),
            requests: BTreeSet::new(),
            turn_task: false,
            ends_with: None,
            stopping: false,
            unanswered: PermissionFrames::new(),
            replies: Replies::new(),
            last_input: 0,
            foreground: None,
            current: None,
            closed: VecDeque::new(),
            ended: false,
        })
    }

    pub(crate) fn session(&self) -> &str {
        &self.session.session
    }

    pub(crate) fn dialect(&self) -> Dialect {
        let active = self.current.as_ref().map(|p| &p.output);
        active.unwrap_or(&self.session.turn).dialect
    }

    pub fn position(&self) -> u64 {
        self.prefix.position()
    }

    pub fn advance(&mut self, relay_gone: bool) -> std::io::Result<()> {
        self.advance_observed(relay_gone, None)
    }

    pub fn advance_observed(
        &mut self,
        relay_gone: bool,
        observed_ms: Option<i64>,
    ) -> std::io::Result<()> {
        let end = self.prefix.durable_end()?;
        self.swap_output();
        while let Some(entry) = self.prefix.next_until(end)? {
            self.fold(&entry, observed_ms)?;
        }
        if relay_gone && !self.ended {
            self.finish(end, None);
        }
        self.swap_output();
        Ok(())
    }

    fn swap_output(&mut self) {
        if let Some(segment) = &mut self.current {
            std::mem::swap(&mut segment.output, &mut self.session.turn);
        }
    }

    fn close(&mut self, end: u64, terminal: RecordedTerminal, observed_ms: Option<i64>) {
        self.swap_output();
        if let Some(mut segment) = self.current.take() {
            segment.terminal = Some((end, terminal));
            segment.terminal_at = observed_ms.and_then(chrono::DateTime::from_timestamp_millis);
            self.session.turn.claude_quota = segment.output.claude_quota;
            self.session.autonomous = false;
            self.closed.push_back(segment);
        }
    }

    fn finish(&mut self, end: u64, observed_ms: Option<i64>) {
        let terminal = if self.stopping {
            RecordedTerminal::Stop(StopReason::Cancelled)
        } else {
            RecordedTerminal::Exited
        };
        self.close(end, terminal, observed_ms);
        self.ended = true;
    }

    fn start(&mut self, entry: &Entry) {
        let at = entry.span.start;
        self.session.begin_autonomous();
        let conversation = Uuid::parse_str(self.session()).unwrap_or_default();
        let key = TurnKey::autonomous(self.destination, self.execution, at);
        let mut segment = RecordedPrompt::begun(
            (key, self.execution),
            (conversation, self.session().to_owned()),
            (at, 0),
        );
        segment.accepted_ms = entry.observed_ms;
        segment.parent_action = self.foreground.as_ref().map(|(action, _)| action.clone());
        segment.output.dialect = self.session.turn.dialect;
        self.current = Some(segment);
    }

    fn resting(&self) -> bool {
        self.current.is_none() && self.foreground.is_some() && self.requests.is_empty()
    }

    fn opens(&self, params: &Value) -> bool {
        self.resting() && self.session.opens_reply(params)
    }

    pub fn holds_background(&self) -> bool {
        !self.ended && !self.session.open_tasks.is_empty()
    }

    fn fold(&mut self, entry: &Entry, observed_ms: Option<i64>) -> std::io::Result<()> {
        let mut over = false;
        match &entry.record {
            Record::Intent { body, .. } if body["kind"] == AUTONOMOUS_STOP => self.stopping = true,
            Record::WriteResult {
                accepted_start,
                unsent,
                ..
            } => {
                finish_reply(
                    &mut self.replies,
                    &mut self.unanswered,
                    *accepted_start,
                    *unsent,
                );
            }
            Record::Accepted { action, .. } if action.direction == Direction::Response => {
                if let Some((id, method, params)) = self.unanswered.remove(&action.cause) {
                    if action.is_choice() && !action.expired() && wire::plan_exit(&params).is_none()
                    {
                        self.replies.insert(
                            entry.span.start,
                            Reply {
                                cause: action.cause,
                                question: (id, method, params),
                                retry: true,
                                denied: false,
                                timed_out: false,
                            },
                        );
                    } else if let Some(notice) =
                        reply_notice(self.dialect(), &method, &params, action, self.session())
                        && self.requests.is_empty()
                        && self.foreground.is_some()
                    {
                        if self.current.is_none() {
                            self.start(entry);
                            over = true;
                        }
                        self.session.turn.body.push_str(&notice);
                    }
                }
            }
            Record::Accepted { action, .. }
                if action.key.starts_with("foreground-prompt:")
                    || action.key.starts_with("steering-prompt:") =>
            {
                let request = action.rpc_id.as_ref().and_then(Value::as_u64);
                let request = request.ok_or_else(|| invalid("invalid agy prompt id"))?;
                self.requests.insert(request);
                self.last_input = entry.span.start;
                if action.key.starts_with("foreground-prompt:") {
                    self.close(entry.span.start, OVER, entry.observed_ms);
                    self.stopping = false;
                    self.foreground = Some((action.key.clone(), request));
                    self.adopt(&action.raw, entry.span.start)?;
                }
            }
            Record::Inbound { raw, .. } => match rpc::parse(raw) {
                Some(Inbound::Request { id, method, params }) => {
                    self.unanswered.insert(
                        entry.span.start,
                        (
                            id,
                            method,
                            self.session.request_params(params, entry.observed_ms),
                        ),
                    );
                }
                Some(Inbound::Response { id, .. }) => {
                    self.requests.remove(&id);
                }
                Some(Inbound::Notification { method, params }) if method == "$/cancel_request" => {
                    self.replies
                        .retain(|_, reply| reply.question.0 != params["requestId"]);
                    self.unanswered
                        .retain(|_, (id, _, _)| *id != params["requestId"]);
                }
                Some(Inbound::Notification { method, params })
                    if method == "session/update"
                        && (self.session.turn.dialect != Dialect::Codex
                            || params["sessionId"] == self.session()) =>
                {
                    let (dialect, update) = (self.session.turn.dialect, &params["update"]);
                    let call = update["toolCallId"].as_str();
                    let reported = self.resting()
                        && !dialect.speaks_after_task()
                        && self.session.ends_command(update);
                    if reported {
                        self.start(entry);
                        self.ends_with = call
                            .filter(|_| update["state"] != "stopped")
                            .map(str::to_owned);
                    }
                    if self.opens(&params) {
                        self.start(entry);
                        self.ends_with = call
                            .filter(|_| wire::starts_compaction(update))
                            .map(str::to_owned);
                        if let Some(segment) = &mut self.current {
                            segment.followup = self.ends_with.is_some();
                        }
                    }
                    over = match dialect.turn_task(update) {
                        Some(open) => {
                            self.turn_task = open;
                            !open
                        }
                        None => !self.turn_task && dialect.turn_over(update),
                    };
                    over |= reported && self.ends_with.is_none();
                    over |= self.ends_with.is_some()
                        && self.ends_with.as_deref() == call
                        && wire::tool_open(false, update["status"].as_str()) == Some(false);
                }
                _ => {}
            },
            Record::Seal => self.finish(entry.span.end, entry.observed_ms),
            _ => {}
        }
        let phase = if self.current.is_none() {
            Phase::History
        } else {
            Phase::Live
        };
        self.session.observe_entry(entry, phase);
        if over {
            self.close(entry.span.end, OVER, entry.observed_ms.or(observed_ms));
        }
        Ok(())
    }

    fn adopt(&mut self, raw: &[u8], start: u64) -> std::io::Result<()> {
        let frame: Value = serde_json::from_slice(raw)?;
        let session = frame["params"]["sessionId"].as_str().unwrap_or_default();
        if session == self.session() {
            return Ok(());
        }
        let mut output = SessionOutput::new(session.to_owned());
        self.prefix.replay_before(start, |earlier| {
            output.observe_entry(&earlier, Phase::History);
            Ok(())
        })?;
        self.session = output;
        Ok(())
    }
}

pub(in crate::services::agy_acp::relay) fn timer_key(entry: &Entry) -> Option<(TurnKey, TurnKey)> {
    let Record::Intent { body, .. } = &entry.record else {
        return None;
    };
    if body["kind"] != "timer_parked" || body["at"].as_u64() != Some(entry.span.start) {
        return None;
    }
    let parent: TurnKey = serde_json::from_value(body.clone()).ok()?;
    let id = NonZeroU64::new(body["next"].as_u64()?)
        .filter(|v| v.get() >= SYNTHETIC_KEY_BASE && *v != parent.id)?;
    Some((parent, TurnKey { id, ..parent }))
}

fn timer_segments(dir: &Path, header: &Header) -> std::io::Result<Vec<TurnKey>> {
    let mut prefix = Prefix::open(dir, header)?;
    let end = prefix.durable_end()?;
    let mut result = Vec::new();
    while let Some(entry) = prefix.next_until(end)? {
        let Some((_, next)) = timer_key(&entry) else {
            continue;
        };
        let reader = PromptReader::read(None, dir, header, next, false)?;
        if reader.ready
            && reader.active.is_some_and(|(p, f)| {
                p.followup && (p.output.progress > 0 || !f.pending.is_empty())
            })
        {
            result.push(next);
        }
    }
    Ok(result)
}

type CachedTimers = (Uuid, u64, Vec<TurnKey>);

pub fn pending_timer(
    root: &Path,
    dir: &Path,
    header: &Header,
) -> Result<Option<TurnLease>, String> {
    static CACHE: Mutex<BTreeMap<u64, CachedTimers>> = Mutex::new(BTreeMap::new());
    let end = Prefix::open(dir, header)
        .and_then(|mut p| p.durable_end())
        .map_err(|e| e.to_string())?;
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let cached = cache()
        .get(&header.destination)
        .filter(|(log, size, _)| (*log, *size) == (header.log_id, end))
        .cloned();
    let keys = match cached {
        Some((_, _, keys)) => keys,
        None => {
            let keys = timer_segments(dir, header).map_err(|e| e.to_string())?;
            cache().insert(header.destination, (header.log_id, end, keys.clone()));
            keys
        }
    };
    if keys.is_empty() {
        return Ok(None);
    }
    let states = active(root, header.destination).map_err(|e| format!("{e:?}"))?;
    let mut settled = std::collections::HashSet::new();
    let mut pending = None;
    for key in keys {
        let cleared = states
            .iter()
            .any(|s| s.cleared() && s.lease().key.nonce == key.nonce)
            || archived_clear(root, key).map_err(|e| format!("{e:?}"))?;
        if cleared {
            settled.insert(key);
            continue;
        }
        let exact = known_inputs(root, header.destination, key.id).map_err(|e| format!("{e:?}"))?;
        if let Some(state) = exact
            .iter()
            .find(|s| s.is_terminal() && s.lease().key == key)
        {
            if !state.unsent_failure() {
                settled.insert(key);
            }
            continue;
        }
        pending = Some(TurnLease {
            key,
            revision: NonZeroU64::MIN,
        });
        break;
    }
    if !settled.is_empty()
        && let Some((log, size, keys)) = cache().get_mut(&header.destination)
        && (*log, *size) == (header.log_id, end)
    {
        keys.retain(|key| !settled.contains(key));
    }
    Ok(pending)
}
