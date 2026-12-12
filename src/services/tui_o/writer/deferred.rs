//! A channel whose first adoption met an open turn, a record Legacy owes, its custody or a lagging
//! cursor: O adopts once an idle Legacy owes nothing, or at EOF after delivery stops progressing.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use super::AlarmSink;
use super::activation;
use super::adoption::{self, At, Hold, LegacyEpoch, LegacyView, ReadVersion, Refused, Snapshot};
use super::binding::{BindingEvent, BindingEvents};
use super::host::{Custody, FencedFacts, HostIo, release, stop, until_owned};
use super::late_adopt::claude::{self, Floor, Owed, Sample};
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::OStore;

type RetainedTerminal = fn(u64, ShadowProvider) -> Result<bool, String>;
static RETAINED_TERMINAL: std::sync::OnceLock<RetainedTerminal> = std::sync::OnceLock::new();

impl Candidate {
    pub fn install_retained_terminal_probe(probe: RetainedTerminal) {
        RETAINED_TERMINAL.get_or_init(|| probe);
    }

    pub fn awaiting_answer(channel: u64) -> Option<Self> {
        let candidate =
            crate::services::tui_o::cutover::boot_snapshot()?.output_candidate(channel)?;
        matches!(candidate.peek(), Adoption::Pending | Adoption::Deferred).then_some(candidate)
    }

    pub fn retain_answer<R>(&self, save: impl FnOnce() -> R) -> Option<R> {
        let adoption = self.lock();
        matches!(*adoption, Adoption::Pending | Adoption::Deferred).then(save)
    }
}

/// How often a deferred channel is looked at again.
const RETRY: Duration = Duration::from_secs(5);
/// How long the current source stays unchanged before a retry, so Legacy's chrome lands first.
const QUIET: Duration = Duration::from_secs(10);
/// How long a refusal with nothing cheaper to watch waits, unless the current source moves.
const REREAD: Duration = Duration::from_secs(60);
/// No delivery progress for longer than Legacy's first redrive cycle permits an EOF handoff.
pub(super) const STALLED: Duration = Duration::from_secs(40 * 60);
/// Frontier progress alone resets this cap, so failed sends or redrive churn cannot defer forever.
const STALLED_HARD: Duration = Duration::from_secs(80 * 60);

/// What a deferred channel's host retries with.
pub(super) struct Waiting<'a, I: HostIo> {
    pub(super) io: &'a I,
    pub(super) channel: u64,
    pub(super) provider: ShadowProvider,
    pub(super) candidate: &'a Candidate,
    pub(super) gate: &'a OwnershipGate,
    pub(super) store: &'a OStore,
    pub(super) log: &'a I::Bindings,
    pub(super) legacy: Arc<dyn LegacyView>,
    /// The source the log bound when the adoption was deferred, or at a late reservation's
    /// boundary, as of that log entry.
    pub(super) bound: (SourceId, u64),
    pub(super) late: bool,
    /// Earlier sources a rebase left unproven; none commits until each is settled.
    pub(super) owed: Vec<Owed>,
}

/// How a deferred handoff ends.
pub(super) enum Retried {
    Committed,
    /// Legacy keeps the channel for this process.
    Left,
    /// A late reservation's current source moved while it waited.
    Rebase(Rebased),
    ReservedClaude,
}

/// The next source bound after the old one and the takeover floor its predecessors' proofs give.
pub(super) struct Rebased {
    pub(super) new: (SourceId, u64),
    pub(super) floor: Result<Floor, String>,
    pub(super) owed: Vec<Owed>,
}

/// How the first look at a channel that already holds output ends.
pub(super) enum First {
    Adopt(Snapshot),
    /// Legacy keeps the channel while the host retries.
    Wait(Refused),
    Leave(Refused),
}

