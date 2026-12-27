#[cfg(unix)]
pub mod autonomous;
#[cfg(unix)]
pub mod boot_recovery;
#[cfg(unix)]
mod live;
pub(crate) mod plan;
#[cfg(unix)]
mod translate;

#[cfg(unix)]
pub use live::{LatePort, LiveReplay, LiveTransport};

#[cfg(unix)]
mod producer;
#[cfg(unix)]
pub use producer::{
    ApprovedTurn, Placement, ProduceFailure, PromptHandedOff, can_reattach, footer_quota,
    official_ready, open_recorded, prepare_recorded, produce_recorded, recorded_conversation,
    recorded_resume_selector, replace_quiet,
};

#[cfg(unix)]
mod recovery;
#[cfg(unix)]
pub use recovery::{
    SettledInput, Unfinished, close_for_clear, custody_open, finish_live_recorded, finish_recorded,
    has_clear_work, idle_clear, idle_scan_complete, record_custody_scan, recover_custody,
    settled_input, unfinished, unfinished_all, wait_for_channel_writers,
};

use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::task::Poll;

pub use plan::{DONE_FOOTER, Piece, Plan, hash, hash_echo};

use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
use crate::services::agy_acp::protocol::tool_ended;
use crate::services::tui_o::alarm::UnconfirmedPost;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::payload::{echo_text, payload_sha256};
use crate::services::tui_o::repost::identity::{IDENTITY_VERSION, PieceKey, SPLIT_VERSION};
use crate::services::tui_o::repost::io::probe::evidence::{
    EvidenceScope, FIRST_PASS_AFTER, MATCHER_VERSION, RunScope,
};
use crate::services::tui_o::repost::io::probe::matcher::{AttributionSnapshot, ObservedMessage};
use crate::services::tui_o::repost::io::probe::{ProbeRead, ProbeSession, Progress as Pass};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::agy_delivery::{
    Attempt, HistoryFloor, Journal, Receipt, Recorded, Stage, State, TurnKey,
};
pub use crate::services::tui_o::store::agy_delivery::{QueueEvidence, TranscriptSource, TurnLease};
use crate::services::tui_o::store::{ChannelStore, StoreError};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    More,
    Complete,
    Held(String),
    UnconfirmedPost(UnconfirmedPost),
}

fn post_held(
    port: &impl Transport,
    gate: &OwnershipGate,
    epoch: u64,
    key: TurnKey,
    incident: UnconfirmedPost,
) -> Result<Progress, Error> {
    if let Some(router) = port.alarm_router() {
        gate.admit(|current| (current == epoch).then(|| router.agy_post(key, &incident)))
            .flatten()
            .ok_or(Error::Authority)?;
    }
    Ok(Progress::UnconfirmedPost(incident))
}

type LostPost = ((TurnKey, u64), u64, ProbeSession);

static LOST_POSTS: Mutex<Vec<LostPost>> = Mutex::new(Vec::new());

fn clear_post_alarm(port: &impl Transport, key: TurnKey, serial: Option<u64>) {
    LOST_POSTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|((turn, post), ..)| *turn != key || serial.is_some_and(|serial| serial != *post));
    if let Some(router) = port.alarm_router() {
        router.clear_agy_post(key, serial);
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Authority,
    Store(StoreError),
    Unconfirmed(String),
    PostEvidence {
        ambiguous: bool,
        reason: &'static str,
    },
}

impl From<StoreError> for Error {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

pub enum Post {
    Created(NonZeroU64),
    NotSent(String),
    Unknown(String),
}

pub struct Evidence {
    pub id: NonZeroU64,
    pub channel: u64,
    pub bot: u64,
    pub content: String,
}

pub trait Transport {
    fn bot(&self) -> Option<NonZeroU64>;

    fn alarm_router(&self) -> Option<crate::services::tui_o::alarm::AlarmRouter> {
        None
    }

