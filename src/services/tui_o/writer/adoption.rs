use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::time::SystemTime;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::binding::{BindingEvent, BindingEvents, BindingRecord, BindingTarget};
use super::rotation::bound_source;
use crate::services::tui_o::cutover::claude_thread::{
    empty_pending, matches_prelaunch_source, matches_startup, superseded_before_binding,
};
use crate::services::tui_o::shadow::capture::{FileMatch, Fingerprint, file_identity, file_match};
use crate::services::tui_o::shadow::identity::{RecordFact, classify};
use crate::services::tui_o::shadow::{ShadowProvider, SourceAnomalyKind, SourceId, UnitKind};
use crate::services::tui_o::store::InitSource;

const PAST_BUDGET_BYTES: u64 = 128 << 20;
const PAST_BUDGET_SOURCES: usize = 64;

/// Why a pin or its recheck did not take the channel, with the line it is logged as.
#[derive(Debug)]
pub struct Refused {
    pub hold: Hold,
    detail: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Hold {
    OpenTurn,
    Binding,
    Retry,
    Final,
}

impl Refused {
    pub(super) fn new(hold: Hold, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self { hold, detail }
    }

    pub(super) fn retry(detail: impl Into<String>) -> Self {
        Self::new(Hold::Retry, detail)
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl From<Refused> for String {
    fn from(refused: Refused) -> Self {
        refused.detail
    }
}

/// Whether `later` supersedes `pending` as the writer drops it, never to resolve it: a hook on the
/// pane adopting another session, a later Pending, or a prompt of its own session it outlived.
pub(crate) fn supersedes(pending: &BindingEvent, later: &BindingEvent) -> bool {
    let same_pane = later.tmux_session == pending.tmux_session;
    let claude = later.provider == ShadowProvider::Claude;
    let BindingRecord::Bound {
        old, new, evidence, ..
    } = &later.record
    else {
        return false;
    };
    if later.seq <= pending.seq || !same_pane || !claude {
        return false;
    }
    let source = match new {
        BindingTarget::Pending { .. } => return true,
        BindingTarget::Source(source) => source,
    };
    let moved = old
        .as_ref()
        .is_none_or(|old| old.session_id != source.session_id);
    // The writer's own fold judged the prompt reclaim; O follows that one judgment.
    let reclaims = evidence.reclaims;
    !evidence.hook_event.is_empty() && (moved || reclaims)
}

/// The sources a binding log names: every bound one in seq order, and those only named as an old
/// or parent source. A bind still pending refuses the log; a superseded one does not.
pub fn logged(events: &[BindingEvent]) -> Result<(Vec<&SourceId>, Vec<&SourceId>), Refused> {
    let (mut bound, mut named, mut pending) = (Vec::new(), Vec::new(), Vec::<&BindingEvent>::new());
    for event in events {
        match &event.record {
            BindingRecord::Bound {
                old,
                new,
                parent_hint,
                ..
            } => {
                named.extend(old.iter().chain(parent_hint));
                match new {
                    BindingTarget::Source(source) => {
                        pending.retain(|waiting| !supersedes(waiting, event));
                        bound.push(source);
                    }
                    BindingTarget::Pending { .. } => {
                        pending.retain(|waiting| !supersedes(waiting, event));
                        pending.push(event);
                    }
                }
            }
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } => {
                pending.retain(|waiting| waiting.seq != *resolves_seq);
                bound.push(source);
            }
            BindingRecord::Rejected { closes, .. } => {
                pending.retain(|waiting| Some(waiting.seq) != *closes);
            }
        }
    }
    if let Some(seq) = pending.iter().map(|waiting| waiting.seq).min() {
        return Err(Refused::new(
            Hold::Binding,
            format!("bind {seq} is still pending"),
        ));
    }
    if bound.is_empty() {
        return Err(Refused::new(Hold::Final, "no source is bound"));
    }
    named.retain(|source| !bound.contains(source));
    Ok((bound, named))
}

/// Whether a source the channel's log binds already holds bytes; an unreadable log says no, and
/// the empty-channel checks then refuse it.
pub fn holds_output<B: BindingEvents>(bindings: &B, channel: u64) -> bool {
    let Ok(events) = bindings.binding_events_since(channel, 0) else {
        return false;
    };
    let Ok((bound, _)) = logged(&events) else {
        return false;
    };
    let len = |source: &&SourceId| std::fs::metadata(&source.path).map_or(0, |meta| meta.len());
    bound.iter().any(|source| len(source) > 0)
}

/// A source as first read: its init starts at `len`, over bytes hashing to `hash`.
#[derive(Clone, Debug)]
pub(super) struct Pinned {
    source: SourceId,
    /// The file's identity as this read opened it; `source` may keep a dev a reboot renumbered.
    live: (u64, u64),
    len: u64,
    modified: Option<SystemTime>,
    hash: String,
}

impl Pinned {
    /// A stat only: the same file, the same length and the same modification time.
    pub(super) fn unchanged(&self) -> Result<(), String> {
        let path = self.source.path.display();
        let meta = std::fs::metadata(&self.source.path);
        let meta = meta.map_err(|error| format!("source {path}: {error}"))?;
        if file_identity(&meta) != self.live {
            return Err(format!("source {path} was replaced"));
        }
        if meta.len() != self.len {
            return Err(format!("source {path} length moved off {}", self.len));
        }
        if meta.modified().ok() != self.modified {
            return Err(format!("source {path} mtime moved"));
        }
        Ok(())
    }