/// An open turn, a record Legacy owes, its custody, or a cursor that lags a source whose end O could
/// start at waits; any other refusal leaves the channel to Legacy.
pub(super) async fn first<I: HostIo>(
    io: &I,
    channel: u64,
    provider: ShadowProvider,
    legacy: &Arc<dyn LegacyView>,
    events: Result<Vec<BindingEvent>, String>,
) -> First {
    let pinned = pin(Arc::clone(legacy), events.clone(), channel, At::Cursor).await;
    let refused = match pinned {
        Ok(snapshot) => {
            // Legacy resumes from its frontier after a restart, so what it owes is not given up yet.
            if let Some(owed) = snapshot.owed() {
                return First::Wait(Refused::retry(owed.to_string()));
            }
            return match io.local_custody(channel, provider) {
                Ok(Custody::Row | Custody::PendingStart | Custody::Active) => {
                    First::Wait(Refused::retry("Legacy retains delivery custody"))
                }
                // A failed read refuses under the adoption lock.
                Ok(Custody::Free) | Err(_) => First::Adopt(snapshot),
            };
        }
        Err(refused) => refused,
    };
    match refused.hold {
        Hold::OpenTurn(_) => First::Wait(refused),
        Hold::Cursor { .. } => match pin(Arc::clone(legacy), events, channel, At::End).await {
            Ok(_) => First::Wait(Refused::retry(refused.to_string())),
            Err(again) if matches!(again.hold, Hold::OpenTurn(_)) => First::Wait(again),
            Err(_) => First::Leave(refused),
        },
        _ => First::Leave(refused),
    }
}

/// Pins off the runtime's threads, as pinning reads whole transcripts.
pub(super) async fn pin(
    legacy: Arc<dyn LegacyView>,
    events: Result<Vec<BindingEvent>, String>,
    channel: u64,
    at: At,
) -> Result<Snapshot, Refused> {
    let pinned = tokio::task::spawn_blocking(move || {
        adoption::pin_at(&*legacy, &events.map_err(Refused::retry)?, channel, at)
    });
    let pinned = pinned.await.map_err(|error| format!("pin task: {error}"));
    pinned.map_err(Refused::retry).and_then(|pinned| pinned)
}

async fn pin_late(
    legacy: Arc<dyn LegacyView>,
    events: Vec<BindingEvent>,
    channel: u64,
    at: At,
) -> Result<Snapshot, Refused> {
    tokio::task::spawn_blocking(move || adoption::pin_late_clearing(&*legacy, &events, channel, at))
        .await
        .map_err(|error| Refused::retry(format!("late pin task: {error}")))
        .and_then(|pinned| pinned)
}

/// Delivery progress, independent of transcript growth and Legacy's activity markers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Progress {
    frontier: Option<u64>,
    sends: (u64, u64),
    epoch: LegacyEpoch,
}

impl Progress {
    fn at<I: HostIo>(waiting: &Waiting<'_, I>, tmux: &str, eof: u64) -> Self {
        Self {
            frontier: waiting.legacy.frontier(waiting.channel, tmux, eof),
            sends: waiting.candidate.sends(),
            epoch: waiting.legacy.epoch(waiting.channel),
        }
    }

    fn read<I: HostIo>(
        waiting: &Waiting<'_, I>,
        current: Option<&(SourceId, String)>,
    ) -> Option<Self> {
        let (source, tmux) = current?;
        let eof = std::fs::metadata(&source.path).ok()?.len();
        let _adoption = waiting.candidate.lock();
        Some(Self::at(waiting, tmux, eof))
    }

    fn in_flight(&self) -> bool {
        activation::body_in_flight(self.sends)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StallKind {
    Soft,
    Hard,
}

impl StallKind {
    fn name(self) -> &'static str {
        match self {
            Self::Soft => "soft",
            Self::Hard => "hard",
        }
    }
}

struct Clocks {
    seen: Option<Progress>,
    soft_since: Instant,
    hard_since: Instant,
}

impl Clocks {
    fn new(at: Instant, seen: Option<Progress>) -> Self {
        Self {
            seen,
            soft_since: at,
            hard_since: at,
        }
    }

    fn observe(&mut self, now: Option<Progress>) {
        let Some(now) = now else {
            return;
        };
        if let Some(seen) = &self.seen {
            let at = Instant::now();
            if seen != &now {
                self.soft_since = at;
            }
            if seen.frontier != now.frontier {
                self.hard_since = at;
            }
        }
        self.seen = Some(now);
    }

    fn expired(&self) -> Option<StallKind> {
        if self.soft_since.elapsed() >= STALLED {
            Some(StallKind::Soft)
        } else if self.hard_since.elapsed() >= STALLED_HARD {
            Some(StallKind::Hard)
        } else {
            None
        }
    }