    fn post(&self, channel: u64, piece: &Piece) -> impl Future<Output = Post> + Send;
    fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> impl Future<Output = Result<Vec<Evidence>, String>> + Send;
    fn check_history_access(&self, channel: u64)
    -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    SettleSession(Option<uuid::Uuid>, Option<crate::db::turns::TurnTokenUsage>),
    ReleaseLease,
}

fn transcript_start(source: &TranscriptSource) -> Option<chrono::DateTime<chrono::Utc>> {
    source
        .started_at
        .parse()
        .ok()
        .or_else(|| crate::services::turn_summary_line::quota::legacy_started(&source.started_at))
}

#[derive(Default)]
pub struct TranscriptMetadata<'a> {
    model: Option<&'a str>,
    events: Vec<SessionTranscriptEvent>,
}

impl<'a> TranscriptMetadata<'a> {
    fn recorded(recorded: &'a Recorded) -> Self {
        let mut events = Vec::new();
        for (i, span) in recorded.tool_spans.iter().enumerate() {
            let ordinal = span.ordinal.unwrap_or(i);
            let event = SessionTranscriptEvent {
                tool_name: Some(span.tool_name.clone()),
                span_id: Some(span.call_id.clone()),
                status: span.status.clone(),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
            };
            let result = tool_ended(span.status.as_deref()).then(|| {
                (
                    span.ended.unwrap_or((ordinal, u64::MAX)),
                    SessionTranscriptEvent {
                        kind: SessionTranscriptEventKind::ToolResult,
                        content: span
                            .exit_code
                            .map(|code| format!("exit code {code}"))
                            .unwrap_or_default(),
                        summary: span.status.clone(),
                        is_error: span.status.as_deref() == Some("failed"),
                        offset_ms: span
                            .offset_ms
                            .zip(span.exec_ms)
                            .and_then(|(at, elapsed)| at.checked_add(i64::try_from(elapsed).ok()?)),
                        ..event.clone()
                    },
                )
            });
            let call = SessionTranscriptEvent {
                offset_ms: span.offset_ms,
                exec_ms: span.exec_ms,
                summary: span.summary.clone(),
                ..event
            };
            events.push(((ordinal, u64::MAX), call));
            events.extend(result);
        }
        events.extend(recorded.thoughts.iter().map(|&ordinal| {
            (
                (ordinal, u64::MAX),
                SessionTranscriptEvent::redacted_thinking(),
            )
        }));
        events.sort_by_key(|(position, _)| *position);
        Self {
            model: recorded.model.as_deref(),
            events: events.into_iter().map(|(_, event)| event).collect(),
        }
    }

    pub fn events(
        self,
        outcome: crate::db::turns::TerminalOutcome,
        body: Option<&str>,
    ) -> Option<Vec<SessionTranscriptEvent>> {
        let body = body.filter(|text| text.chars().any(|c| c != '\0' && !c.is_whitespace()));
        let mut events = self.events;
        if events.is_empty() && body.is_none() {
            return None;
        }
        if outcome == crate::db::turns::TerminalOutcome::Completed
            && let Some(body) = body
        {
            events.push(SessionTranscriptEvent {
                content: body.to_owned(),
                model: self.model.map(str::to_owned),
                ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Result)
            });
        }
        Some(events)
    }
}

#[derive(Default)]
pub struct SteeredInputs {
    pub joined: std::collections::BTreeSet<u64>,
    pub refused: bool,
    pub unread: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Resuming,
    Resumed,
    Fresh,
}

#[cfg(unix)]
pub type EntryPlace<'a> = (&'a std::path::Path, Option<&'a std::path::Path>);

pub trait Projection {
    #[cfg(unix)]
    fn enter_conversation(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &str,
        _: EntryPlace<'_>,
        _: Entry,
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    #[cfg(unix)]
    fn conversation_ready(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    fn usage_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }

    fn recorded_prompt_ended(&self, _: TurnLease) {}

    #[cfg(unix)]
    fn steering(
        &self,
        _: &crate::services::agy_acp::relay::output::RecordedPrompt,
    ) -> impl Future<Output = Result<SteeredInputs, String>> + Send {
        std::future::ready(Ok(SteeredInputs::default()))
    }

    fn confirm_delivery(
        &self,
        _: TurnLease,
        _: (uuid::Uuid, &[String], Option<&TranscriptSource>),
        _: crate::db::turns::TerminalOutcome,
        _: Option<&str>,
        _: (&[u64], [u8; 32]),
        _: (
            Option<crate::db::turns::TurnTokenUsage>,
            TranscriptMetadata<'_>,
        ),
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    fn apply(
        &self,
        lease: TurnLease,
        effect: Effect,
    ) -> impl Future<Output = Result<(), String>> + Send;

    fn wake_queue(
        &self,
        lease: TurnLease,
    ) -> impl Future<Output = Result<QueueEvidence, String>> + Send;
}

pub(crate) struct Replay<'a> {
    gate: &'a OwnershipGate,
    epoch: u64,
    lease: TurnLease,
    plan: &'a Plan,
    journal: Journal<'a>,
}

impl<'a> Replay<'a> {
    pub(crate) fn open(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::open_journal(store, gate, epoch, plan, Some(lease))
    }