    pub(super) fn init(&self) -> InitSource {
        InitSource {
            source_id: self.source.clone(),
            delivery_start: self.len,
            prefix_hash: self.hash.clone(),
        }
    }
}

#[derive(Default)]
struct Turns {
    closed_at: u64,
    open: bool,
}

/// What neither Legacy nor O posts: turn ends and the TUI's own bookkeeping. Anything else
/// may post or start a turn.
pub(super) fn quiet(record: &Value) -> bool {
    let field = |value: &Value, key| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let attachment = record.get("attachment").unwrap_or(&Value::Null);
    match field(record, "type").as_deref() {
        Some("last-prompt" | "ai-title" | "mode" | "permission-mode") => true,
        Some("atis-latch" | "cost-state" | "file-history-snapshot") => true,
        Some("system") => matches!(
            field(record, "subtype").as_deref(),
            Some("stop_hook_summary" | "turn_duration" | "informational")
        ),
        Some("attachment") => field(attachment, "type").as_deref() == Some("hook_success"),
        _ => false,
    }
}

impl Turns {
    fn record(&mut self, line: &[u8], end: u64) {
        if line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        let record: Option<Value> = serde_json::from_slice(line).ok();
        let facts = record.as_ref().map(|r| classify(ShadowProvider::Claude, r));
        let facts = facts.unwrap_or_default();
        if facts.iter().any(|fact| matches!(fact, RecordFact::Idle(_))) {
            (self.closed_at, self.open) = (end, false);
        } else if facts
            .iter()
            .any(|fact| !matches!(fact, RecordFact::Unit(_, UnitKind::Recap, _)))
            || record.is_none()
        {
            self.open = true;
        }
    }
}

/// Why a read of `0..len` failed: the file did not end at `len` as a record end, or anything else.
enum Unread {
    Short(String),
    Other(String),
}

pub(super) fn codex_end(source: &SourceId) -> Result<Pinned, String> {
    use super::codex_adoption::{Closed, Parse, scan::scan};

    let meta = std::fs::metadata(&source.path).map_err(|error| error.to_string())?;
    let live = file_identity(&meta);
    let scanned = scan(&source.path, meta.len())?;
    if scanned.file != live
        || scanned.len != meta.len()
        || file_match(source, live) == FileMatch::Other
    {
        return Err("the rollout changed while reading EOF".into());
    }
    if scanned.prefix != Parse::Strict
        || scanned.closed != Closed::Own
        || scanned.session.as_deref() != Some(source.session_id.as_str())
    {
        return Err("the rollout has no verified closed EOF".into());
    }
    let pinned = Pinned {
        source: source.clone(),
        live,
        len: scanned.len,
        modified: meta.modified().ok(),
        hash: scanned.hash,
    };
    pinned.unchanged()?;
    Ok(pinned)
}

/// Reads `0..len` of `source` once: its hash, and for the current source its turns.
fn read(source: &SourceId, len: u64, turns: Option<&mut Turns>) -> Result<Pinned, Unread> {
    let path = source.path.display();
    let io = |error: std::io::Error| Unread::Other(format!("source {path}: {error}"));
    let file = File::open(&source.path).map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    let live = file_identity(&meta);
    if file_match(source, live) == FileMatch::Other {
        return Err(Unread::Other(format!("source {path} was replaced")));
    }
    if meta.len() != len {
        let held = meta.len();
        return Err(Unread::Short(format!(
            "source {path} holds {held} bytes, not {len}"
        )));
    }
    let (mut hasher, mut reader) = (Sha256::new(), BufReader::new(file.take(len)));
    let (mut at, mut line, mut turns) = (0, Vec::new(), turns);
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).map_err(io)?;
        if read == 0 {
            break;
        }
        hasher.update(&line);
        at += read as u64;
        if line.last() != Some(&b'\n') {
            return Err(Unread::Short(format!(
                "source {path} ends inside a line at {at}"
            )));
        }
        if let Some(turns) = turns.as_deref_mut() {
            turns.record(&line, at);
        }
    }
    if at != len {
        return Err(Unread::Other(format!(
            "source {path} ended at {at} while read to {len}"
        )));
    }
    Ok(Pinned {
        source: source.clone(),
        live,
        len,
        modified: meta.modified().ok(),
        hash: hex::encode(hasher.finalize()),
    })
}