    fn elapsed(&self, kind: StallKind) -> Duration {
        match kind {
            StallKind::Soft => self.soft_since.elapsed(),
            StallKind::Hard => self.hard_since.elapsed(),
        }
    }
}

fn events<I: HostIo>(waiting: &Waiting<'_, I>) -> Result<Vec<BindingEvent>, String> {
    waiting
        .log
        .binding_events_since(waiting.channel, 0)
        .map(super::renumbered::first_named)
}

fn latest_progress<I: HostIo>(waiting: &Waiting<'_, I>) -> Option<Progress> {
    let events = events(waiting).ok()?;
    let current = adoption::current(&events);
    Progress::read(waiting, current.as_ref())
}

/// Retries until the channel commits or is left to Legacy; a late reservation whose source moves
/// rebases. `refused` is the last refusal and `seq` the log entry its read ended at.
pub(super) async fn retry<I: HostIo>(
    mut waiting: Waiting<'_, I>,
    refused: Refused,
    seq: u64,
) -> Retried {
    let Waiting {
        io,
        channel,
        candidate,
        ..
    } = waiting;
    let alarms = io.alarms();
    let mut wake = waiting
        .late
        .then(|| super::late_adopt::Wake::new(waiting.log, channel));
    let started = Instant::now();
    #[cfg(any(test, feature = "test-support"))]
    if let Err(detail) =
        activation::test_hook::run(channel, activation::test_hook::Step::DeferredStarted)
    {
        stop(candidate, &alarms, channel, &detail);
        return Retried::Left;
    }
    let mut clocks = Clocks::new(started, latest_progress(&waiting));
    let mut last_logged = Some(refused.to_string());
    let (mut refused, mut seq, mut pinned_at) = (refused, seq, started);
    let (mut quiet, mut read_at) = (Quiet::default(), None);
    let mut handoff_refused: Option<Refused> = None;
    // The last look that found the current source delivered to its end, for a later rebase.
    let mut sample: Option<Sample> = None;
    loop {
        #[cfg(any(test, feature = "test-support"))]
        if let Err(detail) =
            activation::test_hook::run(channel, activation::test_hook::Step::DeferredTick)
        {
            stop(candidate, &alarms, channel, &detail);
            return Retried::Left;
        }
        if let Some(wake) = &mut wake {
            wake.wait().await;
        } else {
            tokio::time::sleep(RETRY).await;
        }
        if candidate.peek() != Adoption::Deferred {
            stop(
                candidate,
                &alarms,
                channel,
                "adoption left Deferred outside its host",
            );
            return Retried::Left;
        }
        until_owned(waiting.gate).await;
        if waiting.late && !io.late_adopt_enabled() {
            continue;
        }
        // Sends are read before the log, so a bind after this read is not behind them.
        let sends = {
            let _adoption = candidate.lock();
            candidate.sends()
        };
        let observed = match events(&waiting) {
            Ok(events) => events,
            Err(detail) if waiting.late => {
                release(candidate, &alarms, channel, &detail);
                return Retried::Left;
            }
            Err(_) => continue,
        };
        if waiting.late
            && candidate.child_surface().is_some()
            && claude::thread::is_protected(&observed)
        {
            return Retried::ReservedClaude;
        }
        if waiting.late
            && candidate.child_surface().is_some()
            && previous_rotation(&waiting, &observed)
            && super::late_adopt::child_run::preserve_inflight(&waiting, &observed)
        {
            return Retried::Left;
        }
        if waiting.late {
            if let Some(rebased) =
                adoption::ChildDebt::refresh(&mut waiting, &mut sample, &observed).await
            {
                return Retried::Rebase(rebased);
            }
        }
        if let Some(rebased) = rebased(&waiting, &observed, sample.as_ref()) {
            return Retried::Rebase(rebased);
        }
        let current = adoption::current(&observed);
        let version = current
            .as_ref()
            .and_then(|(source, _)| ReadVersion::of(&source.path));
        clocks.observe(Progress::read(&waiting, current.as_ref()));
        let settled = quiet.settled(&version);
        let moved = observed.last().map_or(0, |event| event.seq) != seq;
        let due = waiting.late
            || match &refused.hold {
                Hold::Retry => version != read_at || pinned_at.elapsed() >= REREAD,
                _ => refused.may_pass(&*waiting.legacy, channel),
            };
        if settled && (moved || due) && idle(&waiting, current.as_ref()).await {
            if let Some(exit) = rotated(&waiting, &alarms, &observed, sample.as_ref()) {
                return exit;
            }
            seq = observed.last().map_or(0, |event| event.seq);
            (pinned_at, read_at) = (Instant::now(), version);
            let pinned = if waiting.late {
                let legacy = Arc::clone(&waiting.legacy);
                let pinned = pin_late(legacy, observed.clone(), channel, At::Cursor).await;
                sample = sampled(&waiting, &observed, sends, &pinned).or(sample);
                pinned.and_then(|snapshot| match owing(&waiting, &observed) {
                    Some(detail) => Err(Refused::retry(detail)),
                    None => Ok(snapshot),
                })
            } else {
                pin(
                    Arc::clone(&waiting.legacy),
                    Ok(observed),
                    channel,
                    At::Cursor,
                )
                .await
            };
            let again = match pinned {
                Ok(snapshot) => match snapshot.owed() {
                    Some(again) => again,
                    None => match commit(&waiting, &snapshot, None, None).await {
                        Ok(()) => {
                            committed(&waiting, &alarms, &snapshot);
                            return Retried::Committed;
                        }
                        Err(again) => {
                            clocks.observe(latest_progress(&waiting));
                            again
                        }
                    },
                },
                Err(again) => again,
            };
            if let Some(exit) = leaves(&waiting, &alarms, &again, sample.as_ref()) {
                return exit;
            }
            note_wait(
                channel,
                &again,
                &mut last_logged,
                clocks.expired().is_some(),
            );
            refused = again;
        }
        if clocks.expired().is_none() {
            continue;
        }
        // A failed normal commit may have changed a source; EOF handoff still waits for quiet.
        let Ok(observed) = events(&waiting) else {
            continue;
        };
        if let Some(exit) = rotated(&waiting, &alarms, &observed, sample.as_ref()) {
            return exit;
        }
        let current = adoption::current(&observed);
        let version = current
            .as_ref()
            .and_then(|(source, _)| ReadVersion::of(&source.path));
        clocks.observe(Progress::read(&waiting, current.as_ref()));
        let Some(kind) = clocks.expired() else {
            continue;
        };
        if !quiet.settled(&version) {
            continue;
        }
        if handoff_refused.as_ref().is_some_and(|again| {
            matches!(again.hold, Hold::OpenTurn(_) | Hold::Delivery { .. })
                && !again.may_pass(&*waiting.legacy, channel)
        }) {
            continue;
        }
        let Some(token) = clocks.seen.clone() else {
            continue;
        };
        if token.in_flight() {
            let again = Refused::retry("Legacy body send in flight");
            note_wait(channel, &again, &mut last_logged, true);
            continue;
        }
        let relaxed = relaxed(&waiting, current.as_ref()).await;
        if relay_blocks(Some(kind), relaxed.contains(&"relaying")) {
            let again = Refused::retry("Legacy is relaying at the hard stall limit");
            note_wait(channel, &again, &mut last_logged, true);
            continue;
        }
        let legacy = Arc::clone(&waiting.legacy);
        let pinned = match waiting.late {
            true => pin_late(legacy, observed, channel, At::End).await,
            false => pin(legacy, Ok(observed), channel, At::End).await,
        };
        let again = match pinned {
            Err(again) => again,
            Ok(snapshot) => {
                let version_after_pin = current
                    .as_ref()
                    .and_then(|(source, _)| ReadVersion::of(&source.path));
                if !quiet.settled(&version_after_pin) {
                    continue;
                }
                let activated =
                    commit(&waiting, &snapshot, Some((&token, kind)), current.as_ref()).await;
                match activated {
                    Ok(()) => {
                        tracing::info!(
                            channel,
                            kind = kind.name(),
                            stalled_secs = clocks.elapsed(kind).as_secs(),
                            ?relaxed,
                            "[tui_o] Legacy delivered nothing through the stall; O starts at the source's end"
                        );
                        committed(&waiting, &alarms, &snapshot);
                        return Retried::Committed;
                    }
                    Err(again) => {
                        clocks.observe(latest_progress(&waiting));
                        again
                    }
                }
            }
        };
        if let Some(exit) = leaves(&waiting, &alarms, &again, sample.as_ref()) {
            return exit;
        }
        note_wait(channel, &again, &mut last_logged, true);
        handoff_refused = Some(again);
    }
}

/// Fresh facts, ownership and Legacy claims protect the entire synchronous init publication.
async fn commit<I: HostIo>(
    waiting: &Waiting<'_, I>,
    snapshot: &Snapshot,
    end: Option<(&Progress, StallKind)>,
    current: Option<&(SourceId, String)>,
) -> Result<(), Refused> {
    let (io, channel, provider) = (waiting.io, waiting.channel, waiting.provider);
    let debts = adoption::ChildDebt::pin(
        waiting.candidate,
        waiting.legacy.clone(),
        io.bindings(channel, provider),
        channel,
    )
    .await
    .map_err(Refused::retry)?;
    if waiting.late && !io.late_adopt_enabled() {
        return Err(Refused::retry("late adoption disabled before publication"));
    }
    let Some(expected) = waiting.gate.current().epoch() else {
        return Err(Refused::retry(
            "gateway ownership changed before O activation",
        ));
    };
    #[cfg(any(test, feature = "test-support"))]
    activation::test_hook::run(channel, activation::test_hook::Step::BeforeFence)
        .map_err(Refused::retry)?;
    let fence_sends = {
        let _adoption = waiting.candidate.lock();
        waiting.candidate.sends()
    };
    let FencedFacts {
        hold,
        facts,
        queued_bodies,
    } = io
        .intake_fence(channel, provider)
        .await
        .map_err(Refused::retry)?;
    let activated = (|| {
        #[cfg(any(test, feature = "test-support"))]
        activation::test_hook::run(channel, activation::test_hook::Step::AfterFence)
            .map_err(Refused::retry)?;
        if let Some(detail) = facts.final_blocker() {
            return Err(Refused::new(Hold::Final, detail));
        }
        if let Some(detail) = facts.transient_blocker() {
            return Err(Refused::retry(detail));
        }
        if queued_bodies != 0 {
            return Err(Refused::retry(format!(
                "{queued_bodies} queued Legacy bodies"
            )));
        }
        let mut rechecked = None;
        let sources = || {
            let sources = (|| {
                if waiting.late {
                    let observed =
                        events(waiting).map_err(|error| Refused::new(Hold::Final, error))?;
                    debts
                        .recheck(&observed, waiting.candidate)
                        .map_err(Refused::retry)?;
                    if let Some(detail) = rotation(waiting, &observed) {
                        return Err(Refused::new(Hold::Rotation(observed), detail));
                    }
                }
                if waiting.candidate.sends() != fence_sends {
                    return Err(Refused::retry(
                        "Legacy body send changed while O fenced activation",
                    ));
                }
                if let Some((token, _)) = end {
                    let (_, tmux) = current.ok_or_else(|| {
                        Refused::retry("no current source to recheck Legacy progress")
                    })?;
                    let now = Progress::at(waiting, tmux, snapshot.start());
                    if now.in_flight() || now.sends.0 != token.sends.0 {
                        return Err(Refused::retry(
                            "Legacy body send in flight or newly started",
                        ));
                    }
                    if &now != token {
                        return Err(Refused::retry("Legacy moved before O took the channel"));
                    }
                    if let Some(retained) = RETAINED_TERMINAL.get()
                        && retained(channel, provider).map_err(Refused::retry)?
                    {
                        return Err(Refused::new(
                            Hold::Final,
                            "retained terminal awaiting delivery",
                        ));
                    }
                    snapshot.recheck_past_stall(&*waiting.legacy, waiting.log, channel)
                } else {
                    snapshot.recheck(&*waiting.legacy, waiting.log, channel)
                }
            })();
            sources.map_err(|again| {
                let detail = again.to_string();
                rechecked = Some(again);
                detail
            })
        };
        let local = || {
            let custody = io.local_custody(channel, provider)?;
            Ok((end.is_none() && custody.active())
                || relay_blocks(end.map(|(_, kind)| kind), io.relaying(channel)))
        };
        let result = waiting
            .gate
            .admit(|epoch| {
                (epoch == expected).then(|| {
                    activation::activate_with(
                        waiting.store,
                        channel,
                        Ok(facts),
                        local,
                        waiting.candidate,
                        sources,
                    )
                })
            })
            .flatten();
        match result {
            Some(Ok(())) => Ok(()),
            Some(Err(detail)) => Err(rechecked.unwrap_or_else(|| Refused::retry(detail))),
            None => Err(Refused::retry(
                "gateway ownership changed before O activation",
            )),
        }
    })();
    if let Err(error) = hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] intake fence rollback failed");
    }
    activated
}