    pub(crate) fn recover(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::open_journal(store, gate, epoch, plan, None)
    }

    fn open_journal(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
        lease: Option<TurnLease>,
    ) -> Result<Self, Error> {
        Self::under_gate(gate, epoch, plan, || {
            Journal::open(store, plan.stamp(), lease)
        })
    }

    #[cfg(unix)]
    pub(super) fn recover_recorded(
        root: &std::path::Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::under_gate(gate, epoch, plan, || {
            Journal::open_recorded(root, plan.stamp())
        })
    }

    fn under_gate(
        gate: &'a OwnershipGate,
        epoch: u64,
        plan: &'a Plan,
        open: impl FnOnce() -> Result<Journal<'a>, StoreError>,
    ) -> Result<Self, Error> {
        let journal = gate
            .admit(|current| (current == epoch).then(open))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Self {
            gate,
            epoch,
            lease: journal.lease(),
            plan,
            journal,
        })
    }

    pub(crate) fn confirmed_bytes(&self) -> usize {
        let end = self.journal.state().receipts.len();
        self.plan.body[..end]
            .last()
            .map_or(0, |piece| piece.source.end)
    }

    pub(crate) async fn advance(
        &mut self,
        port: &(impl Transport + Sync),
        gate_lease: &impl super::DeliveryLease,
        projection: &impl Projection,
    ) -> Result<Progress, Error> {
        if self.gate.current().epoch() != Some(self.epoch) {
            return Err(Error::Authority);
        }
        let lease = self.lease;
        let state = self.journal.state();
        if !state.cards_settled() {
            return Ok(Progress::Held("agy activity remains in custody".into()));
        }
        let Some(bot) = port.bot().filter(|bot| {
            state
                .receipts
                .iter()
                .chain(&state.footer)
                .all(|receipt| receipt.bot == *bot)
        }) else {
            if matches!(
                state.attempt,
                Some(Attempt::HandedOff | Attempt::HandedOffWithHistory { .. })
            ) {
                return post_held(
                    port,
                    self.gate,
                    self.epoch,
                    lease.key,
                    UnconfirmedPost {
                        serial: state.receipts.len() as u64,
                        is_card: false,
                        ambiguous: false,
                        reason: "attempt_bot_unverified",
                    },
                );
            }
            let reason = if port.bot().is_none() {
                "agy delivery bot identity is missing"
            } else {
                "agy delivery bot differs from saved receipts"
            };
            return Ok(Progress::Held(reason.into()));
        };
        match state.ended {
            None => {
                let index = state.receipts.len();
                if let Some(piece) = self.plan.body.get(index) {
                    return self
                        .deliver(port, gate_lease, piece, index as u64, false, bot)
                        .await;
                }
                let next = if self.plan.footer.payload.is_empty() {
                    Stage::Settle
                } else {
                    Stage::Footer
                };
                self.commit(|state| state.ended = Some(next))
            }
            Some(Stage::Footer) => {
                let serial = self.plan.body.len() as u64;
                self.deliver(port, gate_lease, &self.plan.footer, serial, true, bot)
                    .await
            }
            Some(Stage::Settle) => {
                let plan = self.plan;
                let transcript = state.live.as_ref().and_then(|live| live.transcript.clone());
                let live = state
                    .live
                    .as_ref()
                    .map(|live| (live.execution_nonce, live.inputs.clone()));
                let execution = live.as_ref().map(|(execution, _)| *execution);
                let metadata = TranscriptMetadata::recorded(plan.stamp().recorded);
                self.project(
                    async {
                        if plan.last_seq > 0
                            && let Some((execution, inputs)) = &live
                        {
                            let recorded = plan.stamp().recorded;
                            let outcome = plan.outcome();
                            let body = plan.done_body();
                            Box::pin(projection.confirm_delivery(
                                lease,
                                (*execution, inputs, transcript.as_ref()),
                                outcome,
                                body,
                                (&recorded.steered, plan.fingerprint),
                                (recorded.usage, metadata),
                            ))
                            .await?;
                        }
                        projection
                            .apply(
                                lease,
                                Effect::SettleSession(execution, plan.stamp().recorded.usage),
                            )
                            .await
                    },
                    Stage::Release,
                )
                .await
            }
            Some(Stage::Release) => {
                self.project(
                    async { projection.apply(lease, Effect::ReleaseLease).await },
                    Stage::Queue,
                )
                .await
            }
            Some(Stage::Queue) => {
                self.project(
                    async {
                        match projection.wake_queue(lease).await? {
                            QueueEvidence::CheckedEmpty | QueueEvidence::DurableHandoff => Ok(()),
                        }
                    },
                    Stage::Complete,
                )
                .await
            }
            Some(Stage::Complete | Stage::Cleared) => Ok(Progress::Complete),
        }
    }

