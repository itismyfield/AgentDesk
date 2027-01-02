use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::num::NonZeroU64;
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::plan::{
    DONE_SPLIT_VERSION, LOST_NOTICE, Piece, Plan, STEERING_NOTICE, UNCONFIRMED_NOTICE,
    UNREAD_NOTICE, hash,
};
use super::replay::{
    self, Error, Evidence, Post, Progress, Projection, Replay, SteeredInputs, Transport,
    abandon_image, guarded, post_recorded,
};
use super::saved_cards::{Shift, same_card};
use super::translate::{ThoughtPiece, Translations};
use crate::domain::provider_error::FailureCause;
use crate::services::agy_acp::dialect::Dialect;
use crate::services::agy_acp::relay::output::{
    Activity, RecordedPrompt, RecordedTerminal, RenderedActivity, StopReason, TurnOutput,
};
use crate::services::agy_acp::turn_outcome::{TurnFailure, is_generation_error_body};
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::provider::CancelToken;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::payload::echo_text;
use crate::services::tui_o::store::agy_delivery::{
    Attempt, Card, CardImage, CardWrite, Hash, Journal, Receipt, SPEECH_PIECE, Seal, Stage, State,
    Terminal, TranscriptSource, TurnKey, TurnLease,
};
use crate::services::tui_o::store::tool_card_switch::{Level, ToolCardSwitch as Display};
use crate::services::tui_o::store::{StoreError, damage};
use crate::services::tui_o::writer::input_facts::compact_end;
use crate::services::tui_o::writer::translate::warn_failure;
use crate::services::tui_o::writer::{confirm::bounded, deliver::POST_TIMEOUT};
use crate::services::turn_summary_line::{
    Footer, Outcome, failure_notice, quota::Quota, recovery, render, routine_failure_notice,
};

pub fn hash_echo(content: &str) -> Hash {
    hash(echo_text(content))
}

pub(in crate::services::chat) fn running_transcript(
    provider: &str,
    token_hash: &str,
    gate: &OwnershipGate,
    channel: u64,
    after: Option<u64>,
) -> Result<
    Option<(
        adk_runtime::services::transcript_view::LiveTranscriptView,
        Option<String>,
    )>,
    String,
> {
    use crate::services::agy_acp::relay::launch::recorded_state_for;
    use adk_runtime::services::transcript_view::{LiveTranscriptView, TranscriptView, TurnOrigin};

    let Some(display) = recorded_state_for(channel, provider) else {
        return Ok(None);
    };
    let Some(root) = crate::config::runtime_root() else {
        return Ok(None);
    };
    let assigned = crate::services::tui_o::cutover::with_boot_channels(|boot| {
        boot.map(|boot| {
            crate::services::tui_o::cutover::intake_route::relay_gate(boot, provider, channel)
        })
    });
    let gate = match &assigned {
        Some(Some(assigned)) => assigned.as_ref(),
        Some(None) => return Ok(None),
        None => gate,
    };
    display.read_transcript(&root, token_hash, gate, |source, prompt, revision| {
        let (source, inputs) = source;
        let Some(started) = replay::transcript_start(&source)
            .or_else(|| prompt.accepted_ms.and_then(DateTime::from_timestamp_millis))
        else {
            return Ok(None);
        };
        let key = prompt.ownership().0;
        let spans = prompt.output.live_tool_spans(started.timestamp_millis());
        let events = super::TranscriptMetadata::tool_events(&spans, &[]);
        let turn = TranscriptView {
            turn_id: crate::db::turns::discord_turn_id(channel, key.id.get()),
            session_key: Some(source.session_key),
            channel_id: Some(channel.to_string()),
            provider: Some(provider.into()),
            user_message: source.user_text,
            input_origin_ids: inputs,
            origin: source.person_wrote.then_some(TurnOrigin::Human),
            assistant_message: render_body(&prompt.output, Default::default()).body,
            created_at: started.to_rfc3339(),
            events: serde_json::to_value(&events).map_err(|err| err.to_string())?,
            ..Default::default()
        };
        let known = (after == Some(revision)).then_some(events.len());
        Ok(Some((
            LiveTranscriptView::new(turn, revision, known),
            source.channel_name,
        )))
    })
}

#[derive(Default)]
pub(super) struct ToolNotice(Option<(String, Option<i64>)>);

impl ToolNotice {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

    pub(super) async fn announce(&mut self, pool: &sqlx::PgPool, prompt: &RecordedPrompt) {
        let running = prompt.output.running_tool();
        if prompt.terminal.is_some() || self.0 == running {
            return;
        }
        let key = prompt.ownership().0;
        let (channel, nonce) = (key.destination.get(), key.nonce.to_string());
        let turn_id = crate::db::turns::discord_turn_id(channel, key.id.get());
        let started_at = (running.as_ref())
            .and_then(|(_, at)| DateTime::from_timestamp_millis((*at)?))
            .map(|at| at.to_rfc3339());
        let channel_id = channel.to_string();
        let sent = crate::db::dispatched_sessions::recorded_turn::announce_tool_pg(
            pool,
            (&channel_id, &nonce),
            &turn_id,
            (running.as_ref().map(|(name, _)| name.as_str()), started_at),
        );
        match tokio::time::timeout(Self::LIMIT, sent).await {
            Ok(Ok(())) => self.0 = running,
            Ok(Err(error)) => {
                tracing::warn!(channel_id = channel, %error, "running tool not announced");
            }
            Err(_) => tracing::warn!(channel_id = channel, "running tool notice timed out"),
        }
    }
}

pub(super) async fn delegation_progress(
    pool: &sqlx::PgPool,
    inputs: &[String],
    prompt: &RecordedPrompt,
) {
    let started = prompt.accepted_ms.is_some() || !prompt.output.screen_inputs.is_empty();
    if started
        && (prompt.terminal.is_none() || prompt.completed())
        && prompt.screen_pending.is_none()
        && !prompt.followup
    {
        crate::services::agents::delegation::observe_request_stage(
            pool,
            inputs,
            prompt.ownership().0.destination.get(),
            crate::services::agents::delegation::RequestStage::Read,
        )
        .await;
    }
    crate::services::agents::delegation::progress(
        pool,
        inputs,
        prompt.ownership().0.destination.get(),
        &prompt.output.body,
        !prompt.steered.is_empty(),
        None,
    )
    .await;
}

fn speech_cards(ordinal: usize, body_offset: usize, text: &str) -> Vec<RenderedActivity> {
    if text.trim().is_empty() || crate::utils::format::is_no_reply_only(text) {
        return Vec::new();
    }
    crate::domain::message_split::split_with_source_ranges(text)
        .into_iter()
        .filter(|(payload, _)| !payload.trim().is_empty())
        .enumerate()
        .map(|(index, (payload, _))| RenderedActivity {
            ordinal,
            tool_end: None,
            piece: SPEECH_PIECE + index,
            notice: false,
            body_offset,
            payload,
        })
        .collect()
}