#[derive(Debug)]
pub struct Snapshot {
    seq: u64,
    binding: BindingEvent,
    pinned: Vec<Pinned>,
    named: Vec<SourceId>,
}

pub(super) enum PrelaunchPin {
    Readable(Snapshot),
    Missing(MissingPrelaunch),
}

pub(super) struct MissingPrelaunch {
    binding: BindingEvent,
    end: String,
    seq: u64,
    past: Vec<Pinned>,
    named: Vec<SourceId>,
}

pub(super) fn dead_pending(event: &BindingEvent, ended: impl FnOnce(&str) -> bool) -> bool {
    matches!(&event.record, BindingRecord::Bound {
        new: BindingTarget::Pending { payload_session_id, payload_transcript_path },
        ..
    } if !payload_session_id.is_empty()
        && empty_pending(payload_transcript_path)
        && ended(payload_session_id))
}

pub(super) fn missing_source(source: &SourceId) -> bool {
    matches!(
        Fingerprint::path(source),
        Err((SourceAnomalyKind::Missing, _))
    )
}

pub(super) fn prelaunch_needs_absence(events: &[BindingEvent]) -> bool {
    let has_missing = |event: &BindingEvent| {
        bound_source(event).is_some_and(missing_source)
            || matches!(&event.record, BindingRecord::Bound {
                new: BindingTarget::Pending { payload_transcript_path, .. }, ..
            } if empty_pending(payload_transcript_path))
    };
    match logged(events) {
        Ok((bound, _)) => bound.last().is_some_and(|source| missing_source(source)),
        Err(refused) => refused.hold == Hold::Binding && events.iter().any(has_missing),
    }
}

pub(super) fn sessionless_startup_nonce(events: &[BindingEvent]) -> Option<&str> {
    use super::binding::BindingCause;
    let [event] = events else { return None };
    matches!(&event.record, BindingRecord::Bound {
        cause: BindingCause::Startup, old: None, parent_hint: None,
        new: BindingTarget::Source(source), evidence,
    } if event.seq == 1 && source.session_id.is_empty() && evidence.hook_event.is_empty())
    .then_some(event.execution_nonce.as_str())
}

pub(super) fn prelaunch_ended(
    event: &BindingEvent,
    native: &str,
    absent_nonce: Option<&str>,
    events: &[BindingEvent],
) -> bool {
    let Some(nonce) = absent_nonce else {
        return false;
    };
    if event.provider != ShadowProvider::Claude || event.tmux_session.is_empty() {
        return false;
    }
    if native.is_empty() {
        return sessionless_startup_nonce(events) == Some(nonce) && matches_startup(event);
    }
    if nonce == event.execution_nonce {
        return matches_prelaunch_source(event, native);
    }
    events.last() == Some(event)
        && bound_source(event)
            .is_some_and(|source| superseded_before_binding(event, source, nonce, None))
}