// Hard expiry retains the relay slot through locked activation; soft expiry may pass it.
fn relay_blocks(kind: Option<StallKind>, relaying: bool) -> bool {
    relaying && kind != Some(StallKind::Soft)
}

/// Names the bind, the baseline it left, the late boundary and the log's end the read saw.
fn rotation<I: HostIo>(waiting: &Waiting<'_, I>, events: &[BindingEvent]) -> Option<String> {
    let (source, since) = &waiting.bound;
    let (rotated, seq) = adoption::rotated(events, *since, source)?;
    let boundary = (waiting.late)
        .then(|| waiting.candidate.late_boundary())
        .flatten()
        .map_or_else(|| "-".to_owned(), |boundary| boundary.baseline.to_string());
    let end = events.last().map_or(0, |event| event.seq);
    Some(format!(
        "source {} was bound while the adoption waited (seq {seq}; baseline {}@{since}; \
         boundary {boundary}; log end {end})",
        rotated.path.display(),
        source.path.display()
    ))
}

/// A late reservation's rotation, with the floor the old source's delivered sample proves.
fn rebased<I: HostIo>(
    waiting: &Waiting<'_, I>,
    events: &[BindingEvent],
    sample: Option<&Sample>,
) -> Option<Rebased> {
    if !waiting.late {
        return None;
    }
    // A rotation already in the log at the reservation's first read stays Legacy's.
    let (next, seq) = adoption::rotated(events, waiting.bound.1, &waiting.bound.0)?;
    let boundary = waiting.candidate.late_boundary()?;
    if seq <= boundary.takeover_after {
        return None;
    }
    let detail = rotation(waiting, events)?;
    // One hop at a time, so each source passed through is judged and owed in turn.
    let new = (next.clone(), seq);
    let candidate = waiting.candidate;
    let mut owed: Vec<Owed> = (waiting.owed.iter())
        .filter(|owed| owed.settled(events, candidate).is_err())
        .cloned()
        .collect();
    let mut floor = claude::old_source_done(sample, &waiting.bound, events, candidate);
    if floor.is_err() {
        let old = waiting.bound.clone();
        let sample = sample.cloned();
        owed.push(Owed { old, sample });
    } else if let Some(earlier) = owed.first() {
        floor = Err(format!(
            "{} still owes delivery",
            earlier.old.0.path.display()
        ));
    }
    tracing::info!(
        channel = waiting.channel,
        detail,
        proven = floor.is_ok(),
        "[tui_o] late reservation rebases onto the new source"
    );
    Some(Rebased { new, floor, owed })
}