impl super::TranscriptMetadata<'_> {
    #[cfg(feature = "test-support")]
    pub fn completed_events_for_test(
        output: &crate::services::agy_acp::relay::output::TurnOutput,
    ) -> Vec<crate::db::session_transcripts::SessionTranscriptEvent> {
        let rendered = render_body(output, Default::default());
        Self {
            final_start: rendered.final_start,
            ..Self::default()
        }
        .events(
            output.dialect.id(),
            crate::db::turns::TerminalOutcome::Completed,
            Some(&rendered.body),
        )
        .unwrap_or_default()
    }
}

struct RenderedBody {
    body: String,
    posted: usize,
    stripped: bool,
    final_start: Option<usize>,
}

fn render_body(output: &TurnOutput, mut boundaries: BTreeSet<usize>) -> RenderedBody {
    let full = &output.body;
    boundaries.retain(|offset| full.is_char_boundary(*offset));
    let split = boundaries.last().copied().unwrap_or(0);
    let mut body = String::new();
    let (mut start, mut posted, mut stripped) = (0, 0, false);
    boundaries.insert(full.len());
    let last = if output.dialect.streams() {
        let end = full.trim_end().len();
        output
            .activity
            .iter()
            .rev()
            .map(|(offset, _)| *offset)
            .find(|offset| *offset < end)
    } else {
        boundaries.extend(output.activity.iter().map(|(offset, _)| *offset));
        None
    };
    boundaries.extend(last);
    let mut final_start = None;
    for end in boundaries {
        if end > start {
            let (part, removed) = render_speech(output, &output.reply_text(start, end));
            body.push_str(&part);
            stripped |= removed;
            start = end;
        }
        if Some(end) == last && !body.trim().is_empty() {
            final_start = Some(body.len());
        }
        if end == split {
            posted = body.len();
        }
    }
    RenderedBody {
        body,
        posted,
        stripped,
        final_start,
    }
}

fn render_speech(output: &TurnOutput, mut text: &str) -> (String, bool) {
    use pulldown_cmark::{Event, Parser, Tag};
    const OPEN: &str = "[System Message]:";
    static END: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)\[End System Message\][ \t]*\r?$(?:\n(?:Current local time:[^\n]*(?:\n|\z))?(?:[ \t]*\r?\n)*)?").unwrap()
    });
    if output.dialect.streams() || !text.contains(OPEN) {
        return (discord_body(text), false);
    }
    let mut clean = String::new();
    let mut stripped = false;
    while let Some((start, _)) = text.match_indices(OPEN).find(|(pos, _)| {
        (*pos == 0 || text[..*pos].ends_with('\n'))
            && !Parser::new(text).into_offset_iter().any(|(event, span)| {
                span.contains(pos)
                    && matches!(
                        event,
                        Event::Start(Tag::CodeBlock(_) | Tag::BlockQuote) | Event::Code(_)
                    )
            })
    }) {
        let Some(end) = END.find_at(text, start + OPEN.len()) else {
            break;
        };
        clean.push_str(&text[..start]);
        let next = end
            .as_str()
            .find(OPEN)
            .map_or(end.end(), |i| end.start() + i);
        text = &text[next..];
        stripped = true;
    }
    clean.push_str(text);
    (discord_body(&clean), stripped)
}

fn discord_body(body: &str) -> String {
    use pulldown_cmark::{Event, LinkType, Parser, Tag};

    if !body.contains("file://") {
        return body.to_owned();
    }
    let mut result = String::with_capacity(body.len());
    let mut copied = 0;
    let mut events = Parser::new(body).into_offset_iter();
    while let Some((event, range)) = events.next() {
        let Event::Start(
            Tag::Link(LinkType::Inline, uri, _) | Tag::Image(LinkType::Inline, uri, _),
        ) = event
        else {
            continue;
        };
        if !uri.starts_with("file://") {
            continue;
        }
        let mut label = String::new();
        for (inner, inner_range) in events.by_ref() {
            match inner {
                Event::End(_) if inner_range == range => break,
                Event::Text(text) | Event::Code(text) => label.push_str(&text),
                Event::HardBreak | Event::SoftBreak => label.push(' '),
                _ => {}
            }
        }
        if label.is_empty() {
            label.push_str("파일");
        }
        if let Some((_, fragment)) = uri.split_once('#')
            && let Some(position) = fragment.strip_prefix('L')
            && let Some(line) = position.split(['-', 'C']).next()
            && !line.is_empty()
            && line.bytes().all(|ch| ch.is_ascii_digit())
            && !label.ends_with(&format!(":{line}"))
        {
            label.push(':');
            label.push_str(line);
        }
        let ticks = label.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(ticks + 1);
        let padding = if label.starts_with('`') || label.ends_with('`') {
            " "
        } else {
            ""
        };
        result.push_str(&body[copied..range.start]);
        result.push_str(&format!("{fence}{padding}{label}{padding}{fence}"));
        copied = range.end;
    }
    result.push_str(&body[copied..]);
    result
}

pub trait LiveTransport: Transport + Sync {
    fn activity(
        &self,
        channel: u64,
        id: NonZeroU64,
    ) -> impl Future<Output = Result<Option<Evidence>, String>> + Send;

    fn edit_activity(
        &self,
        channel: u64,
        id: NonZeroU64,
        previous: &Piece,
        next: &Piece,
    ) -> impl Future<Output = Post> + Send;
}

pub trait LatePort: LiveTransport + Send + 'static {
    fn late_port(&self) -> Self;
}

impl<P: LiveTransport + Clone + Send + 'static> LatePort for P {
    fn late_port(&self) -> Self {
        self.clone()
    }
}

fn live_piece(
    turn: TurnKey,
    ordinal: usize,
    piece: usize,
    offset: usize,
    text: String,
    origin: Option<&Origin>,
) -> Piece {
    let digest = Sha256::new()
        .chain_update(b"agy-live-v1")
        .chain_update(turn.destination.get().to_be_bytes())
        .chain_update(turn.id.get().to_be_bytes())
        .chain_update(turn.nonce.as_bytes())
        .chain_update((ordinal as u64).to_be_bytes())
        .chain_update((piece as u64).to_be_bytes());
    Piece::new(digest, offset..offset, text, origin)
}