    async fn deliver(
        &mut self,
        port: &(impl Transport + Sync),
        lease: &impl super::DeliveryLease,
        piece: &Piece,
        serial: u64,
        footer: bool,
        bot: NonZeroU64,
    ) -> Result<Progress, Error> {
        let channel = self.plan.key.destination.get();
        let Some(_held) = lease.try_acquire(channel, serial) else {
            return Ok(Progress::Held("agy delivery lease busy".into()));
        };
        let Some(attempt) = self.journal.state().attempt else {
            return self.commit(|state| state.attempt = Some(Attempt::Prepared));
        };
        let authority = (self.gate, self.epoch);
        let slot = (None, serial, attempt);
        let message =
            match post_recorded(authority, &mut self.journal, port, piece, bot, slot).await? {
                Ok(message) => message,
                Err(progress) => return Ok(progress),
            };
        let result = self.commit(|state| {
            let receipt = Receipt { message, bot };
            state.attempt = None;
            state.reposted.retain(|post| *post != serial);
            if footer {
                state.footer = Some(receipt);
                state.ended = Some(Stage::Settle);
            } else {
                state.receipts.push(receipt);
            }
        })?;
        clear_post_alarm(port, self.lease.key, Some(serial));
        Ok(result)
    }

    async fn project(
        &mut self,
        projection: impl Future<Output = Result<(), String>>,
        next: Stage,
    ) -> Result<Progress, Error> {
        let result = guarded(self.gate, self.epoch, projection, || Ok(())).await?;
        match result {
            Ok(()) => self.commit(|state| state.ended = Some(next)),
            Err(reason) => Ok(Progress::Held(reason)),
        }
    }

    fn commit(&mut self, update: impl FnOnce(&mut State)) -> Result<Progress, Error> {
        commit((self.gate, self.epoch), &mut self.journal, update)
    }
}

fn commit(
    (gate, epoch): (&OwnershipGate, u64),
    journal: &mut Journal<'_>,
    update: impl FnOnce(&mut State),
) -> Result<Progress, Error> {
    gate.admit(|current| (current == epoch).then(|| journal.commit(update)))
        .flatten()
        .ok_or(Error::Authority)??;
    Ok(Progress::More)
}

fn abandon_image(
    authority: (&OwnershipGate, u64),
    journal: &mut Journal<'_>,
    index: usize,
    reason: &str,
) -> Result<Progress, Error> {
    let channel = journal.lease().key.destination.get();
    tracing::warn!(channel, index, %reason, "agy tool image left unconfirmed");
    commit(authority, journal, |state| {
        let card = state.card_mut(index);
        card.pending = None;
        if let Some(image) = &mut card.image {
            image.data.clear();
        }
    })
}

