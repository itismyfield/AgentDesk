//! Delivery and terminal replay for a verified agy seal. The channel actor must opt in explicitly.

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
pub use live::{LiveReplay, LiveTransport};

#[cfg(unix)]
mod producer;
#[cfg(unix)]
pub use producer::{
    ApprovedTurn, Placement, ProduceFailure, PromptHandedOff, can_reattach, footer_quota,
    prepare_recorded, produce_recorded, recorded_conversation, recorded_resume_selector,
};

#[cfg(unix)]
mod recovery;
#[cfg(unix)]
pub use recovery::{
    SettledInput, Unfinished, close_for_clear, custody_open, finish_recorded, has_clear_work,
    idle_clear, idle_scan_complete, record_custody_scan, recover_custody, settled_input,
    unfinished, unfinished_all,
};

use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::sync::{Mutex, PoisonError};
use std::task::Poll;

pub use plan::{DONE_FOOTER, Piece, Plan, hash, hash_echo};

use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
use crate::services::tui_o::alarm::UnconfirmedPost;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::payload::{echo_text, payload_sha256};
use crate::services::tui_o::repost::identity::{IDENTITY_VERSION, PieceKey, SPLIT_VERSION};
use crate::services::tui_o::repost::io::probe::evidence::{
    EvidenceScope, MATCHER_VERSION, RunScope,
};
use crate::services::tui_o::repost::io::probe::matcher::{AttributionSnapshot, ObservedMessage};
use crate::services::tui_o::repost::io::probe::{ProbeRead, ProbeSession, Progress as Pass};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::agy_delivery::{
    Attempt, Card, HistoryFloor, Journal, Receipt, Recorded, Stage, State, TurnKey,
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
    /// Discord can return an empty page when the bot lacks history permission.
    fn check_history_access(&self, channel: u64)
    -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    SettleSession(Option<uuid::Uuid>),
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
    fn recorded(
        recorded: &'a Recorded,
        cards: &[Card],
        bot: NonZeroU64,
        outcome: crate::db::turns::TerminalOutcome,
    ) -> Self {
        let published: std::collections::BTreeMap<_, _> = cards
            .iter()
            .filter(|card| {
                card.piece == 0
                    && card
                        .receipt
                        .as_ref()
                        .is_some_and(|receipt| receipt.bot == bot)
            })
            .map(|card| (card.ordinal, card.payload.as_str()))
            .collect();
        let mut events = Vec::new();
        for (i, span) in recorded.tool_spans.iter().enumerate() {
            let summary = span
                .ordinal
                .and_then(|n| published.get(&n).copied())
                .zip(span.display_hash.as_deref())
                .filter(|(text, expected)| payload_sha256(text) == *expected)
                .map(|(line, _)| {
                    crate::utils::format::safe_prefix(line.trim_start_matches("-# "), 120)
                });
            if summary.is_none() && outcome != crate::db::turns::TerminalOutcome::Completed {
                continue;
            }
            let terminal = summary
                .zip(span.status.as_deref())
                .filter(|(_, status)| matches!(*status, "completed" | "failed" | "cancelled"));
            let ordinal = span.ordinal.unwrap_or(i);
            events.push((
                ordinal,
                SessionTranscriptEvent {
                    tool_name: Some(span.tool_name.clone()),
                    span_id: Some(span.call_id.clone()),
                    offset_ms: span.offset_ms,
                    exec_ms: span.exec_ms,
                    status: span.status.clone(),
                    is_error: terminal.is_none() && span.status.as_deref() == Some("failed"),
                    summary: summary.map(str::to_owned),
                    ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
                },
            ));
            if let Some((text, status)) = terminal {
                events.push((
                    ordinal,
                    SessionTranscriptEvent {
                        tool_name: Some(span.tool_name.clone()),
                        span_id: Some(span.call_id.clone()),
                        content: text.to_owned(),
                        summary: Some(status.to_owned()),
                        status: Some(status.to_owned()),
                        is_error: status == "failed",
                        offset_ms: span
                            .offset_ms
                            .zip(span.exec_ms)
                            .and_then(|(at, elapsed)| at.checked_add(i64::try_from(elapsed).ok()?)),
                        ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolResult)
                    },
                ));
            }
        }
        for &ordinal in &recorded.thought_cards {
            if published.contains_key(&ordinal) {
                events.push((ordinal, SessionTranscriptEvent::redacted_thinking()));
            }
        }
        events.sort_by_key(|(ordinal, _)| *ordinal);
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

pub trait Projection {
    fn usage_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }

    fn recorded_prompt_ended(&self, _: TurnLease) {}

    fn steering_members(
        &self,
        _: TurnKey,
        _: uuid::Uuid,
    ) -> impl Future<Output = Result<Vec<String>, String>> + Send {
        std::future::ready(Ok(Vec::new()))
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

    /// Reopens a durable obligation after its original mailbox row or lease has been cleared.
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

    /// Runs one durable transition. Reopen after a Store or Authority error.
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
                let metadata = TranscriptMetadata::recorded(
                    plan.stamp().recorded,
                    state
                        .live
                        .as_ref()
                        .map_or(&[][..], |live| live.cards.as_slice()),
                    bot,
                    plan.outcome(),
                );
                self.project(
                    async {
                        if plan.last_seq > 0
                            && let Some((execution, inputs)) = &live
                        {
                            let recorded = plan.stamp().recorded;
                            let outcome = plan.outcome();
                            let body = plan.done_body();
                            projection
                                .confirm_delivery(
                                    lease,
                                    (*execution, inputs, transcript.as_ref()),
                                    outcome,
                                    body,
                                    (&recorded.steered, plan.fingerprint),
                                    (recorded.usage, metadata),
                                )
                                .await?;
                        }
                        projection
                            .apply(lease, Effect::SettleSession(execution))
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
        let held = |ambiguous, reason| UnconfirmedPost {
            serial,
            is_card: false,
            ambiguous,
            reason,
        };
        let message = match self.journal.state().attempt {
            None => return self.commit(|state| state.attempt = Some(Attempt::Prepared)),
            Some(Attempt::Prepared) => {
                let floor = if self.journal.state().receipts.is_empty() {
                    match history_floor(port, channel).await {
                        Ok(floor) => Some(floor),
                        Err(reason) => return Ok(Progress::Held(reason)),
                    }
                } else {
                    None
                };
                let post = guarded(self.gate, self.epoch, port.post(channel, piece), || {
                    Ok(self.journal.commit(|state| state.hand_off(floor, bot))?)
                });
                let outcome = tokio::time::timeout(super::deliver::POST_TIMEOUT, post)
                    .await
                    .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?;
                match outcome {
                    Post::Created(id) => id,
                    Post::NotSent(reason) => {
                        self.commit(|state| state.attempt = Some(Attempt::Prepared))?;
                        return Ok(Progress::Held(reason));
                    }
                    Post::Unknown(_) => {
                        return post_held(
                            port,
                            self.gate,
                            self.epoch,
                            self.lease.key,
                            held(false, "post_acknowledgment_missing"),
                        );
                    }
                }
            }
            Some(attempt) => {
                let state = self.journal.state();
                let floor = match attempt {
                    Attempt::HandedOffWithHistory { floor, bot: saved } if saved == bot => {
                        (floor, true, serial)
                    }
                    Attempt::HandedOffWithHistory { .. } => {
                        return post_held(
                            port,
                            self.gate,
                            self.epoch,
                            self.lease.key,
                            held(false, "attempt_bot_changed"),
                        );
                    }
                    _ => (
                        HistoryFloor::After(
                            state
                                .receipts
                                .last()
                                .map_or(self.plan.key.id, |receipt| receipt.message),
                        ),
                        false,
                        serial,
                    ),
                };
                let confirmed =
                    confirm_piece((self.gate, self.epoch), port, piece, bot, floor, state);
                match confirmed.await {
                    Ok(Some(id)) => id,
                    Ok(None) => {
                        return self.commit(|state| {
                            state.attempt = Some(Attempt::Prepared);
                            state.reposted.push(serial);
                        });
                    }
                    Err(Error::PostEvidence { ambiguous, reason }) => {
                        return post_held(
                            port,
                            self.gate,
                            self.epoch,
                            self.lease.key,
                            held(ambiguous, reason),
                        );
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        if self.journal.state().has_receipt(message) {
            return post_held(
                port,
                self.gate,
                self.epoch,
                self.lease.key,
                held(true, "receipt_already_used"),
            );
        }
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
        self.gate
            .admit(|current| (current == self.epoch).then(|| self.journal.commit(update)))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Progress::More)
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
    let (from, floor) = match after {
        HistoryFloor::Empty => (0, None),
        HistoryFloor::After(id) => (snowflake_millisecond_start(id.get()), Some(id)),
    };
    let channel = state.lease().key.destination.get();
    let mut before = None;
    let mut candidate = None;
    let mut own = Vec::new();
    let echo_hash = hash_echo(&piece.payload);
    loop {
        let page = guarded(
            gate,
            epoch,
            super::confirm::bounded(port.history_before(channel, before)),
            || Ok(()),
        )
        .await?
        .map_err(|_| Error::PostEvidence {
            ambiguous: false,
            reason: "history_unavailable",
        })?;
        if let Some(before) = before
            && page.iter().any(|evidence| evidence.id >= before)
        {
            return Err(Error::PostEvidence {
                ambiguous: false,
                reason: "history_no_progress",
            });
        }
        let sent = page.iter().filter(|evidence| evidence.bot == bot.get());
        own.extend(sent.map(|evidence| evidence.id));
        for evidence in page.iter().filter(|evidence| evidence.id.get() >= from) {
            if evidence.channel != channel
                || evidence.bot != bot.get()
                || Some(evidence.id) == floor
                || hash_echo(&evidence.content) != echo_hash
                || state.has_receipt(evidence.id)
            {
                continue;
            }
            if candidate.is_some_and(|id| id != evidence.id) {
                return Err(Error::PostEvidence {
                    ambiguous: true,
                    reason: "multiple_matching_messages",
                });
            }
            candidate = Some(evidence.id);
        }
        let oldest = page.iter().map(|evidence| evidence.id).min();
        if page.len() < super::confirm::HISTORY_PAGE || oldest.is_some_and(|id| id.get() < from) {
            if anchored && page.is_empty() && candidate.is_some() {
                guarded(
                    gate,
                    epoch,
                    super::confirm::bounded(port.check_history_access(channel)),
                    || Ok(()),
                )
                .await?
                .map_err(|_| Error::PostEvidence {
                    ambiguous: false,
                    reason: "history_unavailable",
                })?;
            }
            if candidate.is_none() {
                let reader = HistoryReader(port, bot);
                let proof = Box::pin(proven_absent(
                    reader,
                    piece,
                    (serial, epoch),
                    (floor, own),
                    state,
                ));
                let allowed =
                    (anchored || !state.receipts.is_empty()) && !state.reposted.contains(&serial);
                if !(allowed && guarded(gate, epoch, proof, || Ok(())).await?) {
                    return Err(Error::PostEvidence {
                        ambiguous: false,
                        reason: "matching_message_missing",
                    });
                }
            }
            return Ok(candidate);
        }
        before = oldest;
    }
}

struct HistoryReader<'a, P>(&'a P, NonZeroU64);

impl<P: Transport + Sync> ProbeRead for HistoryReader<'_, P> {
    fn credentials(&self) -> String {
        self.1.to_string()
    }

    async fn message(&self, channel: u64, id: u64) -> Result<Option<ObservedMessage>, String> {
        let page = self.history(channel, id.checked_add(1), 1).await?;
        Ok(page.into_iter().find(|message| message.id == id))
    }

    async fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        _: u8,
    ) -> Result<Vec<ObservedMessage>, String> {
        let before = before.and_then(NonZeroU64::new);
        let page = self.0.history_before(channel, before).await?.into_iter();
        Ok(page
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
}

async fn proven_absent(
    reader: HistoryReader<'_, impl Transport + Sync>,
    piece: &Piece,
    (serial, epoch): (u64, u64),
    (floor, own): (Option<NonZeroU64>, Vec<NonZeroU64>),
    state: &State,
) -> bool {
    let turn = state.lease().key;
    let unit = UnitKey {
        channel_id: turn.destination.get(),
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
    let from = floor.map_or(0, |id| snowflake_millisecond_start(id.get()));
    let scope = EvidenceScope {
        key: key(0),
        payload_sha256: payload_sha256(&piece.payload),
        echo_sha256: payload_sha256(echo_text(&piece.payload)),
        sender_id: reader.1.get(),
        identity_version: IDENTITY_VERSION,
        split_version: SPLIT_VERSION,
        matcher_version: MATCHER_VERSION,
        row_revision: 0,
        checked_slots: vec![0],
        original_anchor: from.saturating_sub(1),
        run: run.clone(),
    };
    let settled = own
        .iter()
        .filter(|id| Some(**id) == floor || state.has_receipt(**id));
    let snapshot = AttributionSnapshot::Known {
        receipts: settled.map(|id| (id.get(), key(1))).collect(),
        same_payload: Vec::new(),
    };
    let proof_ids: Vec<u64> = own
        .iter()
        .take(super::confirm::PROOF_IDS)
        .map(|id| id.get())
        .collect();
    let lost = || LOST_POSTS.lock().unwrap_or_else(PoisonError::into_inner);
    let slot = (turn, serial);
    let saved = {
        let mut lost = lost();
        let at = lost.iter().position(|(at, ..)| *at == slot);
        at.map(|at| lost.swap_remove(at))
    };
    let mut session = match saved {
        Some((_, begun, session)) if begun == epoch => session,
        _ => ProbeSession::new(scope, Vec::new(), tokio::time::Instant::now()),
    };
    session.update_proof_ids(&proof_ids);
    let absent = matches!(
        session.advance(&reader, &run, &snapshot).await,
        Pass::Absent(_)
    );
    if !absent {
        lost().push((slot, epoch, session));
    }
    absent
}

fn snowflake_millisecond_start(id: u64) -> u64 {
    id >> 22 << 22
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
        let outcome = live.seal(prompt, None, &[], None).unwrap().outcome();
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
        pairs: usize,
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
        let plan = live.seal(prompt, None, &[], None).unwrap();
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
        let [body, footer] = messages.as_slice() else {
            panic!("expected one answer and one footer");
        };
        assert_eq!(body.content, "answer");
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
            assert!(
                footer
                    .content
                    .contains("이전 Antigravity 세션을 이어갈 수 없어")
            );
        } else {
            assert!(
                !footer
                    .content
                    .contains("이전 Antigravity 세션을 이어갈 수 없어")
            );
        }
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
                    self.plan = Some(self.live.seal(prompt, None, &[], None).unwrap());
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