pub(super) fn finish_translations(replay: &Replay<'_>, port: &impl LatePort) {
    let state = replay.journal.state();
    let turn = replay.lease.key;
    let Some(live) = &state.live else { return };
    let Some(owner) = Translations::take((turn, live.execution_nonce)) else {
        return;
    };
    let pending = owner.try_lock().ok().map(|work| work.requested.clone());
    if state.ended != Some(Stage::Complete)
        || replay.plan.done_body().is_none()
        || pending.as_ref().is_some_and(HashSet::is_empty)
    {
        return;
    }
    let channel = turn.destination.get();
    let (verify, epoch) = (replay.gate.subscribe(), replay.epoch);
    let mut changed = verify.clone();
    let (port, origin) = (port.late_port(), live.origin.clone());
    let Some(bot) = Transport::bot(&port) else {
        return;
    };
    let receipts: HashMap<_, _> = live
        .cards
        .iter()
        .filter_map(|c| {
            let key = (c.ordinal, c.piece);
            let known = pending.as_ref().is_none_or(|p| p.contains(&key));
            let r = c.receipt.as_ref()?;
            (known && r.bot == bot && c.translated_payload.is_none()).then(|| {
                (
                    (key.0, key.1, c.payload.clone()),
                    (r.message, c.body_offset),
                )
            })
        })
        .collect();
    let edit_last = async move {
        let mut work = std::mem::take(&mut *owner.lock().await);
        drop(owner);
        while let Some((slot, text)) = work.next().await {
            let Some(&(id, offset)) = receipts.get(&slot) else {
                continue;
            };
            let read = bounded(port.activity(channel, id)).await;
            if let Ok(Some(e)) = read
                && (e.id, e.channel, e.bot) == (id, channel, bot.get())
                && hash_echo(&e.content) == hash_echo(&slot.2)
                && verify.borrow().epoch() == Some(epoch)
            {
                let piece = |s| live_piece(turn, slot.0, slot.1, offset, s, origin.as_ref());
                let (before, after) = (piece(slot.2), piece(text));
                let request = port.edit_activity(channel, id, &before, &after);
                if !matches!(tokio::time::timeout(POST_TIMEOUT, request).await, Ok(Post::Created(ack)) if ack == id)
                {
                    warn_failure("agy", "late edit");
                }
            }
        }
    };
    tokio::spawn(async move {
        tokio::select! { biased; _ = changed.wait_for(|owner| owner.epoch() != Some(epoch)) => {}, () = edit_last => {} }
    });
}

pub struct LiveReplay<'a> {
    gate: &'a OwnershipGate,
    epoch: u64,
    pub(super) lease: TurnLease,
    execution: Uuid,
    origin: Option<&'a Origin>,
    journal: Journal<'a>,
    saved: Vec<Card>,
}

