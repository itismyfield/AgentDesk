use crate::domain::{human_input::is_real_discord_message_id_value, ids::MessageId};
pub(super) use crate::services::agy_acp::relay::output::transcript_start;
use std::future::{Future, poll_fn};
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::task::Poll;

use super::plan::{Piece, Plan};

use crate::db::session_transcripts::{SessionTranscriptEvent, SessionTranscriptEventKind};
use crate::services::agy_acp::protocol::tool_ended;
use crate::services::tui_o::alarm::UnconfirmedPost;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::payload::{echo_text, payload_sha256};
use crate::services::tui_o::repost::identity::{IDENTITY_VERSION, PieceKey, SPLIT_VERSION};
use crate::services::tui_o::repost::probe::evidence::{
    EvidenceScope, FIRST_PASS_AFTER, MATCHER_VERSION, RunScope,
};
use crate::services::tui_o::repost::probe::matcher::{AttributionSnapshot, ObservedMessage};
use crate::services::tui_o::repost::probe::{ProbeRead, ProbeSession, Progress as Pass};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
#[cfg(all(unix, any(test, feature = "test-support")))]
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::StoreError;
use crate::services::tui_o::store::agy_delivery::{
    Attempt, HistoryFloor, Journal, Receipt, Recorded, Stage, State, TurnKey,
};
pub use crate::services::tui_o::store::agy_delivery::{QueueEvidence, TranscriptSource, TurnLease};
use crate::services::tui_o::writer::{DeliveryLease, PostedAnswer, confirm, deliver};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    More,
    Complete,
    Held(String),
    UnconfirmedPost(UnconfirmedPost),
}

pub(super) fn missing_bot(
    port: &impl Transport,
    (gate, epoch): (&OwnershipGate, u64),
    journal: &Journal<'_>,
    card: Option<usize>,
    serial: u64,
    handed_off: bool,
) -> Result<Progress, Error> {
    if !handed_off && port.bot().is_none() {
        return Ok(Progress::Held(
            "agy delivery bot identity is missing".into(),
        ));
    }
    let incident = UnconfirmedPost {
        serial,
        is_card: journal.state().display(card),
        ambiguous: false,
        reason: if handed_off {
            "attempt_bot_unverified"
        } else {
            "receipt_bot_changed"
        },
    };
    post_held(
        port,
        gate,
        epoch,
        journal.lease().key,
        incident,
        journal.retained_post_source(card),
    )
}

fn post_held(
    port: &impl Transport,
    gate: &OwnershipGate,
    epoch: u64,
    key: TurnKey,
    incident: UnconfirmedPost,
    retained: bool,
) -> Result<Progress, Error> {
    if let Some(router) = port.alarm_router() {
        gate.admit(|current| {
            (current == epoch).then(|| {
                router
                    .with_retained_post_source(retained)
                    .agy_post(key, &incident)
            })
        })
        .flatten()
        .ok_or(Error::Authority)?;
    }
    Ok(Progress::UnconfirmedPost(incident))
}

type LostPost = ((TurnKey, u64), u64, ProbeSession);

static LOST_POSTS: Mutex<Vec<LostPost>> = Mutex::new(Vec::new());

pub(super) fn clear_post_alarm(port: &impl Transport, key: TurnKey, serial: Option<u64>) {
    LOST_POSTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|((turn, post), ..)| *turn != key || serial.is_some_and(|serial| serial != *post));
    if let Some(router) = port.alarm_router() {
        router.clear_agy_post(key, serial);
    }
}

#[derive(Debug)]
pub enum Error {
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
    Withheld(String),
    Unknown(String),
}

pub struct Evidence {
    pub id: NonZeroU64,
    pub channel: u64,
    pub bot: u64,
    pub content: String,
}

impl Evidence {
    fn observed(self) -> ObservedMessage {
        ObservedMessage {
            id: self.id.get(),
            channel_id: self.channel,
            author_id: self.bot,
            content: self.content,
            rich_embeds: 0,
            notice: None,
            footers: Vec::new(),
            nonce: None,
        }
    }
}