fn previous_rotation<I: HostIo>(waiting: &Waiting<'_, I>, events: &[BindingEvent]) -> bool {
    let Some(boundary) = waiting.candidate.late_boundary() else {
        return false;
    };
    adoption::rotated(events, waiting.bound.1, &waiting.bound.0)
        .is_some_and(|(_, seq)| seq <= boundary.takeover_after)
}

/// The first earlier source still unsettled, which a commit of the current one would orphan.
fn owing<I: HostIo>(waiting: &Waiting<'_, I>, events: &[BindingEvent]) -> Option<String> {
    let owed = waiting.owed.iter();
    owed.map(|owed| (owed, owed.settled(events, waiting.candidate)))
        .find_map(|(owed, settled)| {
            let path = owed.old.0.path.display();
            settled
                .err()
                .map(|detail| format!("{path} still owes delivery: {detail}"))
        })
}

/// The current source as delivered through Legacy's late pin, with no body send in flight when
/// `sends` was read before the log.
fn sampled<I: HostIo>(
    waiting: &Waiting<'_, I>,
    events: &[BindingEvent],
    sends: (u64, u64),
    pinned: &Result<Snapshot, Refused>,
) -> Option<Sample> {
    let snapshot = pinned
        .as_ref()
        .ok()
        .filter(|s| s.skipped().is_none() && s.owed().is_none())?;
    let (source, _) = adoption::current(events)?;
    if activation::body_in_flight(sends) || source != waiting.bound.0 {
        return None;
    }
    let nonce = claude::nonce_of(events, &source)?;
    Some(Sample {
        source,
        nonce,
        len: snapshot.start(),
        sends,
    })
}