impl<'a> LiveReplay<'a> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn reserve_for_test(
        root: &Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        recorded: (Uuid, &[String], Option<&TranscriptSource>),
    ) {
        Self::reserve_recorded(root, gate, epoch, lease, recorded, None).unwrap();
    }

    pub(super) fn reserve_recorded(
        root: &Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        (execution, inputs, transcript): (Uuid, &[String], Option<&TranscriptSource>),
        origin: Option<&'a Origin>,
    ) -> Result<Self, Error> {
        Self::start((gate, epoch), (lease, execution), (origin, None), || {
            Journal::live_for(
                root,
                lease,
                (execution, inputs, transcript),
                origin,
                Some(
                    crate::services::tui_o::store::agy_delivery::recorded_provider(
                        origin, transcript,
                    ),
                ),
            )
        })
    }

    pub(super) fn open_recorded(
        root: &Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        execution: Uuid,
        origin: Option<&'a Origin>,
    ) -> Result<Self, Error> {
        Self::start((gate, epoch), (lease, execution), (origin, None), || {
            Journal::live_for(root, lease, (execution, &[], None), origin, None)
        })
        .map(|live| Self {
            saved: live.cards().to_vec(),
            ..live
        })
    }

    pub(super) fn start(
        (gate, epoch): (&'a OwnershipGate, u64),
        (lease, execution): (TurnLease, Uuid),
        (origin, cancel): (Option<&'a Origin>, Option<&CancelToken>),
        open: impl FnOnce() -> Result<Journal<'a>, StoreError>,
    ) -> Result<Self, Error> {
        let admit = || match cancel {
            Some(token) => token
                .with_live_admission(open)
                .ok_or_else(|| StoreError::Rejected("agy reservation cancelled".into()))?,
            None => open(),
        };
        let journal = gate
            .admit(|now| (now == epoch).then(admit))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Self {
            gate,
            epoch,
            lease,
            execution,
            origin,
            journal,
            saved: Vec::new(),
        })
    }

    pub(super) fn capture(
        &mut self,
        root: &Path,
        output: &TurnOutput,
        terminal: Option<&(u64, RecordedTerminal)>,
    ) -> Result<Vec<ThoughtPiece>, Error> {
        let channel = self.lease.key.destination.get();
        let mut known = self.changes();
        self.record(visible_cards(root, channel, output, terminal, &mut known))
    }

    pub(super) fn record(&mut self, cards: Vec<VisibleCard>) -> Result<Vec<ThoughtPiece>, Error> {
        let mut added = Vec::new();
        for card in cards {
            let previous = self.cards().len();
            self.queue(card.activity, card.show, card.image)?;
            if card.thought
                && let Some(new) = self.cards().get(previous)
                && let Some(write) = &new.pending
            {
                added.push((new.ordinal, new.piece, write.payload.clone()));
            }
        }
        Ok(added)
    }

    pub(super) fn changes(&self) -> CardChanges {
        let live = self
            .journal
            .state()
            .live
            .as_ref()
            .expect("open live journal");
        CardChanges {
            saved: self.saved.clone(),
            shift: None,
            tool_ends: live
                .cards
                .iter()
                .filter(|c| !c.speech())
                .filter_map(|c| Some((c.ordinal, c.activity_end?)))
                .collect(),
            hidden_through: live.hidden_through,
            posted: self.posted_speech(),
            images: live
                .cards
                .iter()
                .filter_map(|card| Some(card.image.as_ref()?.key.clone()))
                .collect(),
            seen: live
                .cards
                .iter()
                .map(|card| {
                    (
                        (card.ordinal, card.piece),
                        (!card.omitted() && card.translated_payload.is_none()).then(String::new),
                    )
                })
                .collect(),
        }
    }

    pub(super) fn screen_notices(&self) -> Vec<(usize, usize, String)> {
        use crate::services::agy_acp::relay::launch::Screen;
        self.cards()
            .iter()
            .filter(|card| card.piece == SPEECH_PIECE)
            .filter_map(|card| {
                let text = card
                    .pending
                    .as_ref()
                    .map_or(card.payload.as_str(), |write| &write.payload)
                    .trim();
                let notice = Screen::is_notice(text);
                #[cfg(unix)]
                let notice = notice
                    || crate::services::chat::watch::activity::choice_window::is_trust_window_text(
                        text,
                    );
                notice.then(|| (card.ordinal, card.body_offset, text.to_owned()))
            })
            .collect()
    }

    fn posted_speech(&self) -> BTreeSet<usize> {
        let speech = self.cards().iter().filter(|card| card.speech());
        speech.map(|card| card.body_offset).collect()
    }

    pub(super) fn cards(&self) -> &[Card] {
        let live = self.journal.state().live.as_ref();
        live.map_or(&[], |live| &live.cards)
    }

    pub(super) fn apply_translations(
        &mut self,
        translations: &mut Translations,
    ) -> Result<bool, Error> {
        let mut changed = false;
        while let Some((ordinal, piece, text)) = translations.next_ready() {
            match self.apply_translation(ordinal, piece, text) {
                Ok(applied) => changed |= applied,
                Err(Error::Authority) => return Err(Error::Authority),
                Err(error) => tracing::warn!(?error, "agy thinking edit remains in custody"),
            }
        }
        Ok(changed)
    }

    pub(super) fn apply_translation(
        &mut self,
        ordinal: usize,
        piece: usize,
        translated: String,
    ) -> Result<bool, Error> {
        if self.journal.state().sealed() {
            return Ok(false);
        }
        let Some(index) = self.cards().iter().position(|card| {
            card.ordinal == ordinal
                && card.piece == piece
                && !card.omitted()
                && card.translated_payload.is_none()
        }) else {
            return Ok(false);
        };
        self.commit(|state| state.card_mut(index).translated_payload = Some(translated))?;
        Ok(true)
    }

    pub(super) fn queue(
        &mut self,
        activity: RenderedActivity,
        show: bool,
        image: Option<CardImage>,
    ) -> Result<Progress, Error> {
        if self.journal.state().sealed() {
            return Err(damage("agy activity cannot change a sealed turn").into());
        }
        if activity.payload.trim().is_empty() || activity.payload.encode_utf16().count() > 2000 {
            return Err(damage("invalid agy activity payload").into());
        }
        let live = self
            .journal
            .state()
            .live
            .as_ref()
            .expect("open live journal");
        let card = live
            .cards
            .iter()
            .position(|card| card.ordinal == activity.ordinal && card.piece == activity.piece);
        match publication(
            card.is_some() || image.is_some(),
            live.hidden_through,
            activity.ordinal,
            show,
        ) {
            Publication::Skip => return Ok(Progress::Complete),
            Publication::Hide => {
                return self.commit(|state| {
                    state
                        .live
                        .as_mut()
                        .expect("open live journal")
                        .hidden_through = Some(activity.ordinal);
                });
            }
            Publication::Show => {}
        }
        let activity_end = activity
            .notice
            .then_some(activity.ordinal)
            .or(activity.tool_end);
        let write = CardWrite {
            payload: activity.payload,
            attempt: Attempt::Prepared,
        };
        let posted = card.is_some_and(|index| live.cards[index].receipt.is_some());
        if let Some(index) = card {
            let old = &live.cards[index];
            if old.body_offset != activity.body_offset
                && !same_card(old, &write.payload, image.as_ref())
            {
                return Err(damage("agy activity moved within its turn").into());
            }
            if old.omitted() || old.translated_payload.is_some() {
                return Ok(Progress::Complete);
            }
            if let Some(pending) = &old.pending {
                let desired = (pending.payload != write.payload).then_some(write.payload);
                if old.desired == desired && old.activity_end == activity_end {
                    return Ok(Progress::Complete);
                }
                return self.keep(posted, |state| {
                    let card = state.card_mut(index);
                    card.desired = desired;
                    card.activity_end = activity_end;
                });
            }
            if old.payload == write.payload {
                if old.activity_end != activity_end {
                    return self.keep(posted, |state| {
                        state.card_mut(index).activity_end = activity_end
                    });
                }
                return Ok(Progress::Complete);
            }
        }
        self.keep(posted, |state| {
            let live = state.live.as_mut().expect("open live journal");
            match card {
                Some(index) => {
                    live.cards[index].activity_end = activity_end;
                    live.cards[index].pending = Some(write);
                }
                None => live.cards.push(Card {
                    image,
                    ordinal: activity.ordinal,
                    activity_end,
                    piece: activity.piece,
                    body_offset: activity.body_offset,
                    payload: String::new(),
                    receipt: None,
                    pending: Some(write),
                    desired: None,
                    translated_payload: None,
                }),
            }
        })
    }

    pub(super) async fn seal_answer(
        &mut self,
        root: &Path,
        prompt: &RecordedPrompt,
        projection: &impl Projection,
        port: &impl LiveTransport,
    ) -> Result<Plan, Error> {
        if self.sealed() {
            return self.seal(prompt, None, SteeredInputs::default(), None);
        }
        let channel = self.lease.key.destination.get();
        let live = self.journal.state().live.as_ref();
        let own = live.and_then(|live| live.transcript.clone());
        let (times, dated, source) = prompt.closing(root, own)?;
        let shown = times.filter(|_| dated);
        let quota = match dated {
            true => recorded_quota(prompt, source.as_ref(), projection).await,
            false => None,
        };
        let steering = projection.steering(prompt).await;
        let steering = steering.map_err(|error| {
            StoreError::Io(std::io::Error::new(std::io::ErrorKind::WouldBlock, error))
        })?;
        let full = &prompt.output.body;
        if prompt.failure.is_some()
            || !matches!(
                &prompt.terminal,
                Some((_, RecordedTerminal::Stop(StopReason::EndTurn)))
            )
            || !full.contains(['|', '['])
        {
            return self.seal(prompt, shown, steering, quota);
        }
        let rendered = render_body(&prompt.output, self.posted_speech());
        let raw = rendered.body[rendered.posted..].to_owned();
        let display = if raw.is_empty() {
            None
        } else {
            let turn = times.map(|(start, end)| {
                let start = prompt.accepted_ms.unwrap_or(start.timestamp_millis());
                (start, end.timestamp_millis())
            });
            port.answer_display(channel, turn, &raw)
                .await
                .map(|display| (raw, display))
        };
        self.seal_with_display(prompt, shown, steering, quota, display)
    }

    pub(crate) fn seal(
        &mut self,
        prompt: &RecordedPrompt,
        times: Option<(DateTime<Utc>, DateTime<Utc>)>,
        steering: SteeredInputs,
        quota: Option<Quota>,
    ) -> Result<Plan, Error> {
        self.seal_with_display(prompt, times, steering, quota, None)
    }

    fn seal_with_display(
        &mut self,
        prompt: &RecordedPrompt,
        times: Option<(DateTime<Utc>, DateTime<Utc>)>,
        steering: SteeredInputs,
        quota: Option<Quota>,
        display: Option<(String, String)>,
    ) -> Result<Plan, Error> {
        if prompt.ownership() != (self.lease.key, self.execution) {
            return Err(damage("agy prompt differs from activity custody").into());
        }
        if self.journal.state().sealed() {
            let mut plan = Plan::restore(self.journal.state())?;
            plan.accepted_ms = prompt.accepted_ms;
            return Ok(plan);
        }
        let Some((last_seq, terminal)) = &prompt.terminal else {
            return Err(Error::Unconfirmed("agy prompt is not terminal".into()));
        };
        let dialect = prompt.output.dialect;
        let unconfirmed = dialect.streams() && prompt.unconfirmed;
        let with_notice = |mut footer: String, restored: bool, cancelled: bool, completed: bool| {
            let lost = prompt.context_lost.then(|| LOST_NOTICE.to_owned());
            let restored = restored.then(|| recovery::notice(prompt.recovery_pairs, cancelled));
            for (mark, notice) in ["\n-# ", " "]
                .into_iter()
                .zip(lost.into_iter().chain(restored))
            {
                footer.push_str(mark);
                footer.push_str(&notice);
            }
            for notice in [
                unconfirmed.then_some(UNCONFIRMED_NOTICE),
                steering.refused.then_some(STEERING_NOTICE),
                (steering.unread && completed).then_some(UNREAD_NOTICE),
            ]
            .into_iter()
            .flatten()
            {
                footer.push_str("\n-# ");
                footer.push_str(notice);
            }
            footer
        };
        let stop = match terminal {
            RecordedTerminal::Stop(stop) => stop,
            RecordedTerminal::Refused | RecordedTerminal::Exited => &StopReason::Refusal,
        };
        let routine = self
            .journal
            .state()
            .live
            .as_ref()
            .is_some_and(|live| live.inputs.iter().any(|id| id.starts_with("routine:")));
        let failure = prompt.failure.as_ref();
        let RenderedBody {
            mut body,
            mut posted,
            stripped,
            mut final_start,
        } = render_body(&prompt.output, self.posted_speech());
        if !body.trim().is_empty()
            && (!stripped || !crate::utils::format::is_no_reply_only(&body))
            && matches!(stop, StopReason::MaxTokens | StopReason::MaxTurnRequests)
        {
            let name = if dialect.streams() {
                dialect.label()
            } else {
                "agy"
            };
            body.push_str(&format!("\n\n({name} 답이 길이 한도에서 잘렸어요.)"));
        }
        if prompt.compact && !unconfirmed {
            let aborted =
                *stop == StopReason::Cancelled || prompt.interruption() == Some(Outcome::Cancelled);
            let done = !aborted
                && failure.is_none()
                && *stop == StopReason::EndTurn
                && !prompt.output.compaction_failed();
            let blank = body.trim().is_empty();
            if !done || blank && !prompt.context_lost {
                let end = compact_end(done, aborted);
                if blank {
                    posted = 0;
                    body = end.into();
                } else {
                    body.push_str("\n\n");
                    body.push_str(end);
                }
            }
        }
        let cancelled = *stop == StopReason::Cancelled && !prompt.retry_tool_attempted;
        let generation_error = failure.is_some_and(TurnFailure::is_generation_error)
            || body.get(posted..).is_some_and(is_generation_error_body);
        let routine_missing_answer = routine
            && !cancelled
            && !prompt.followup
            && !prompt.compact
            && prompt.output.final_answer_text().trim().is_empty();
        let completed = failure.is_none()
            && !generation_error
            && !routine_missing_answer
            && !prompt.retry_tool_attempted
            && matches!(
                stop,
                StopReason::EndTurn | StopReason::MaxTokens | StopReason::MaxTurnRequests
            );
        if generation_error {
            body.truncate(posted);
            final_start = final_start.filter(|&start| start <= body.len());
        }
        if body.trim().is_empty()
            && (cancelled && !dialect.streams()
                || !prompt.followup
                    && !routine
                    && !generation_error
                    && !prompt.retry_tool_attempted
                    && (dialect.streams()
                        || completed && stripped
                        || *stop == StopReason::EndTurn
                            && completed
                            && prompt
                                .output
                                .activity
                                .iter()
                                .any(|(_, item)| matches!(item, Activity::Tool(_)))))
        {
            posted = 0;
            body = "NO_REPLY".into();
        }
        let silent = prompt.followup
            && failure.is_none()
            && !generation_error
            && prompt.output.screen_error.is_none()
            && body.trim().is_empty();
        if silent {
            posted = 0;
            body.clear();
        }
        let mut answered = !body.trim().is_empty();
        let background = prompt.background();
        let interruption = prompt
            .interruption()
            .filter(|_| dialect.streams() && !background && !unconfirmed);
        let outcome = match (interruption, stop) {
            (Some(outcome), _) => outcome,
            _ if prompt.retry_tool_attempted || generation_error || routine_missing_answer => {
                Outcome::Failed
            }
            _ if silent || completed && answered => Outcome::Completed,
            (_, StopReason::Other(_)) => {
                return Err(Error::Unconfirmed("agy stop reason not recognized".into()));
            }
            (_, StopReason::Cancelled) => Outcome::Cancelled,
            _ => Outcome::Failed,
        };
        if routine && outcome == Outcome::Failed {
            body.truncate(posted);
            final_start = final_start.filter(|&start| start <= body.len());
            answered = !body.trim().is_empty();
        }
        let mut footer = prompt.output.summary_footer(
            outcome,
            times.and_then(|(started, ended)| (ended - started).num_milliseconds().try_into().ok()),
            times.map(|(started, _)| started),
            times.map(|(_, ended)| ended),
            quota,
        );
        let model = prompt
            .claude_model_missing()
            .then_some(crate::services::turn_summary_line::CLAUDE_MODEL_NOTICE);
        if interruption.is_none()
            && let Some(message) = model.or(prompt.output.screen_error)
        {
            footer.push('\n');
            footer.push_str(message);
        } else if outcome == Outcome::Failed
            && !(prompt.screen_pending.is_some() && matches!(terminal, RecordedTerminal::Refused))
        {
            let cause = failure.map_or(FailureCause::Other, |failure| failure.cause());
            let reset = failure.and_then(|failure| failure.resets());
            footer.push('\n');
            if routine {
                footer.push_str(&routine_failure_notice(prompt.answer_retry, cause, reset));
            } else {
                footer.push_str(&failure_notice(cause, reset));
            }
        } else if cancelled && background {
            footer.push_str("\n-# 백그라운드 작업도 끝났어요.");
        }
        let display = display
            .filter(|(raw, _)| {
                !silent
                    && answered
                    && outcome == Outcome::Completed
                    && body.get(posted..) == Some(raw.as_str())
            })
            .and_then(|(_, text)| {
                if text.trim().is_empty() {
                    posted = body.len();
                    None
                } else {
                    Some(text)
                }
            });
        let terminal = if silent || answered {
            Terminal::Done {
                conversation: prompt.conversation,
                sha256: hash(&body),
                body,
                split_version: DONE_SPLIT_VERSION,
                posted,
            }
        } else {
            Terminal::Failed
        };
        let done = matches!(&terminal, Terminal::Done { .. });
        let restored = !silent && prompt.recovery_pairs > 0 && (done || !prompt.context_lost);
        let mut members = steering.joined;
        if cancelled && let Some(pending) = &prompt.screen_pending {
            members.extend(pending);
        }
        let seal = Seal {
            steered: members.into_iter().collect(),
            key: self.lease.key,
            last_seq: *last_seq,
            terminal,
        };
        let plan = self.save_seal(
            seal,
            if silent {
                String::new()
            } else {
                with_notice(footer, restored, cancelled, outcome == Outcome::Completed)
            },
            Some(prompt),
            final_start.filter(|_| answered && !silent && !prompt.compact),
            display,
        )?;
        if restored && dialect.streams() {
            recovery::publish(dialect.id(), self.lease.key.destination.get(), 0);
        }
        Ok(plan)
    }

    pub(super) fn discard_unsent(self) -> Result<(), Error> {
        self.gate
            .admit(|now| (now == self.epoch).then(|| self.journal.discard_unsealed()))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(())
    }

    pub(super) fn seal_unsent(&mut self, cause: FailureCause) -> Result<Plan, Error> {
        self.seal_refused(&failure_notice(cause, None))
    }

    pub(super) fn seal_refused(&mut self, notice: &str) -> Result<Plan, Error> {
        self.seal_unstarted(format!(
            "{}\n{notice}",
            render(Outcome::Failed, Footer::default())
        ))
    }

    pub(super) fn seal_recovered(&mut self, waiting: bool) -> Result<Plan, Error> {
        if waiting {
            self.seal_unstarted(String::new())
        } else {
            self.seal_unsent(FailureCause::Other)
        }
    }

    fn seal_unstarted(&mut self, footer: String) -> Result<Plan, Error> {
        if self.journal.state().sealed() {
            let plan = Plan::restore(self.journal.state())?;
            if plan.last_seq != 0 {
                return Err(damage("agy sent custody cannot be sealed unsent").into());
            }
            return Ok(plan);
        }
        if !self.cards().is_empty() {
            return Err(damage("agy observed custody cannot be sealed unsent").into());
        }
        self.save_failed(0, footer)
    }

    pub(super) fn seal_interrupted(&mut self, notice: &str) -> Result<Plan, Error> {
        let footer = format!("{}\n{notice}", render(Outcome::Failed, Footer::default()));
        self.save_failed(1, footer)
    }

    fn save_failed(&mut self, last_seq: u64, footer: String) -> Result<Plan, Error> {
        let seal = Seal {
            steered: Vec::new(),
            key: self.lease.key,
            last_seq,
            terminal: Terminal::Failed,
        };
        self.save_seal(seal, footer, None, None, None)
    }

    fn save_seal(
        &mut self,
        seal: Seal,
        footer: String,
        prompt: Option<&RecordedPrompt>,
        final_start: Option<usize>,
        display: Option<String>,
    ) -> Result<Plan, Error> {
        let output = prompt.map(|p| &p.output);
        let live = self.journal.state().live.as_ref();
        let resumed = live
            .and_then(|live| live.transcript.as_ref())
            .is_some_and(|source| !source.resumed.is_empty());
        let opening = output.is_some_and(|out| out.opening_answered && resumed);
        let answered_inputs: std::collections::BTreeSet<_> = seal
            .steered
            .iter()
            .copied()
            .filter(|id| output.is_some_and(|out| out.answered_inputs.contains(id)))
            .chain(opening.then_some(seal.key.id.get()))
            .collect();
        let mut plan = Plan::record_with_display(
            seal,
            self.origin,
            Some(footer),
            output.and_then(TurnOutput::token_usage),
            display,
        )
        .and_then(|plan| {
            let (spans, thoughts) = self
                .journal
                .state()
                .live
                .as_ref()
                .and_then(|live| live.transcript.as_ref())
                .zip(output)
                .map(|(source, out)| {
                    let started =
                        replay::transcript_start(source).map(|start| start.timestamp_millis());
                    (out.recorded_tool_spans(started), out.recorded_thoughts())
                })
                .unwrap_or_default();
            plan.with_metadata(
                output
                    .and_then(|o| o.model.as_ref())
                    .map(|model| model.id.clone()),
                spans,
                thoughts,
                final_start,
                prompt.is_some_and(RecordedPrompt::permission_timeout),
                prompt.is_some_and(|p| p.answer_retry),
                answered_inputs.into_iter().collect(),
            )
        })
        .map_err(damage)?;
        plan.accepted_ms = prompt.and_then(|p| p.accepted_ms);
        let inputs = output.map_or(&[][..], |o| o.screen_inputs.as_slice());
        self.gate
            .admit(|now| {
                (now == self.epoch).then(|| self.journal.seal_with_inputs(plan.stamp(), inputs))
            })
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(plan)
    }

    pub(super) fn sealed(&self) -> bool {
        self.journal.state().sealed()
    }

    pub(super) fn may_recover(&self) -> bool {
        !self.sealed() && self.cards().is_empty()
    }

    pub(super) async fn drain_all(
        &mut self,
        port: &impl LiveTransport,
        delivery: &impl crate::services::tui_o::writer::DeliveryLease,
    ) -> Result<Progress, Error> {
        for index in 0..self.cards().len() {
            for _ in 0..3 {
                match self.advance(index, port, delivery).await? {
                    Progress::More => {}
                    Progress::Complete => break,
                    held @ (Progress::Held(_) | Progress::UnconfirmedPost(_)) => return Ok(held),
                }
            }
        }
        Ok(if self.journal.state().cards_settled() {
            Progress::Complete
        } else {
            Progress::Held("agy activity remains in custody".into())
        })
    }

    pub(super) fn validate_plan(&self, plan: &Plan) -> Result<(), StoreError> {
        self.journal.state().validate_plan(plan.stamp())
    }

    pub(super) fn into_replay<'b>(self, plan: &'b Plan) -> Replay<'b>
    where
        'a: 'b,
    {
        Replay {
            gate: self.gate,
            epoch: self.epoch,
            lease: self.lease,
            plan,
            journal: self.journal,
        }
    }

    pub(super) fn from_replay(replay: Replay<'a>) -> Result<Self, StoreError> {
        let execution = replay
            .journal
            .state()
            .live
            .as_ref()
            .ok_or_else(|| damage("recorded activity journal has no execution custody"))?
            .execution_nonce;
        Ok(Self {
            gate: replay.gate,
            epoch: replay.epoch,
            lease: replay.lease,
            execution,
            origin: replay.plan.stamp().recorded.output_origin.as_ref(),
            journal: replay.journal,
            saved: Vec::new(),
        })
    }

    pub(crate) async fn advance(
        &mut self,
        index: usize,
        port: &impl LiveTransport,
        lease: &impl crate::services::tui_o::writer::DeliveryLease,
    ) -> Result<Progress, Error> {
        let state = self.journal.state();
        let Some(card) = self.cards().get(index).filter(|card| !card.omitted()) else {
            return Ok(Progress::Complete);
        };
        let required = card.pending.is_some();
        let Some(pending) = card.pending.clone().or_else(|| translation_edit(card)) else {
            return Ok(Progress::Complete);
        };
        if card.image.is_some() && pending.attempt != Attempt::Prepared {
            let reason = "delivery stopped during the upload";
            return abandon_image((self.gate, self.epoch), &mut self.journal, index, reason);
        }
        let channel = self.lease.key.destination.get();
        let serial = (1 << 62) + u64::try_from(index).map_err(|_| Error::Authority)?;
        let (gate, epoch, key) = (self.gate, self.epoch, self.lease.key);
        let Some(bot) = port.bot().filter(|bot| {
            card.receipt
                .as_ref()
                .is_none_or(|receipt| receipt.bot == *bot)
        }) else {
            if !required {
                return self.finish_edits(index);
            }
            let handed_off = card.receipt.is_none() && pending.attempt != Attempt::Prepared;
            return replay::missing_bot(
                port,
                (gate, epoch),
                &self.journal,
                Some(index),
                serial,
                handed_off,
            );
        };
        let Some(hold) = lease.try_acquire(channel, serial) else {
            return Ok(Progress::Held("agy delivery lease busy".into()));
        };
        let mut next = self.piece(card, &pending.payload);
        let first_speech = self.cards().iter().position(Card::speech);
        if first_speech == Some(index) {
            next.reply_to = key.discord_message();
        }
        if let Some(image) = &card.image {
            let bytes = STANDARD
                .decode(&image.data)
                .map_err(|_| damage("invalid recorded image"))?;
            next.attachment = Some((image.filename.clone(), bytes));
        }
        let attempt = pending.attempt;
        let receipt = card.receipt.clone();
        let message = if let Some(receipt) = receipt.as_ref() {
            let previous = self.piece(card, &card.payload);
            let edited = self
                .edit(index, port, receipt, attempt, &previous, &next)
                .await?;
            if !edited {
                return self.finish_edits(index);
            }
            receipt.message
        } else {
            let ready = !card.speech()
                && (state.sealed()
                    || self.cards()[index + 1..]
                        .iter()
                        .any(|c| c.speech() && c.receipt.is_none()));
            let slot = (Some(index), serial, attempt);
            match post_recorded((gate, epoch), &mut self.journal, port, &next, bot, slot).await? {
                Ok(message) => message,
                Err(progress @ (Progress::UnconfirmedPost(_) | Progress::Held(_))) if ready => {
                    if next.attachment.is_some() {
                        return abandon_image(
                            (gate, epoch),
                            &mut self.journal,
                            index,
                            "image history unavailable",
                        );
                    }
                    let witness = match self.cards()[index].pending.as_ref().unwrap().attempt {
                        Attempt::HandedOffWithHistory { floor, bot: saved } if saved == bot => {
                            Some((floor, bot))
                        }
                        Attempt::Prepared => {
                            if guarded(gate, epoch, replay::history_floor(port, channel), || Ok(()))
                                .await?
                                .is_err()
                            {
                                return Ok(progress);
                            }
                            None
                        }
                        _ => return Ok(progress),
                    };
                    self.commit(|s| s.set_attempt(Some(index), Attempt::Omitted(witness)))?;
                    tracing::warn!(
                        channel,
                        serial,
                        ?progress,
                        "agy display closed with source retained"
                    );
                    replay::clear_post_alarm(port, key, Some(serial));
                    return Ok(Progress::Complete);
                }
                Err(progress) => return Ok(progress),
            }
        };
        let result = self.keep(receipt.is_some(), |state| {
            state.reposted.retain(|post| *post != serial);
            let card = state.card_mut(index);
            if let Some(image) = &mut card.image {
                image.data.clear();
            }
            card.payload = pending.payload;
            card.receipt = Some(Receipt { message, bot });
            card.pending = card
                .desired
                .take()
                .filter(|payload| payload != &card.payload)
                .map(|payload| CardWrite {
                    payload,
                    attempt: Attempt::Prepared,
                });
        });
        if result.is_ok() && receipt.is_none() {
            replay::clear_post_alarm(port, key, Some(serial));
        }
        drop(hold);
        result
    }

    fn finish_edits(&mut self, index: usize) -> Result<Progress, Error> {
        self.commit(|state| {
            let card = state.card_mut(index);
            card.pending = None;
            card.desired = None;
            card.translated_payload = Some(card.payload.clone());
        })?;
        Ok(Progress::Complete)
    }

    async fn edit(
        &mut self,
        index: usize,
        port: &impl LiveTransport,
        receipt: &Receipt,
        mut attempt: Attempt,
        previous: &Piece,
        next: &Piece,
    ) -> Result<bool, Error> {
        let channel = self.lease.key.destination.get();
        let message = receipt.message;
        loop {
            let read = bounded(port.activity(channel, message));
            let Ok(Some(found)) = guarded(self.gate, self.epoch, read, || Ok(())).await? else {
                return Ok(false);
            };
            if (found.id, found.channel, found.bot) != (message, channel, receipt.bot.get()) {
                return Ok(false);
            }
            let current = echo_text(&found.content);
            if current == echo_text(&next.payload) {
                return Ok(true);
            }
            if current != echo_text(&previous.payload) {
                return Ok(false);
            }
            let request = guarded(
                self.gate,
                self.epoch,
                port.edit_activity(channel, message, previous, next),
                || {
                    if attempt == Attempt::Prepared {
                        self.journal.commit(|state| {
                            state.card_mut(index).pending = Some(CardWrite {
                                payload: next.payload.clone(),
                                attempt: Attempt::HandedOff,
                            });
                        })?;
                    }
                    Ok(())
                },
            );
            match tokio::time::timeout(POST_TIMEOUT, request)
                .await
                .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?
            {
                Post::Created(id) if id == message => return Ok(true),
                Post::NotSent(_) => return Ok(false),
                Post::Withheld(reason) => return Err(Error::Unconfirmed(reason)),
                _ if attempt == Attempt::Prepared => attempt = Attempt::HandedOff,
                _ => return Ok(false),
            }
        }
    }

    fn piece(&self, card: &Card, text: &str) -> Piece {
        let mut piece = live_piece(
            self.lease.key,
            card.ordinal,
            card.piece,
            card.body_offset,
            text.to_owned(),
            self.origin,
        );
        piece.title =
            (card.speech() && card.activity_end == Some(card.ordinal)).then_some("답변 대기");
        piece
    }

    fn commit(&mut self, update: impl FnOnce(&mut State)) -> Result<Progress, Error> {
        replay::commit((self.gate, self.epoch), &mut self.journal, update)
    }

    fn keep(&mut self, posted: bool, update: impl FnOnce(&mut State)) -> Result<Progress, Error> {
        if !posted {
            return self.commit(update);
        }
        replay::admitted((self.gate, self.epoch), || self.journal.stage(update))
    }
}