async fn post_recorded(
    (gate, epoch): (&OwnershipGate, u64),
    journal: &mut Journal<'_>,
    port: &(impl Transport + Sync),
    piece: &Piece,
    bot: NonZeroU64,
    (card, serial, attempt): (Option<usize>, u64, Attempt),
) -> Result<Result<NonZeroU64, Progress>, Error> {
    let key = journal.lease().key;
    let channel = key.destination.get();
    let held = |ambiguous, reason| {
        let incident = UnconfirmedPost {
            serial,
            is_card: card.is_some(),
            ambiguous,
            reason,
        };
        post_held(port, gate, epoch, key, incident).map(Err)
    };
    if attempt == Attempt::Prepared {
        let floor = if card.is_some() || journal.state().receipts.is_empty() {
            match guarded(gate, epoch, history_floor(port, channel), || Ok(())).await? {
                Ok(floor) => Some(floor),
                Err(reason) if card.is_some() => return Err(Error::Unconfirmed(reason)),
                Err(reason) => return Ok(Err(Progress::Held(reason))),
            }
        } else {
            None
        };
        let post = guarded(gate, epoch, port.post(channel, piece), || {
            Ok(journal.commit(|state| state.hand_off(card, floor, bot))?)
        });
        let outcome = tokio::time::timeout(super::deliver::POST_TIMEOUT, post)
            .await
            .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?;
        return match (card, outcome) {
            (_, Post::Created(id)) if !journal.state().has_receipt(id) => Ok(Ok(id)),
            (Some(index), outcome) if piece.attachment.is_some() => {
                let reason: &str = match &outcome {
                    Post::Created(_) => "receipt already used",
                    Post::NotSent(reason) | Post::Unknown(reason) => reason,
                };
                abandon_image((gate, epoch), journal, index, reason).map(Err)
            }
            (_, Post::Created(_)) => held(true, "receipt_already_used"),
            (_, Post::NotSent(reason)) => {
                commit((gate, epoch), journal, |state| {
                    state.set_attempt(card, Attempt::Prepared)
                })?;
                Ok(Err(Progress::Held(reason)))
            }
            (_, Post::Unknown(_)) => held(false, "post_acknowledgment_missing"),
        };
    }
    let state = journal.state();
    let floor = match attempt {
        Attempt::HandedOffWithHistory { floor, bot: saved } if saved == bot => {
            (floor, true, serial)
        }
        _ if card.is_some() => return held(false, "attempt_witness_changed"),
        Attempt::HandedOffWithHistory { .. } => return held(false, "attempt_bot_changed"),
        _ => {
            let prior = state.receipts.last().map_or(key.id, |r| r.message);
            (HistoryFloor::After(prior), false, serial)
        }
    };
    match confirm_piece((gate, epoch), port, piece, bot, floor, state).await {
        Ok(Some(id)) if !state.has_receipt(id) => Ok(Ok(id)),
        Ok(Some(_)) => held(true, "receipt_already_used"),
        Ok(None) => commit((gate, epoch), journal, |state| {
            state.set_attempt(card, Attempt::Prepared);
            state.reposted.push(serial);
        })
        .map(Err),
        Err(Error::PostEvidence { ambiguous, reason }) => held(ambiguous, reason),
        Err(error) => Err(error),
    }
}

fn missing(reason: &'static str) -> Error {
    Error::PostEvidence {
        ambiguous: false,
        reason,
    }
}