fn rotated<I: HostIo>(
    waiting: &Waiting<'_, I>,
    alarms: &I::Alarms,
    observed: &[BindingEvent],
    sample: Option<&Sample>,
) -> Option<Retried> {
    let detail = rotation(waiting, observed)?;
    if let Some(next) = rebased(waiting, observed, sample) {
        return Some(Retried::Rebase(next));
    }
    if !super::late_adopt::child_run::normalize(waiting, observed) {
        release(waiting.candidate, alarms, waiting.channel, &detail);
    }
    Some(Retried::Left)
}

fn leaves<I: HostIo>(
    waiting: &Waiting<'_, I>,
    alarms: &I::Alarms,
    again: &Refused,
    sample: Option<&Sample>,
) -> Option<Retried> {
    let (candidate, channel) = (waiting.candidate, waiting.channel);
    if candidate.peek() != Adoption::Deferred {
        let detail = format!("first activation: {again}");
        stop(candidate, alarms, channel, &detail);
    } else if let Hold::Rotation(observed) = &again.hold {
        return rotated(waiting, alarms, observed, sample);
    } else {
        if waiting.late
            && let Ok(now) = events(waiting)
            && let Some(next) = rebased(waiting, &now, sample)
        {
            return Some(Retried::Rebase(next));
        }
        if again.hold != Hold::Final {
            return None;
        }
        release(candidate, alarms, channel, &again.to_string());
    }
    Some(Retried::Left)
}