enum Publication {
    Show,
    Hide,
    Skip,
}

async fn recorded_quota(
    prompt: &RecordedPrompt,
    source: Option<&TranscriptSource>,
    projection: &impl Projection,
) -> Option<Quota> {
    let channel = prompt.ownership().0.destination.get();
    let dialect = prompt.output.dialect;
    let default_profile = source.is_some_and(|source| source.default_usage_profile);
    let profile = source.and_then(|source| {
        use adk_runtime::services::provider_auth_profile::DEFAULT_PROFILE_ID;
        source
            .usage_profile_id
            .as_deref()
            .or_else(|| default_profile.then_some(DEFAULT_PROFILE_ID))
    });
    if let Some(pool) = projection.usage_pool()
        && match dialect {
            Dialect::Agy => default_profile,
            Dialect::Claude => true,
            Dialect::Codex => profile.is_some(),
        }
        && crate::services::chat::runtime_store::usage_footer::enabled(Some(pool), channel).await
    {
        use crate::services::turn_summary_line::quota;

        match dialect.streams() {
            true => {
                prompt
                    .output
                    .stream_quota((dialect.id(), profile), channel, chrono::Utc::now())
            }
            false => {
                let model = prompt.output.model.as_ref().map(|model| model.id.as_str());
                quota::antigravity::for_recorded_prompt(pool, model).await
            }
        }
    } else {
        None
    }
}