pub trait Transport {
    fn channel_store(&self) -> Option<(&sqlx::PgPool, &str)> {
        None
    }
    fn bot(&self) -> Option<NonZeroU64>;

    fn answer_display(
        &self,
        _channel: u64,
        _turn: Option<(i64, i64)>,
        _text: &str,
    ) -> impl std::future::Future<Output = Option<String>> + Send {
        std::future::ready(None)
    }
    fn recorded_answer(&self, _channel: u64, _start_ms: i64, _posted: Option<PostedAnswer>) {}
    fn recorded_turn_posted(&self, _channel: u64, _refusal: Option<&str>) {}

    fn alarm_router(&self) -> Option<crate::services::tui_o::alarm::AlarmRouter> {
        None
    }

    fn post(&self, channel: u64, piece: &Piece) -> impl Future<Output = Post> + Send;
    fn history_before(
        &self,
        channel: u64,
        before: Option<NonZeroU64>,
    ) -> impl Future<Output = Result<Vec<Evidence>, String>> + Send;
    fn history_message(
        &self,
        _: u64,
        _: NonZeroU64,
    ) -> impl Future<Output = Result<Option<Evidence>, String>> + Send {
        std::future::ready(Err("recorded message lookup unavailable".into()))
    }
    fn check_history_access(&self, channel: u64)
    -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    SettleSession(Option<uuid::Uuid>, Option<crate::db::turns::TurnTokenUsage>),
    ReleaseLease,
}

#[derive(Default)]
pub struct TranscriptMetadata<'a> {
    pub(super) answered_inputs: &'a [u64],
    pub(super) model: Option<&'a str>,
    pub(super) final_start: Option<usize>,
    pub(super) permission_timeout: bool,
    pub(super) answer_retried: bool,
    pub(super) answer: Option<u64>,
    pub(super) events: Vec<SessionTranscriptEvent>,
}

impl<'a> TranscriptMetadata<'a> {
    pub(super) fn recorded(recorded: &'a Recorded) -> Self {
        Self {
            answered_inputs: &recorded.answered_inputs,
            model: recorded.model.as_deref(),
            final_start: recorded.final_start,
            permission_timeout: recorded.permission_timeout,
            answer_retried: recorded.answer_retried,
            answer: None,
            events: Self::tool_events(&recorded.tool_spans, &recorded.thoughts),
        }
    }