fn note_wait(channel: u64, again: &Refused, last: &mut Option<String>, stalled: bool) {
    let detail = again.to_string();
    if last.as_ref() != Some(&detail) {
        if stalled {
            tracing::info!(channel, refused = %again, "[tui_o] stalled adoption still waits");
        } else {
            tracing::info!(channel, refused = %again, "[tui_o] deferred adoption still waits");
        }
        *last = Some(detail);
    }
}

fn committed<I: HostIo>(waiting: &Waiting<'_, I>, alarms: &I::Alarms, snapshot: &Snapshot) {
    snapshot.log_skipped(waiting.channel);
    if let Some(alarm) = snapshot.abandoned() {
        tracing::info!(
            channel = waiting.channel,
            ?alarm,
            "[tui_o] adopted past Legacy's stalled records"
        );
        alarms.raise(waiting.channel, alarm);
    }
    tracing::info!(
        channel = waiting.channel,
        "[tui_o] deferred adoption committed"
    );
}

async fn relaxed<I: HostIo>(
    waiting: &Waiting<'_, I>,
    current: Option<&(SourceId, String)>,
) -> Vec<&'static str> {
    let (io, channel) = (waiting.io, waiting.channel);
    let mut markers = Vec::new();
    if current.is_some_and(|(_, tmux)| waiting.legacy.tail_running(tmux)) {
        markers.push("tail");
    }
    if io
        .local_custody(channel, waiting.provider)
        .is_ok_and(Custody::active)
    {
        markers.push("custody");
    }
    if io.legacy_busy(channel).await {
        markers.push("busy");
    }
    if io.relaying(channel) {
        markers.push("relaying");
    }
    markers
}

/// Legacy holds nothing for the channel: no tail, active custody, mailbox work or emission. An
/// inflight row alone does not count; what it may still owe is judged from the frontier.
async fn idle<I: HostIo>(waiting: &Waiting<'_, I>, current: Option<&(SourceId, String)>) -> bool {
    let (io, channel) = (waiting.io, waiting.channel);
    let tail = current.is_some_and(|(_, tmux)| waiting.legacy.tail_running(tmux));
    let custody = io.local_custody(channel, waiting.provider);
    let custody = !matches!(custody, Ok(Custody::Free | Custody::Row));
    !tail && !custody && !io.relaying(channel) && !io.legacy_busy(channel).await
}

/// How long the current source has stood unchanged, as this loop saw it.
#[derive(Default)]
struct Quiet {
    seen: Option<(Option<ReadVersion>, Instant)>,
}

impl Quiet {
    fn settled(&mut self, now: &Option<ReadVersion>) -> bool {
        match &self.seen {
            Some((seen, since)) if seen == now => since.elapsed() >= QUIET,
            _ => {
                self.seen = Some((now.clone(), Instant::now()));
                false
            }
        }
    }
}