pub(super) fn pin_for_prelaunch(
    events: &[BindingEvent],
    channel: u64,
    absent_nonce: Option<String>,
) -> Result<PrelaunchPin, Refused> {
    let (bound, named) = logged(events)?;
    let current = *bound
        .last()
        .ok_or_else(|| Refused::retry("no source is bound"))?;
    let Some(end) = absent_nonce.filter(|_| missing_source(current)) else {
        return pin(events, channel).map(PrelaunchPin::Readable);
    };
    let binding = pin_binding(events, current, channel)?;
    if !prelaunch_ended(binding, &current.session_id, Some(&end), events) {
        let path = current.path.display();
        return Err(Refused::retry(format!(
            "source {path} is missing but its producer or delivery has not settled"
        )));
    }
    verify_named(named.iter().copied())?;
    Ok(PrelaunchPin::Missing(MissingPrelaunch {
        binding: binding.clone(),
        end,
        seq: events.last().map_or(0, |event| event.seq),
        past: pin_past(&bound, false)?,
        named: named.into_iter().cloned().collect(),
    }))
}

impl PrelaunchPin {
    pub(super) fn recheck<B: BindingEvents>(
        &self,
        bindings: &B,
        channel: u64,
    ) -> Result<Vec<InitSource>, Refused> {
        let missing = match self {
            Self::Readable(snapshot) => return snapshot.recheck(bindings, channel),
            Self::Missing(missing) => missing,
        };
        let events = bindings
            .binding_events_since(channel, 0)
            .map(super::renumbered::first_named)
            .map_err(|error| Refused::retry(format!("binding log: {error}")))?;
        if events.last().map_or(0, |event| event.seq) != missing.seq
            || !events.contains(&missing.binding)
        {
            return Err(Refused::new(
                Hold::Binding,
                "the missing source binding changed",
            ));
        }
        let source = bound_source(&missing.binding)
            .ok_or_else(|| Refused::retry("missing source is no longer bound"))?;
        if !missing_source(source)
            || !prelaunch_ended(
                &missing.binding,
                &source.session_id,
                Some(&missing.end),
                &events,
            )
        {
            return Err(Refused::retry(
                "the missing source or its settlement changed",
            ));
        }
        verify_named(&missing.named)?;
        for pinned in &missing.past {
            pinned.unchanged().map_err(Refused::retry)?;
        }
        Ok(missing.past.iter().map(Pinned::init).collect())
    }
}

pub fn pin(events: &[BindingEvent], channel: u64) -> Result<Snapshot, Refused> {
    pin_frontier(events, channel, false)
}

pub(super) fn pin_closed(events: &[BindingEvent], channel: u64) -> Result<Snapshot, Refused> {
    pin_frontier(events, channel, true)
}

fn pin_frontier(
    events: &[BindingEvent],
    channel: u64,
    require_close: bool,
) -> Result<Snapshot, Refused> {
    #[cfg(any(test, feature = "test-support"))]
    super::activation::test_hook::run(channel, super::activation::test_hook::Step::Snapshot)
        .map_err(Refused::retry)?;
    let (bound, named) = logged(events)?;
    let seq = events.last().map_or(0, |event| event.seq);
    let current = bound
        .last()
        .copied()
        .ok_or_else(|| Refused::new(Hold::Final, "no source is bound"))?;
    let binding = pin_binding(events, current, channel)?.clone();
    let end = len_of(&current.path).map_err(Refused::retry)?;
    let mut turns = Turns::default();
    let head = read(current, end, Some(&mut turns)).map_err(|error| match error {
        Unread::Short(detail) | Unread::Other(detail) => Refused::retry(detail),
    })?;
    if turns.open {
        return Err(Refused::new(
            Hold::OpenTurn,
            format!("a turn after {} is still open", turns.closed_at),
        ));
    }
    if require_close && turns.closed_at == 0 {
        return Err(Refused::new(
            Hold::OpenTurn,
            "the current transcript has no closed turn",
        ));
    }
    let mut pinned = vec![head];
    // Only the newest past sources within budget that still exist are pinned; a later bind of any
    // other has no cursor, so O's rotation holds it as a pending boundary instead of posting it.
    pinned.extend(pin_past(&bound, require_close)?);
    verify_named(named.iter().copied())?;
    Ok(Snapshot {
        seq,
        binding,
        pinned,
        named: named.into_iter().cloned().collect(),
    })
}