    pub(super) fn tool_events(
        spans: &[crate::services::agy_acp::protocol::RecordedToolSpan],
        thoughts: &[usize],
    ) -> Vec<SessionTranscriptEvent> {
        let mut events = Vec::new();
        for (i, span) in spans.iter().enumerate() {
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
        events.extend(thoughts.iter().map(|&ordinal| {
            (
                (ordinal, u64::MAX),
                SessionTranscriptEvent::redacted_thinking(),
            )
        }));
        events.sort_by_key(|(position, _)| *position);
        events.into_iter().map(|(_, event)| event).collect()
    }

    pub fn events(
        self,
        provider: &str,
        outcome: crate::db::turns::TerminalOutcome,
        body: Option<&str>,
    ) -> Option<Vec<SessionTranscriptEvent>> {
        let body = body.and_then(|text| text.get(self.final_start.unwrap_or_default()..));
        let body = body.filter(|text| text.chars().any(|c| c != '\0' && !c.is_whitespace()));
        let mut events = self.events;
        if self.permission_timeout {
            events.push(SessionTranscriptEvent::permission_timeout());
        }
        if events.is_empty() && body.is_none() {
            return None;
        }
        if outcome == crate::db::turns::TerminalOutcome::Completed
            && let Some(body) = body
        {
            if provider == "codex" {
                events.push(SessionTranscriptEvent {
                    content: body.to_owned(),
                    ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Assistant)
                });
            }
            events.push(SessionTranscriptEvent {
                content: body.to_owned(),
                status: matches!(provider, "claude" | "codex").then(|| "success".to_owned()),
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
    Fresh,
}

pub type EntryPlace<'a> = (&'a std::path::Path, Option<&'a std::path::Path>);

pub trait Projection {
    fn enter_conversation(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &str,
        _: EntryPlace<'_>,
        _: Entry,
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    fn holds_conversation(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        _: &str,
        _: EntryPlace<'_>,
    ) -> impl Future<Output = Result<bool, String>> + Send {
        std::future::ready(Ok(true))
    }

    fn conversation_ready(
        &self,
        _: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> impl Future<Output = Result<(), String>> + Send {
        std::future::ready(Ok(()))
    }

    fn usage_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }

    fn progressed(&self, _: u64) {}

    fn resume_turn(
        &self,
        _: TurnLease,
        _: std::sync::Arc<crate::services::provider::CancelToken>,
    ) -> impl Future<Output = bool> + Send {
        std::future::ready(true)
    }

    fn wait_for_login(
        &self,
        _: TurnLease,
        _: u64,
    ) -> impl Future<Output = Result<Option<bool>, String>> + Send {
        std::future::ready(Ok(None))
    }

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
    pub(super) gate: &'a OwnershipGate,
    pub(super) epoch: u64,
    pub(super) lease: TurnLease,
    pub(super) plan: &'a Plan,
    pub(super) journal: Journal<'a>,
}

#[cfg(all(unix, any(test, feature = "test-support")))]
impl<'a> Replay<'a> {
    pub fn open(
        store: &'a mut ChannelStore,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        plan: &'a Plan,
    ) -> Result<Self, Error> {
        Self::open_journal(store, gate, epoch, plan, Some(lease))
    }

    pub fn recover(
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
}

impl<'a> Replay<'a> {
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

    pub(super) fn under_gate(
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

    pub(crate) async fn advance(
        &mut self,
        port: &(impl Transport + Sync),
        gate_lease: &impl DeliveryLease,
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
            let handed_off = matches!(
                state.attempt,
                Some(Attempt::HandedOff | Attempt::HandedOffWithHistory { .. })
            );
            return missing_bot(
                port,
                (self.gate, self.epoch),
                &self.journal,
                None,
                state.receipts.len() as u64,
                handed_off,
            );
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
                let input_ms = |id| MessageId::new(id).created_at().timestamp_millis();
                let recorded = plan.stamp().recorded;
                let start = plan.accepted_ms.or_else(|| {
                    transcript
                        .as_ref()
                        .and_then(transcript_start)
                        .map(|t| t.timestamp_millis())
                        .max(lease.key.discord_message().map(input_ms))
                });
                if let (Some(start), Some(receipt), Some(body)) =
                    (start, state.answer_receipt(), plan.done_body())
                    && receipt.bot == bot
                    && plan.outcome() == crate::db::turns::TerminalOutcome::Completed
                {
                    let joined = recorded
                        .steered
                        .iter()
                        .rfind(|id| is_real_discord_message_id_value(**id));
                    port.recorded_answer(
                        lease.key.destination.get(),
                        start,
                        Some(PostedAnswer {
                            id: receipt.message.get(),
                            text: body.to_owned(),
                            through_ms: joined.copied().map(input_ms),
                            origin: recorded.output_origin.clone(),
                            after_turn_id: Some(crate::db::turns::discord_turn_id(
                                lease.key.destination.get(),
                                lease.key.id.get(),
                            )),
                        }),
                    );
                }
                let live = state
                    .live
                    .as_ref()
                    .map(|live| (live.execution_nonce, live.inputs.clone()));
                let execution = live.as_ref().map(|(execution, _)| *execution);
                let mut metadata = TranscriptMetadata::recorded(recorded);
                if !plan.body.is_empty() {
                    metadata.answer = state.receipts.first().map(|r| r.message.get());
                }
                self.project(
                    async {
                        if plan.last_seq > 0
                            && let Some((execution, inputs)) = &live
                        {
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
            Some(Stage::Queue) => match projection.wake_queue(lease).await {
                Ok(QueueEvidence::CheckedEmpty | QueueEvidence::DurableHandoff) => {
                    self.commit(|state| state.ended = Some(Stage::Complete))
                }
                Err(reason) => Ok(Progress::Held(reason)),
            },
            Some(Stage::Complete | Stage::Cleared) => Ok(Progress::Complete),
        }
    }

    async fn deliver(
        &mut self,
        port: &(impl Transport + Sync),
        lease: &impl DeliveryLease,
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
        if footer {
            self.note_turn_posted(port);
        }
        Ok(result)
    }

    fn note_turn_posted(&self, port: &impl Transport) {
        use crate::db::turns::TerminalOutcome;
        use crate::domain::provider_error::FailureCause;
        use crate::services::agy_acp::dialect::Dialect;
        use crate::services::turn_summary_line::{FAILED_MARK, failure_notice};

        let state = self.journal.state();
        let plan = self.plan;
        let Some(live) = state.live.as_ref() else {
            return;
        };
        if plan.last_seq == 0 {
            return;
        }
        let channel = plan.key.destination.get();
        if plan.outcome() == TerminalOutcome::Completed {
            port.recorded_turn_posted(channel, None);
            return;
        }
        let provider = crate::services::tui_o::store::agy_delivery::recorded_provider(
            plan.stamp()
                .recorded
                .output_origin
                .as_ref()
                .or(live.origin.as_ref()),
            live.transcript.as_ref(),
        );
        let refusal = failure_notice(FailureCause::Safety, None);
        let mut footer = plan.footer.payload.lines();
        if plan.outcome() == TerminalOutcome::Failed
            && Dialect::named(provider).is_some_and(Dialect::reports_classifier_refusal)
            && !state.autonomous()
            && plan.key.discord_message().is_some()
            && footer.next() == Some(FAILED_MARK)
            && footer.find(|line| !line.starts_with("-# ")) == Some(refusal.as_str())
        {
            let key = plan.key;
            let refusal_key = format!("recorded:{}:{}:{}", key.destination, key.id, key.nonce);
            port.recorded_turn_posted(channel, Some(&refusal_key));
        }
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

pub(super) fn commit(
    authority: (&OwnershipGate, u64),
    journal: &mut Journal<'_>,
    update: impl FnOnce(&mut State),
) -> Result<Progress, Error> {
    admitted(authority, || journal.commit(update))
}

pub(super) fn admitted(
    (gate, epoch): (&OwnershipGate, u64),
    write: impl FnOnce() -> Result<(), StoreError>,
) -> Result<Progress, Error> {
    gate.admit(|current| (current == epoch).then(write))
        .flatten()
        .ok_or(Error::Authority)??;
    Ok(Progress::More)
}

pub(super) fn abandon_image(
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

pub(super) async fn post_recorded(
    (gate, epoch): (&OwnershipGate, u64),
    journal: &mut Journal<'_>,
    port: &(impl Transport + Sync),
    piece: &Piece,
    bot: NonZeroU64,
    (card, serial, attempt): (Option<usize>, u64, Attempt),
) -> Result<Result<NonZeroU64, Progress>, Error> {
    let key = journal.lease().key;
    let channel = key.destination.get();
    let confirmed = async |id: NonZeroU64| {
        if let Some((pool, provider)) = port.channel_store() {
            crate::db::agents::visible(pool, channel, provider, &[id.get()], Some(bot.get()))
                .await
                .map_err(|e| Error::Unconfirmed(e.to_string()))?;
        }
        Ok(Ok(id))
    };
    let retained = journal.retained_post_source(card);
    let display = journal.state().display(card);
    let held = |ambiguous, reason| {
        let incident = UnconfirmedPost {
            serial,
            is_card: display,
            ambiguous,
            reason,
        };
        post_held(port, gate, epoch, key, incident, retained).map(Err)
    };
    if attempt == Attempt::Prepared {
        let floor = if card.is_some() || journal.state().receipts.is_empty() {
            match guarded(gate, epoch, history_floor(port, channel), || Ok(())).await? {
                Ok(floor) => Some(floor),
                Err(reason) => return Ok(Err(Progress::Held(reason))),
            }
        } else {
            None
        };
        let post = guarded(gate, epoch, port.post(channel, piece), || {
            Ok(journal.commit(|state| state.hand_off(card, floor, bot))?)
        });
        let outcome = tokio::time::timeout(deliver::POST_TIMEOUT, post)
            .await
            .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?;
        return match (card, outcome) {
            (_, Post::Created(id)) if !journal.state().has_receipt(id) => confirmed(id).await,
            (_, Post::Withheld(reason)) => {
                commit((gate, epoch), journal, |state| {
                    state.set_attempt(card, Attempt::Prepared)
                })?;
                Err(Error::Unconfirmed(reason))
            }
            (Some(index), outcome) if piece.attachment.is_some() => {
                let reason: &str = match &outcome {
                    Post::Created(_) => "receipt already used",
                    Post::Withheld(reason) | Post::NotSent(reason) | Post::Unknown(reason) => {
                        reason
                    }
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
    if state
        .live
        .iter()
        .flat_map(|live| &live.cards)
        .filter_map(|c| c.pending.as_ref())
        .any(|w| {
            matches!(w.attempt, Attempt::Omitted(Some((_, owner))) if owner == bot)
                && echo_text(&w.payload) == echo_text(&piece.payload)
        })
    {
        return held(true, "indistinguishable_activity");
    }
    match confirm_piece((gate, epoch), port, piece, bot, floor, state).await {
        Ok(Some(id)) if !state.has_receipt(id) => confirmed(id).await,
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
    use confirm::bounded;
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
            let primed = immediate.is_some();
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
                    Pass::Absent(_) if allowed && !primed => return Ok(None),
                    Pass::Absent(_) => return Err(missing("matching_message_missing")),
                    Pass::FirstPassDone { .. } => break,
                    Pass::Incomplete(_) if reader.started.load(Relaxed) || primed => {
                        return Err(missing("history_unavailable"));
                    }
                    Pass::Incomplete(_) => timed = None,
                    Pass::Waiting { .. } => {}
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
            let mut session = timed.unwrap_or_else(|| {
                let use_floor = anchored && (proof_ids.is_empty() || after == HistoryFloor::Empty);
                ProbeSession::for_recorded_attempt(
                    scope,
                    Instant::now(),
                    use_floor.then_some(after),
                )
            });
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
        if page.iter().any(|m| m.channel != channel) {
            return Err("agy history differs from destination".into());
        }
        Ok(page.into_iter().map(Evidence::observed).collect())
    }

    async fn prime(&mut self, channel: u64, from: u64) -> Result<Vec<u64>, Error> {
        use confirm::{HISTORY_PAGE, PROOF_IDS, bounded};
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
            let oldest = page.iter().map(|m| m.id).min();
            let done =
                !ids.is_empty() || page.len() < HISTORY_PAGE || oldest.is_some_and(|id| id < from);
            if before.is_none() {
                self.head = page;
            }
            before = oldest;
            if done {
                return Ok(ids);
            }
        }
    }
}

impl<P: Transport + Sync> ProbeRead for HistoryReader<'_, P> {
    fn credentials(&self) -> String {
        self.bot.to_string()
    }

    async fn recorded_floor(
        &self,
        channel: u64,
        floor: HistoryFloor,
    ) -> Result<Option<ObservedMessage>, String> {
        self.started.store(true, Relaxed);
        self.port.check_history_access(channel).await?;
        match floor {
            HistoryFloor::Empty => Ok(None),
            HistoryFloor::After(id) => Ok(self
                .port
                .history_message(channel, id)
                .await?
                .map(Evidence::observed)),
        }
    }

    async fn message(&self, channel: u64, id: u64) -> Result<Option<ObservedMessage>, String> {
        if let Some(found) = self.head.iter().find(|m| m.id == id) {
            return Ok(Some(found.clone()));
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

pub(super) async fn history_floor(
    port: &impl Transport,
    channel: u64,
) -> Result<HistoryFloor, String> {
    let page = confirm::bounded(port.history_before(channel, None)).await?;
    if page.iter().any(|evidence| evidence.channel != channel) {
        return Err("agy history differs from destination".into());
    }
    if let Some(latest) = page.iter().map(|evidence| evidence.id).max() {
        return Ok(HistoryFloor::After(latest));
    }
    confirm::bounded(port.check_history_access(channel)).await?;
    Ok(HistoryFloor::Empty)
}

pub(super) async fn guarded<T>(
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
