use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::num::NonZeroU64;
use std::ops::Range;
use std::path::Path;

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::super::translate::warn_failure;
use super::super::{confirm::bounded, deliver::POST_TIMEOUT};
use super::plan::{
    DONE_SPLIT_VERSION, FAILED_FOOTER, STEERING_NOTICE, STOPPED_FOOTER, failed_footer,
};
use super::translate::{ThoughtPiece, Translations};
use super::{
    Error, Evidence, Piece, Plan, Post, Progress, Replay, Transport, confirm_piece, guarded, hash,
    hash_echo, history_floor,
};
use crate::services::agy_acp::relay::output::{
    Activity, RecordedPrompt, RecordedTerminal, RenderedActivity, StopReason, TurnOutput,
};
use crate::services::cluster::intake_router_hook::owner_record::output::Origin;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::store::agy_delivery::{
    Attempt, Card, CardWrite, Journal, Receipt, Seal, Stage, State, Terminal, TranscriptSource,
    TurnKey, TurnLease,
};
use crate::services::tui_o::store::damage;
use crate::services::tui_o::store::tool_card_switch::{self, ToolCardSwitch as Display};
use crate::services::turn_summary_line::quota::Quota;

const SPEECH_PIECE: usize = 1 << 31;

fn speech_cards(ordinal: usize, body_offset: usize, text: &str) -> Vec<RenderedActivity> {
    if text.trim().is_empty() || crate::utils::format::is_no_reply_only(text) {
        return Vec::new();
    }
    crate::domain::message_split::split_with_source_ranges(text)
        .into_iter()
        .enumerate()
        .filter(|(_, (payload, _))| !payload.trim().is_empty())
        .map(|(index, (payload, _))| RenderedActivity {
            ordinal,
            piece: SPEECH_PIECE + index,
            body_offset,
            payload,
        })
        .collect()
}

fn system_blocks(output: &TurnOutput, terminal: bool) -> (Vec<Range<usize>>, usize) {
    use pulldown_cmark::{Event, Parser, Tag};
    const OPEN: &str = "[System Message]:";
    static MARKERS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^\[System Message\]:|\[End System Message\][ \t]*\r?$(?:\n(?:Current local time:[^\n]*(?:\n|\z))?(?:[ \t]*\r?\n)*)?").unwrap()
    });
    let body = output.body.as_str();
    let mut kept = Vec::new();
    let mut ready = body.len();
    if output.dialect.streams() {
        return (kept, ready);
    }
    let last = body.rsplit('\n').next().unwrap_or_default();
    if !terminal && OPEN.starts_with(last) {
        ready -= last.len();
    }
    if !body.contains(OPEN) {
        return (kept, ready);
    }
    let mut literals = Parser::new(body)
        .into_offset_iter()
        .filter_map(|(event, span)| match event {
            Event::Start(Tag::CodeBlock(_) | Tag::BlockQuote) | Event::Code(_) => Some(span),
            _ => None,
        })
        .peekable();
    let (mut open, mut copied) = (None, 0);
    for mark in MARKERS.find_iter(body) {
        let pos = mark.start();
        while literals.next_if(|r| r.end <= pos).is_some() {}
        if literals.peek().is_some_and(|r| r.contains(&pos)) {
            continue;
        }
        if mark.as_str() == OPEN {
            open = Some(pos);
        } else if let Some(start) = open.take() {
            kept.push(copied..start);
            copied = mark.end();
            if !terminal && "Current local time:".starts_with(&body[copied..]) {
                ready = ready.min(copied);
            }
        }
    }
    if !kept.is_empty() {
        kept.push(copied..body.len());
    }
    if !terminal && let Some(start) = open {
        ready = ready.min(start);
    }
    (kept, ready)
}

fn rendered_slice(full: &str, range: Range<usize>, kept: &[Range<usize>]) -> String {
    if kept.is_empty() {
        return discord_body(&full[range]);
    }
    let clean: String = kept
        .iter()
        .filter_map(|r| full.get(r.start.max(range.start)..r.end.min(range.end)))
        .collect();
    discord_body(&clean)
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
    lease: TurnLease,
    execution: Uuid,
    origin: Option<&'a Origin>,
    journal: Journal<'a>,
}