fn publication(pinned: bool, hidden: Option<usize>, ordinal: usize, show: bool) -> Publication {
    if pinned {
        Publication::Show
    } else if hidden.is_some_and(|end| ordinal <= end) {
        Publication::Skip
    } else if show {
        Publication::Show
    } else {
        Publication::Hide
    }
}

pub(super) struct CardChanges {
    saved: Vec<Card>,
    shift: Option<Shift>,
    tool_ends: HashMap<usize, usize>,
    hidden_through: Option<usize>,
    posted: BTreeSet<usize>,
    images: HashSet<String>,
    seen: HashMap<(usize, usize), Option<String>>,
}

impl CardChanges {
    pub(super) fn verify_screen(
        &mut self,
        root: &Path,
        channel: u64,
        prompt: &RecordedPrompt,
        saved: &[Card],
    ) -> Result<(), String> {
        if saved.is_empty() {
            return Ok(());
        }
        let held = std::mem::take(&mut self.saved);
        let cards = visible_cards(
            root,
            channel,
            &prompt.output,
            prompt.terminal.as_ref(),
            self,
        );
        self.saved = held;
        for old in saved {
            let payload = old
                .pending
                .as_ref()
                .map_or(&old.payload, |pending| &pending.payload);
            if !cards.iter().any(|new| {
                let card = &new.activity;
                old.ordinal == card.ordinal
                    && old.piece == card.piece
                    && old.body_offset == card.body_offset
                    && (!old.speech() || payload == &card.payload)
            }) {
                return Err("agy screen transcript differs from published activity".into());
            }
        }
        Ok(())
    }