async fn confirm_piece(
    (gate, epoch): (&OwnershipGate, u64),
    port: &(impl Transport + Sync),
    piece: &Piece,
    bot: NonZeroU64,
    (after, anchored, serial): (HistoryFloor, bool, u64),
    state: &State,
) -> Result<Option<NonZeroU64>, Error> {
    use super::confirm::bounded;
    use tokio::time::Instant;

    let floor = match after {
        HistoryFloor::Empty => None,
        HistoryFloor::After(id) => Some(id),
    };
    let mut reader = HistoryReader {
        port,
        bot,
        head: Vec::new(),
        started: AtomicBool::new(false),
        empty: AtomicBool::new(false),
    };
    let turn = state.lease().key;
    let channel = turn.destination.get();
    let unit = UnitKey {
        channel_id: channel,
        provider: ShadowProvider::Claude,
        native_key: piece.nonce.clone(),
        kind: UnitKind::Body,
    };
    let key = |index| PieceKey::new(unit.clone(), index).expect("named body piece");
    let run = RunScope {
        holder: "agy".into(),
        run: turn.nonce.to_string(),
        credentials: reader.credentials(),
        evidence_generation: epoch,
    };
    let from = floor.map_or(0, |id| id.get() >> 22 << 22);
    let scope = EvidenceScope {
        key: key(0),
        payload_sha256: payload_sha256(&piece.payload),
        echo_sha256: payload_sha256(echo_text(&piece.payload)),
        sender_id: bot.get(),
        identity_version: IDENTITY_VERSION,
        split_version: SPLIT_VERSION,
        matcher_version: MATCHER_VERSION,
        row_revision: 0,
        checked_slots: vec![0],
        original_anchor: from.saturating_sub(1),
        run: run.clone(),
    };
    let cards = state.live.iter().flat_map(|live| &live.cards);
    let settled = state
        .receipts
        .iter()
        .chain(&state.footer)
        .chain(cards.filter_map(|card| card.receipt.as_ref()));
    let snapshot = AttributionSnapshot::Known {
        receipts: settled
            .map(|r| r.message)
            .chain(floor)
            .map(|id| (id.get(), key(1)))
            .collect(),
        same_payload: Vec::new(),
    };
    let probe = async {
        let lost = || LOST_POSTS.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = (turn, serial);
        let saved = {
            let mut lost = lost();
            let at = lost.iter().position(|(at, ..)| *at == slot);
            at.map(|at| lost.swap_remove(at))
        };
        let allowed = (anchored || !state.receipts.is_empty()) && !state.reposted.contains(&serial);
        let mut timed = saved
            .filter(|(_, begun, _)| allowed && *begun == epoch)
            .map(|(_, _, session)| session);
        let mut immediate: Option<ProbeSession> = None;
        let mut proof_ids = Vec::new();
        loop {
            if let Some(session) = immediate.as_mut().or(timed.as_mut()) {
                match session.advance(&reader, &run, &snapshot).await {
                    Pass::Partial => continue,
                    Pass::Present => {
                        let found = &session.attribution().found;
                        if found.len() > 1 {
                            return Err(Error::PostEvidence {
                                ambiguous: true,
                                reason: "multiple_matching_messages",
                            });
                        }
                        if anchored && reader.empty.load(Relaxed) {
                            bounded(port.check_history_access(channel))
                                .await
                                .map_err(|_| missing("history_unavailable"))?;
                        }
                        let id = found.keys().next().copied().and_then(NonZeroU64::new);
                        return id
                            .map(Some)
                            .ok_or_else(|| missing("matching_message_missing"));
                    }
                    Pass::Absent(_) => return Ok(None),
                    Pass::FirstPassDone { .. } => break,
                    Pass::Incomplete(_) if reader.started.load(Relaxed) => {
                        return Err(missing("history_unavailable"));
                    }
                    Pass::Incomplete(_) | Pass::Waiting { .. } => {}
                }
            }
            proof_ids = reader.prime(channel, from).await?;
            if proof_ids.is_empty() {
                break;
            }
            immediate = Some(ProbeSession::new(
                scope.clone(),
                proof_ids.clone(),
                Instant::now() - FIRST_PASS_AFTER,
            ));
        }
        if allowed {
            let mut session =
                timed.unwrap_or_else(|| ProbeSession::new(scope, Vec::new(), Instant::now()));
            session.update_proof_ids(&proof_ids);
            lost().push((slot, epoch, session));
        }
        Err(missing("matching_message_missing"))
    };
    guarded(gate, epoch, Box::pin(probe), || Ok(())).await?
}

struct HistoryReader<'a, P> {
    port: &'a P,
    bot: NonZeroU64,
    head: Vec<ObservedMessage>,
    started: AtomicBool,
    empty: AtomicBool,
}