impl<'a> LiveReplay<'a> {
    #[cfg(feature = "test-support")]
    pub fn reserve_for_test(
        root: &Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        execution: Uuid,
        transcript: Option<&TranscriptSource>,
    ) {
        Self::reserve_recorded(root, gate, epoch, lease, (execution, &[], transcript), None)
            .unwrap();
    }

    pub(super) fn reserve_recorded(
        root: &Path,
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        (execution, inputs, transcript): (Uuid, &[String], Option<&TranscriptSource>),
        origin: Option<&'a Origin>,
    ) -> Result<Self, Error> {
        Self::start(gate, epoch, lease, execution, origin, || {
            Journal::live_recorded(root, lease, (execution, inputs, transcript), origin, true)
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
        Self::start(gate, epoch, lease, execution, origin, || {
            Journal::live_recorded(root, lease, (execution, &[], None), origin, false)
        })
    }

    fn start(
        gate: &'a OwnershipGate,
        epoch: u64,
        lease: TurnLease,
        execution: Uuid,
        origin: Option<&'a Origin>,
        open: impl FnOnce() -> Result<Journal<'a>, crate::services::tui_o::store::StoreError>,
    ) -> Result<Self, Error> {
        let journal = gate
            .admit(|now| (now == epoch).then(open))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Self {
            gate,
            epoch,
            lease,
            execution,
            origin,
            journal,
        })
    }

    pub(super) fn capture(
        &mut self,
        root: &Path,
        output: &TurnOutput,
        terminal: Option<&(u64, RecordedTerminal)>,
    ) -> Result<Vec<ThoughtPiece>, Error> {
        let channel = self.lease.key.destination.get();
        self.record(visible_cards(root, channel, output, terminal))
    }

    pub(super) fn record(&mut self, cards: Vec<VisibleCard>) -> Result<Vec<ThoughtPiece>, Error> {
        let mut added = Vec::new();
        for card in cards {
            let previous = self.slots();
            self.queue(card.activity, card.show)?;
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
            hidden_through: live.hidden_through,
            seen: live
                .cards
                .iter()
                .map(|card| {
                    (
                        (card.ordinal, card.piece),
                        card.translated_payload.is_none().then(String::new),
                    )
                })
                .collect(),
        }
    }

    fn cards(&self) -> &[Card] {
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
            card.ordinal == ordinal && card.piece == piece && card.translated_payload.is_none()
        }) else {
            return Ok(false);
        };
        self.commit(|state| activity_card(state, index).translated_payload = Some(translated))?;
        Ok(true)
    }

    pub(super) fn queue(
        &mut self,
        activity: RenderedActivity,
        show: bool,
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
        match publication(card.is_some(), live.hidden_through, activity.ordinal, show) {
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
        let write = CardWrite {
            payload: activity.payload,
            attempt: Attempt::Prepared,
        };
        if let Some(index) = card {
            let old = &live.cards[index];
            if old.body_offset != activity.body_offset {
                return Err(damage("agy activity moved within its turn").into());
            }
            if old.translated_payload.is_some() {
                return Ok(Progress::Complete);
            }
            if let Some(pending) = &old.pending {
                let desired = (pending.payload != write.payload).then_some(write.payload);
                if old.desired == desired {
                    return Ok(Progress::Complete);
                }
                return self.commit(|state| {
                    state.live.as_mut().expect("open live journal").cards[index].desired = desired;
                });
            }
            if old.payload == write.payload {
                return Ok(Progress::Complete);
            }
        }
        self.commit(|state| {
            let live = state.live.as_mut().expect("open live journal");
            match card {
                Some(index) => live.cards[index].pending = Some(write),
                None => live.cards.push(Card {
                    ordinal: activity.ordinal,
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

    pub(crate) fn seal(
        &mut self,
        prompt: &RecordedPrompt,
        times: Option<(DateTime<Utc>, DateTime<Utc>)>,
        members: &[String],
        quota: Option<Quota>,
    ) -> Result<Plan, Error> {
        if self.journal.state().sealed() {
            return self.journal.state().restore_plan().map_err(Into::into);
        }
        if prompt.ownership() != (self.lease.key, self.execution) {
            return Err(damage("agy prompt differs from activity custody").into());
        }
        let Some((last_seq, terminal)) = &prompt.terminal else {
            return Err(Error::Unconfirmed("agy prompt is not terminal".into()));
        };
        let refused = members.iter().any(|message| {
            message
                .parse::<u64>()
                .map_or(true, |message| !prompt.steered.contains(&message))
        });
        let dialect = prompt.output.dialect;
        let with_notice = |mut footer: String, done: bool| {
            if prompt.context_lost {
                footer.push_str(&format!(
                    "\n-# 이전 {} 세션을 이어갈 수 없어 새 세션을 시작했습니다.",
                    dialect.label()
                ));
                if done && prompt.recovery_pairs > 0 {
                    footer.push_str(&format!(
                        " (최근 대화 {}개를 읽어들였습니다)",
                        prompt.recovery_pairs
                    ));
                }
            }
            if refused {
                footer.push_str("\n-# ");
                footer.push_str(STEERING_NOTICE);
            }
            footer
        };
        let stop = match terminal {
            RecordedTerminal::Stop(stop) => stop,
            RecordedTerminal::Refused | RecordedTerminal::Exited => &StopReason::Refusal,
        };
        let full = &prompt.output.body;
        let (kept, _) = system_blocks(&prompt.output, true);
        let split = self
            .cards()
            .iter()
            .rev()
            .find(|card| card.piece >= SPEECH_PIECE)
            .map(|card| card.body_offset)
            .filter(|offset| full.is_char_boundary(*offset))
            .unwrap_or(0);
        let mut body = rendered_slice(full, 0..split, &kept);
        let posted = body.len();
        body.push_str(&rendered_slice(full, split..full.len(), &kept));
        if !body.trim().is_empty()
            && (kept.is_empty() || !crate::utils::format::is_no_reply_only(&body))
            && matches!(stop, StopReason::MaxTokens | StopReason::MaxTurnRequests)
        {
            let name = if dialect.streams() {
                dialect.label()
            } else {
                "agy"
            };
            body.push_str(&format!("\n\n({name} 응답이 길이 한도에서 잘렸습니다.)"));
        }
        if (dialect.streams() || !kept.is_empty() && !prompt.followup) && body.trim().is_empty() {
            body = "NO_REPLY".into();
        }
        let silent = prompt.followup && body.trim().is_empty();
        if silent {
            body.clear();
        }
        let (terminal, footer) = match stop {
            _ if silent
                || !body.trim().is_empty()
                    && matches!(
                        stop,
                        StopReason::EndTurn | StopReason::MaxTokens | StopReason::MaxTurnRequests
                    ) =>
            {
                let footer = prompt.output.completed_footer_with_quota(
                    times.and_then(|(started, ended)| {
                        (ended - started).num_milliseconds().try_into().ok()
                    }),
                    times.map(|(started, _)| started),
                    times.map(|(_, ended)| ended),
                    quota,
                );
                (
                    Terminal::Done {
                        conversation: prompt.conversation,
                        sha256: hash(&body),
                        body,
                        split_version: DONE_SPLIT_VERSION,
                        posted,
                    },
                    footer,
                )
            }
            StopReason::Other(_) => {
                return Err(Error::Unconfirmed("agy stop reason not recognized".into()));
            }
            _ if dialect.streams() => {
                let footer = if *stop != StopReason::Cancelled {
                    failed_footer(dialect)
                } else if self.lease.key.is_autonomous(self.execution) {
                    format!("{STOPPED_FOOTER}\n-# 실행 중이던 백그라운드 작업도 함께 끝났습니다.")
                } else {
                    STOPPED_FOOTER.into()
                };
                (
                    Terminal::Done {
                        conversation: prompt.conversation,
                        sha256: hash(&body),
                        body,
                        split_version: DONE_SPLIT_VERSION,
                        posted,
                    },
                    footer,
                )
            }
            _ => (Terminal::Failed, FAILED_FOOTER.into()),
        };
        let registered = members
            .iter()
            .filter_map(|id| id.parse::<u64>().ok())
            .collect::<std::collections::BTreeSet<_>>();
        let steered = prompt.steered.intersection(&registered).copied().collect();
        let done = matches!(&terminal, Terminal::Done { .. });
        self.save_seal(
            *last_seq,
            terminal,
            if silent {
                String::new()
            } else {
                with_notice(footer, done)
            },
            steered,
            prompt.output.token_usage(),
        )
    }

    pub(super) fn discard_unsent(self) -> Result<(), Error> {
        self.gate
            .admit(|now| (now == self.epoch).then(|| self.journal.discard_unsealed()))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(())
    }

    pub(super) fn seal_unsent(&mut self) -> Result<Plan, Error> {
        if self.journal.state().sealed() {
            let plan = self.journal.state().restore_plan()?;
            if plan.last_seq != 0 {
                return Err(damage("agy sent custody cannot be sealed unsent").into());
            }
            return Ok(plan);
        }
        if self.slots() != 0 {
            return Err(damage("agy observed custody cannot be sealed unsent").into());
        }
        self.save_seal(0, Terminal::Failed, FAILED_FOOTER.into(), Vec::new(), None)
    }

    fn save_seal(
        &mut self,
        last_seq: u64,
        terminal: Terminal,
        footer: String,
        steered: Vec<u64>,
        usage: Option<crate::db::turns::TurnTokenUsage>,
    ) -> Result<Plan, Error> {
        let plan = Plan::record(
            Seal {
                steered,
                key: self.lease.key,
                last_seq,
                terminal,
            },
            self.origin,
            Some(footer),
            usage,
        )
        .map_err(damage)?;
        self.gate
            .admit(|now| (now == self.epoch).then(|| self.journal.seal(plan.stamp())))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(plan)
    }

    pub(super) fn sealed(&self) -> bool {
        self.journal.state().sealed()
    }

    pub(super) fn may_recover(&self) -> bool {
        !self.journal.state().sealed() && self.slots() == 0
    }

    pub(crate) fn slots(&self) -> usize {
        self.journal
            .state()
            .live
            .as_ref()
            .map_or(0, |live| live.cards.len())
    }

    pub(super) async fn drain_all(
        &mut self,
        port: &impl LiveTransport,
        delivery: &impl crate::services::tui_o::writer::DeliveryLease,
    ) -> Result<Progress, Error> {
        for index in 0..self.slots() {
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

    pub(super) async fn drain_sealed(
        replay: Replay<'a>,
        port: &impl LiveTransport,
        delivery: &impl crate::services::tui_o::writer::DeliveryLease,
    ) -> Result<(Progress, Replay<'a>), Error> {
        let Replay {
            gate,
            epoch,
            lease,
            plan,
            journal,
        } = replay;
        let execution = journal
            .state()
            .live
            .as_ref()
            .ok_or_else(|| damage("recorded activity journal has no execution custody"))?
            .execution_nonce;
        let mut live = Self {
            gate,
            epoch,
            lease,
            execution,
            origin: plan.stamp().recorded.output_origin.as_ref(),
            journal,
        };
        let progress = live.drain_all(port, delivery).await?;
        Ok((
            progress,
            Replay {
                gate,
                epoch,
                lease,
                plan,
                journal: live.journal,
            },
        ))
    }

    pub(crate) async fn advance(
        &mut self,
        index: usize,
        port: &impl LiveTransport,
        lease: &impl crate::services::tui_o::writer::DeliveryLease,
    ) -> Result<Progress, Error> {
        let state = self.journal.state();
        let Some(card) = state.live.as_ref().and_then(|live| live.cards.get(index)) else {
            return Ok(Progress::Complete);
        };
        let required = card.pending.is_some();
        let Some(pending) = card.pending.clone().or_else(|| translation_edit(card)) else {
            return Ok(Progress::Complete);
        };
        let channel = self.lease.key.destination.get();
        let serial = (1 << 62) + u64::try_from(index).map_err(|_| Error::Authority)?;
        let (gate, epoch, key) = (self.gate, self.epoch, self.lease.key);
        let held = |ambiguous, reason| {
            super::post_held(
                port,
                gate,
                epoch,
                key,
                super::UnconfirmedPost {
                    serial,
                    is_card: true,
                    ambiguous,
                    reason,
                },
            )
        };
        let Some(bot) = port.bot().filter(|bot| {
            card.receipt
                .as_ref()
                .is_none_or(|receipt| receipt.bot == *bot)
        }) else {
            if !required {
                return self.discard_translation(index);
            }
            if card.receipt.is_none() && pending.attempt != Attempt::Prepared {
                return held(false, "attempt_bot_unverified");
            }
            return Ok(Progress::Held("agy activity bot identity changed".into()));
        };
        let Some(hold) = lease.try_acquire(channel, serial) else {
            return Ok(Progress::Held("agy delivery lease busy".into()));
        };
        let next = self.piece(card, &pending.payload);
        let previous = self.piece(card, &card.payload);
        let attempt = pending.attempt;
        let receipt = card.receipt.clone();
        let message = if let Some(receipt) = receipt.as_ref() {
            let edited = self
                .edit(index, port, receipt.message, bot, (&previous, &next))
                .await;
            match edited {
                Ok(Some(message)) => message,
                Err(Error::Unconfirmed(_)) if !required => return self.discard_translation(index),
                Ok(None) if self.cards()[index].pending.is_none() => {
                    return self.discard_translation(index);
                }
                Ok(None) => {
                    return Ok(Progress::Held(
                        "agy activity edit awaits confirmation".into(),
                    ));
                }
                Err(error) => return Err(error),
            }
        } else {
            match attempt {
                Attempt::Prepared => {
                    let floor =
                        guarded(self.gate, self.epoch, history_floor(port, channel), || {
                            Ok(())
                        })
                        .await?
                        .map_err(Error::Unconfirmed)?;
                    let posted = guarded(self.gate, self.epoch, port.post(channel, &next), || {
                        Ok(self.journal.commit(|state| {
                            activity_write(state, index).attempt =
                                Attempt::HandedOffWithHistory { floor, bot };
                        })?)
                    });
                    match tokio::time::timeout(POST_TIMEOUT, posted)
                        .await
                        .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?
                    {
                        Post::Created(message) if !self.journal.state().has_receipt(message) => {
                            message
                        }
                        Post::Created(_) => {
                            return held(true, "receipt_already_used");
                        }
                        Post::NotSent(reason) => {
                            self.commit(|state| {
                                activity_write(state, index).attempt = Attempt::Prepared
                            })?;
                            return Ok(Progress::Held(reason));
                        }
                        Post::Unknown(_) => {
                            return held(false, "post_acknowledgment_missing");
                        }
                    }
                }
                Attempt::HandedOffWithHistory { floor, bot: saved } if saved == bot => {
                    match confirm_piece(
                        (self.gate, self.epoch),
                        port,
                        &next,
                        bot,
                        (floor, true, serial),
                        self.journal.state(),
                    )
                    .await
                    {
                        Ok(Some(message)) if !self.journal.state().has_receipt(message) => message,
                        Ok(None) => {
                            return self.commit(|state| {
                                activity_write(state, index).attempt = Attempt::Prepared;
                                state.reposted.push(serial);
                            });
                        }
                        Ok(_) => return held(true, "receipt_already_used"),
                        Err(Error::PostEvidence { ambiguous, reason }) => {
                            return held(ambiguous, reason);
                        }
                        Err(error) => return Err(error),
                    }
                }
                Attempt::HandedOff | Attempt::HandedOffWithHistory { .. } => {
                    return held(false, "attempt_witness_changed");
                }
            }
        };
        let result = self.commit(|state| {
            state.reposted.retain(|post| *post != serial);
            let card = activity_card(state, index);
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
            super::clear_post_alarm(port, key, Some(serial));
        }
        drop(hold);
        result
    }

    fn discard_translation(&mut self, index: usize) -> Result<Progress, Error> {
        self.commit(|state| {
            let card = activity_card(state, index);
            card.pending = None;
            card.translated_payload = Some(card.payload.clone());
        })?;
        Ok(Progress::Complete)
    }

    async fn edit(
        &mut self,
        index: usize,
        port: &impl LiveTransport,
        message: NonZeroU64,
        bot: NonZeroU64,
        (previous, next): (&Piece, &Piece),
    ) -> Result<Option<NonZeroU64>, Error> {
        let channel = self.lease.key.destination.get();
        let read = bounded(port.activity(channel, message));
        let current = guarded(self.gate, self.epoch, read, || Ok(()))
            .await?
            .map_err(Error::Unconfirmed)?
            .filter(|found| {
                found.id == message && found.channel == channel && found.bot == bot.get()
            })
            .map(|found| hash_echo(&found.content));
        if current == Some(hash_echo(&next.payload)) {
            return Ok(Some(message));
        }
        let prior = self.cards()[index].pending.clone();
        if current != Some(hash_echo(&previous.payload)) {
            return Ok(None);
        }
        if prior
            .as_ref()
            .is_some_and(|write| write.attempt != Attempt::Prepared)
        {
            return Ok(None);
        }
        let request = guarded(
            self.gate,
            self.epoch,
            port.edit_activity(channel, message, previous, next),
            || {
                Ok(self.journal.commit(|state| {
                    activity_card(state, index).pending = Some(CardWrite {
                        payload: next.payload.clone(),
                        attempt: Attempt::HandedOff,
                    });
                })?)
            },
        );
        match tokio::time::timeout(POST_TIMEOUT, request)
            .await
            .unwrap_or_else(|error| Ok(Post::Unknown(error.to_string())))?
        {
            Post::Created(id) if id == message => Ok(Some(message)),
            Post::NotSent(reason) if prior.is_none() => Err(Error::Unconfirmed(reason)),
            Post::NotSent(_) => {
                self.commit(|state| activity_card(state, index).pending = prior)?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn piece(&self, card: &Card, text: &str) -> Piece {
        live_piece(
            self.lease.key,
            card.ordinal,
            card.piece,
            card.body_offset,
            text.to_owned(),
            self.origin,
        )
    }

    fn commit(&mut self, update: impl FnOnce(&mut State)) -> Result<Progress, Error> {
        self.gate
            .admit(|now| (now == self.epoch).then(|| self.journal.commit(update)))
            .flatten()
            .ok_or(Error::Authority)??;
        Ok(Progress::More)
    }
}

enum Publication {
    Show,
    Hide,
    Skip,
}

fn publication(existing: bool, hidden: Option<usize>, ordinal: usize, show: bool) -> Publication {
    if existing {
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
    hidden_through: Option<usize>,
    seen: HashMap<(usize, usize), Option<String>>,
}

impl CardChanges {
    pub(super) fn retain(&mut self, card: &mut VisibleCard) -> bool {
        let activity = &card.activity;
        let key = (activity.ordinal, activity.piece);
        match publication(
            self.seen.contains_key(&key),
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
                if *previous == activity.payload {
                    return false;
                }
                previous.clone_from(&activity.payload);
                card.show = true;
                true
            }
        }
    }
}

pub(super) struct VisibleCard {
    pub activity: RenderedActivity,
    pub thought: bool,
    pub show: bool,
}

pub(super) fn visible_cards(
    root: &Path,
    channel: u64,
    output: &TurnOutput,
    terminal: Option<&(u64, RecordedTerminal)>,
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
    let (kept, ready) = system_blocks(output, terminal.is_some());
    let cards = output.render_with_speech(finished, |ordinal, end, text| {
        let start = end - text.len();
        let visible = start..end.min(ready).max(start);
        speech_cards(ordinal, end, &rendered_slice(&output.body, visible, &kept))
    });
    if cards.is_empty() {
        return Vec::new();
    }
    let visible = |display: Display| {
        tool_card_switch::effective(display.global_enabled(), &display.status(root, channel))
    };
    let (tools, thoughts) = (visible(Display::Tool), visible(Display::Thinking));
    cards
        .into_iter()
        .map(|activity| {
            let speech = activity.piece >= SPEECH_PIECE;
            let thought =
                !speech && matches!(&output.activity[activity.ordinal].1, Activity::Thought(_));
            VisibleCard {
                show: speech || if thought { thoughts } else { tools },
                thought,
                activity,
            }
        })
        .collect()
}

fn translation_edit(card: &Card) -> Option<CardWrite> {
    card.receipt.as_ref()?;
    let payload = card.translated_payload.clone()?;
    (payload != card.payload).then_some(CardWrite {
        payload,
        attempt: Attempt::Prepared,
    })
}

fn activity_card(state: &mut State, index: usize) -> &mut Card {
    &mut state.live.as_mut().expect("open live journal").cards[index]
}

fn activity_write(state: &mut State, index: usize) -> &mut CardWrite {
    activity_card(state, index)
        .pending
        .as_mut()
        .expect("open activity")
}