fn pin_binding<'a>(
    events: &'a [BindingEvent],
    current: &SourceId,
    channel: u64,
) -> Result<&'a BindingEvent, Refused> {
    events
        .iter()
        .rev()
        .find(|event| bound_source(event) == Some(current))
        .filter(|event| event.channel_id == channel)
        .ok_or_else(|| Refused::new(Hold::Binding, "no channel event binds the current source"))
}

fn pin_past(bound: &[&SourceId], require_close: bool) -> Result<Vec<Pinned>, Refused> {
    let mut pinned = Vec::new();
    let mut total = 0;
    for source in past_of(bound).into_iter().take(PAST_BUDGET_SOURCES) {
        let len = match std::fs::metadata(&source.path) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                let detail = format!("source {}: {error}", source.path.display());
                return Err(Refused::retry(detail));
            }
        };
        total += len;
        if total > PAST_BUDGET_BYTES {
            break;
        }
        let mut turns = Turns::default();
        match read(source, len, require_close.then_some(&mut turns)) {
            Ok(_) if turns.open => {
                return Err(Refused::new(
                    Hold::OpenTurn,
                    "an earlier transcript still has an open turn",
                ));
            }
            Ok(read) => pinned.push(read),
            Err(Unread::Short(detail) | Unread::Other(detail)) => {
                return Err(Refused::retry(detail));
            }
        }
    }
    Ok(pinned)
}

fn verify_named<'a>(sources: impl IntoIterator<Item = &'a SourceId>) -> Result<(), Refused> {
    for source in sources {
        let still = super::activation::still_empty(source);
        still.map_err(|detail| Refused::new(Hold::Final, detail))?;
    }
    Ok(())
}

/// The sources bound before the current one, newest first and each once.
fn past_of<'a>(bound: &[&'a SourceId]) -> Vec<&'a SourceId> {
    let Some(&current) = bound.last() else {
        return Vec::new();
    };
    let mut past: Vec<&SourceId> = Vec::new();
    for &source in bound.iter().rev() {
        if source != current && !past.contains(&source) {
            past.push(source);
        }
    }
    past
}

pub fn current(events: &[BindingEvent]) -> Option<(SourceId, String)> {
    let (source, event) = current_binding(events)?;
    Some((source.clone(), event.tmux_session.clone()))
}

pub(super) fn current_binding(events: &[BindingEvent]) -> Option<(&SourceId, &BindingEvent)> {
    let current = *logged(events).ok()?.0.last()?;
    let event = events
        .iter()
        .rev()
        .find(|event| bound_source(event) == Some(current))?;
    Some((current, event))
}

fn len_of(path: &Path) -> Result<u64, String> {
    let meta =
        std::fs::metadata(path).map_err(|error| format!("source {}: {error}", path.display()));
    Ok(meta?.len())
}

impl Snapshot {
    pub fn recheck<B: BindingEvents>(
        &self,
        bindings: &B,
        channel: u64,
    ) -> Result<Vec<InitSource>, Refused> {
        let events = bindings
            .binding_events_since(channel, 0)
            .map(super::renumbered::first_named)
            .map_err(|error| Refused::retry(format!("binding log: {error}")))?;
        self.verify(&events)?;
        Ok(self.pinned.iter().map(Pinned::init).collect())
    }

    pub(super) fn verify(&self, events: &[BindingEvent]) -> Result<(), Refused> {
        let (current, past) = self
            .pinned
            .split_first()
            .ok_or_else(|| Refused::retry("nothing is pinned"))?;
        if events.last().map_or(0, |event| event.seq) != self.seq
            || events
                .iter()
                .rev()
                .find(|event| bound_source(event) == Some(&current.source))
                != Some(&self.binding)
        {
            return Err(Refused::new(
                Hold::Binding,
                "the binding changed before init",
            ));
        }
        current.unchanged().map_err(Refused::retry)?;
        for pinned in past {
            pinned.unchanged().map_err(Refused::retry)?;
        }
        verify_named(&self.named)
    }
}

#[cfg(test)]
#[path = "adoption_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "adoption_terminal_tests.rs"]
mod terminal_tests;