impl<P: Transport + Sync> HistoryReader<'_, P> {
    async fn page(
        &self,
        channel: u64,
        before: Option<u64>,
    ) -> Result<Vec<ObservedMessage>, String> {
        let before = before.and_then(NonZeroU64::new);
        let page = self.port.history_before(channel, before).await?;
        Ok(page
            .into_iter()
            .map(|message| ObservedMessage {
                id: message.id.get(),
                channel_id: message.channel,
                author_id: message.bot,
                content: message.content,
                rich_embeds: 0,
                footers: Vec::new(),
                nonce: None,
            })
            .collect())
    }

    async fn prime(&mut self, channel: u64, from: u64) -> Result<Vec<u64>, Error> {
        use super::confirm::{HISTORY_PAGE, PROOF_IDS, bounded};
        let mut before = None;
        loop {
            let page = bounded(self.page(channel, before))
                .await
                .map_err(|_| missing("history_unavailable"))?;
            if before.is_some_and(|id| page.iter().any(|m| m.id >= id)) {
                return Err(missing("history_no_progress"));
            }
            let own = page
                .iter()
                .filter(|m| m.author_id == self.bot.get() && m.channel_id == channel);
            let ids: Vec<_> = own.take(PROOF_IDS).map(|m| m.id).collect();
            before = page.iter().map(|m| m.id).min();
            if !ids.is_empty() || page.len() < HISTORY_PAGE || before.is_some_and(|id| id < from) {
                self.head = page;
                return Ok(ids);
            }
        }
    }
}

impl<P: Transport + Sync> ProbeRead for HistoryReader<'_, P> {
    fn credentials(&self) -> String {
        self.bot.to_string()
    }

    async fn message(&self, channel: u64, id: u64) -> Result<Option<ObservedMessage>, String> {
        if !self.head.is_empty() {
            return Ok(self.head.iter().find(|m| m.id == id).cloned());
        }
        let page = self.page(channel, id.checked_add(1)).await?;
        Ok(page.into_iter().find(|message| message.id == id))
    }

    async fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        _: u8,
    ) -> Result<Vec<ObservedMessage>, String> {
        self.started.store(true, Relaxed);
        if before.is_none() && !self.head.is_empty() {
            return Ok(self.head.clone());
        }
        let page = self.page(channel, before).await?;
        self.empty.store(page.is_empty(), Relaxed);
        Ok(page)
    }
}

async fn history_floor(port: &impl Transport, channel: u64) -> Result<HistoryFloor, String> {
    let page = super::confirm::bounded(port.history_before(channel, None)).await?;
    if page.iter().any(|evidence| evidence.channel != channel) {
        return Err("agy history differs from destination".into());
    }
    if let Some(latest) = page.iter().map(|evidence| evidence.id).max() {
        return Ok(HistoryFloor::After(latest));
    }
    super::confirm::bounded(port.check_history_access(channel)).await?;
    Ok(HistoryFloor::Empty)
}

async fn guarded<T>(
    gate: &OwnershipGate,
    epoch: u64,
    request: impl Future<Output = T>,
    before: impl FnOnce() -> Result<(), Error>,
) -> Result<T, Error> {
    let mut updates = gate.subscribe();
    let mut before = Some(before);
    let mut request = std::pin::pin!(request);
    let run = poll_fn(|cx| {
        gate.admit(|current| {
            if current != epoch {
                return Poll::Ready(Err(Error::Authority));
            }
            if let Some(before) = before.take() {
                before()?;
            }
            request.as_mut().poll(cx).map(Ok)
        })
        .unwrap_or(Poll::Ready(Err(Error::Authority)))
    });
    tokio::select! {
        biased;
        _ = updates.changed() => Err(Error::Authority),
        result = run => result,
    }
}

#[cfg(all(test, unix))]
mod agy_delivery_tests;

#[cfg(all(test, unix))]
pub(crate) mod recovery_tests {
    use super::*;
    pub(crate) use agy_delivery_tests::{
        Delivery, Settled, Wire, check_timer_settlement, contents,
    };

    pub(crate) fn share(wire: &Wire) -> Wire {
        live::LatePort::late_port(wire)
    }