    pub(super) fn retain(&mut self, card: &mut VisibleCard) -> bool {
        let activity = &card.activity;
        let key = (activity.ordinal, activity.piece);
        let existed = self.seen.contains_key(&key);
        match publication(
            existed || card.image.is_some(),
            self.hidden_through,
            activity.ordinal,
            card.show,
        ) {
            Publication::Skip => false,
            Publication::Hide => {
                self.hidden_through = Some(activity.ordinal);
                true
            }
            Publication::Show => {
                let Some(previous) = self.seen.entry(key).or_insert_with(|| Some(String::new()))
                else {
                    return false;
                };
                let extended = activity
                    .tool_end
                    .is_some_and(|end| self.tool_ends.insert(activity.ordinal, end) != Some(end));
                if !extended && *previous == activity.payload {
                    return false;
                }
                previous.clone_from(&activity.payload);
                if !existed && activity.piece >= SPEECH_PIECE {
                    self.posted.insert(activity.body_offset);
                }
                card.show = true;
                true
            }
        }
    }
}

pub(super) struct VisibleCard {
    image: Option<CardImage>,
    pub activity: RenderedActivity,
    pub thought: bool,
    pub show: bool,
}

pub(super) fn visible_cards(
    root: &Path,
    channel: u64,
    output: &TurnOutput,
    terminal: Option<&(u64, RecordedTerminal)>,
    known: &mut CardChanges,
) -> Vec<VisibleCard> {
    let finished = matches!(
        terminal,
        Some((
            _,
            RecordedTerminal::Stop(
                StopReason::EndTurn | StopReason::MaxTokens | StopReason::MaxTurnRequests
            )
        ))
    );
    let level = |display: Display| display.policy().effective(&display.status(root, channel));
    let tool_level = level(Display::Tool);
    let tools = tool_level != Level::Off;
    let thoughts = level(Display::Thinking) != Level::Off;
    let saved = std::mem::take(&mut known.saved);
    if !saved.is_empty() {
        known.shift = Shift::find(&saved, output, tool_level);
    }
    let shift = known.shift;
    let slot = |ordinal| shift.map_or(ordinal, |shift| shift.slot(ordinal));
    let join = |first, next, fits| {
        if shift.is_some_and(|shift| shift.crossed(first, next)) {
            return false;
        }
        let (first, next) = (slot(first), slot(next));
        known.tool_ends.get(&first).is_some_and(|end| next <= *end)
            || (fits
                && tools
                && known.hidden_through.is_none_or(|end| first > end)
                && known.seen.get(&(first, 0)) != Some(&None)
                && !known.seen.contains_key(&(next, 0)))
    };
    let display = |ordinal| (tool_level, known.seen.contains_key(&(slot(ordinal), 0)));
    let cards = output.render_with_speech(
        (finished, shift.map_or(0, |shift| shift.from)),
        &known.posted,
        display,
        join,
        |ordinal, end, text| {
            let mut pieces = speech_cards(ordinal, end, &render_speech(output, text).0);
            if let [one] = pieces.as_mut_slice() {
                one.notice = output.notice_ends.contains(&end);
            }
            pieces
        },
    );
    use crate::services::tui_o::writer::tool_images::{ImageBody, image_label};
    let mut visible = Vec::new();
    for activity in cards {
        let RenderedActivity {
            ordinal,
            tool_end,
            piece,
            body_offset,
            ..
        } = activity;
        let speech = piece >= SPEECH_PIECE;
        let thought = !speech && matches!(&output.activity[ordinal].1, Activity::Thought(_));
        let sent = shift.is_some_and(|shift| {
            if speech {
                body_offset <= shift.through
            } else {
                ordinal < shift.from
            }
        });
        if !sent {
            visible.push(VisibleCard {
                image: None,
                show: speech || if thought { thoughts } else { tools },
                thought,
                activity: RenderedActivity {
                    ordinal: slot(ordinal),
                    tool_end: tool_end.map(slot),
                    ..activity
                },
            });
        }
        if piece != 0 {
            continue;
        }
        for ordinal in ordinal..=tool_end.unwrap_or(ordinal) {
            let Activity::Tool(id) = &output.activity[ordinal].1 else {
                continue;
            };
            let Some(tool) = output.tools.get(id).filter(|t| t.visible()) else {
                continue;
            };
            for (index, image) in tool.images.iter().enumerate() {
                let ImageBody::Inline {
                    media_type,
                    sha256,
                    bytes,
                } = &image.body
                else {
                    continue;
                };
                let Some((filename, payload)) =
                    image_label(media_type, sha256, tool.image_summary().as_deref())
                else {
                    continue;
                };
                if !known.images.insert(sha256.clone()) {
                    continue;
                }
                let ordinal = slot(ordinal);
                let mut piece = index + 1;
                while shift.is_some() && known.seen.contains_key(&(ordinal, piece)) {
                    piece += 1;
                }
                visible.push(VisibleCard {
                    show: true,
                    thought: false,
                    activity: RenderedActivity {
                        ordinal,
                        tool_end: None,
                        piece,
                        notice: false,
                        body_offset,
                        payload,
                    },
                    image: Some(CardImage {
                        key: sha256.clone(),
                        filename,
                        data: STANDARD.encode(bytes),
                    }),
                });
            }
        }
    }
    let mut lines: Vec<_> = output.completion_cards().collect();
    if let Some(mut shift) = shift {
        lines.retain(|(at, _)| !shift.line_sent(*at));
    }
    for (at, activity) in lines.into_iter().rev() {
        let index = visible.partition_point(|card| card.activity.ordinal < slot(at));
        visible.insert(
            index,
            VisibleCard {
                activity,
                image: None,
                thought: false,
                show: true,
            },
        );
    }
    visible
}

fn translation_edit(card: &Card) -> Option<CardWrite> {
    card.receipt.as_ref()?;
    let payload = card.translated_payload.clone()?;
    (payload != card.payload).then_some(CardWrite {
        payload,
        attempt: Attempt::Prepared,
    })
}