    pub(crate) fn seal(
        root: &std::path::Path,
        prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
    ) -> (
        crate::db::turns::TerminalOutcome,
        serde_json::Value,
        Vec<String>,
    ) {
        let (key, execution) = prompt.ownership();
        let gate = OwnershipGate::default();
        let epoch = gate.acquired();
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let source = (execution, &[][..], None);
        let mut live =
            LiveReplay::reserve_recorded(root, &gate, epoch, lease, source, None).unwrap();
        live.capture(root, &prompt.output, prompt.terminal.as_ref())
            .unwrap();
        let outcome = live
            .seal(prompt, None, Default::default(), None)
            .unwrap()
            .outcome();
        drop(live);
        let states =
            crate::services::tui_o::store::agy_delivery::survey(root, key.destination.get());
        let states = states.unwrap();
        let state = states.iter().find(|state| state.lease() == lease).unwrap();
        let plan = state.restore_plan().unwrap();
        assert_eq!(plan.outcome(), outcome);
        let to_post = plan.body.into_iter().map(|piece| piece.payload).collect();
        (outcome, serde_json::to_value(state).unwrap(), to_post)
    }

    pub(crate) async fn check_resume_footer(
        root: &std::path::Path,
        gate: &OwnershipGate,
        prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
        (context_lost, pairs): (bool, usize),
    ) {
        use agy_delivery_tests::Effects;

        let (key, execution) = prompt.ownership();
        let lease = TurnLease {
            key,
            revision: NonZeroU64::MIN,
        };
        let epoch = gate.acquired();
        let mut live =
            LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
                .unwrap();
        let plan = live.seal(prompt, None, Default::default(), None).unwrap();
        drop(live);
        let port = Wire::default();
        let effects = Effects::default();
        for _ in 0..2 {
            assert!(
                finish_recorded(root, gate, epoch, &plan, &port, &Delivery, &effects)
                    .await
                    .unwrap()
            );
        }
        let messages = port.messages.lock().unwrap();
        let (footer, body) = messages.split_last().unwrap();
        assert_eq!(body.len(), usize::from(plan.done_body().is_some()));
        assert!(body.iter().all(|message| message.content == "answer"));
        assert_eq!(
            footer.content.matches("최근 대화").count(),
            usize::from(pairs > 0)
        );
        if pairs > 0 {
            assert!(
                footer
                    .content
                    .contains(&format!("(최근 대화 {pairs}개를 읽어들였습니다)"))
            );
        }
        assert_eq!(
            footer
                .content
                .matches("이전 Antigravity 세션을 이어갈 수 없어")
                .count(),
            usize::from(context_lost)
        );
    }

    pub(crate) async fn check_recovered_delivery(
        root: &std::path::Path,
        launch: &crate::services::agy_acp::relay::launch::RelayLaunch,
        request: crate::services::agy_acp::relay::launch::RecordedRequest<'_>,
        gate: &OwnershipGate,
        answered: bool,
    ) {
        use crate::services::agy_acp::relay::launch::{RecordedObserver, prompt_recorded};
        use crate::services::agy_acp::relay::output::RecordedPrompt;
        use agy_delivery_tests::Effects;

        struct Observer<'a> {
            live: LiveReplay<'a>,
            plan: Option<Plan>,
        }
        impl RecordedObserver for Observer<'_> {
            fn may_recover(&self) -> bool {
                self.live.may_recover()
            }

            async fn discard(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }

            async fn bind(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }

            async fn observed(&mut self, prompt: &RecordedPrompt) -> Result<(), String> {
                if prompt.terminal.is_some() {
                    self.plan = Some(
                        self.live
                            .seal(prompt, None, Default::default(), None)
                            .unwrap(),
                    );
                }
                Ok(())
            }
        }
        let lease = TurnLease {
            key: request.key,
            revision: NonZeroU64::MIN,
        };
        let epoch = gate.acquired();
        let execution = launch.header().execution_nonce;
        let live =
            LiveReplay::reserve_recorded(root, gate, epoch, lease, (execution, &[], None), None)
                .unwrap();
        let mut observer = Observer { live, plan: None };
        prompt_recorded(launch, request, (gate, epoch), &mut observer)
            .await
            .unwrap();
        let plan = observer.plan.unwrap();
        drop(observer.live);
        let port = Wire::default();
        let effects = Effects::default();
        for _ in 0..2 {
            assert!(
                finish_recorded(root, gate, epoch, &plan, &port, &Delivery, &effects)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            port.messages
                .lock()
                .unwrap()
                .iter()
                .filter(|m| m.content == "answer")
                .count(),
            usize::from(answered)
        );
    }
}
