//! The binding event log as O reads it: records in seq order and a change notice. O never
//! writes it; the log implements `BindingEvents` and is the one thing passed to the actor.

use std::path::PathBuf;
#[cfg(unix)]
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_prompt_dedupe::binding_events as p5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingCause {
    Startup,
    Resume,
    Clear,
    Compact,
    Continuation,
    Fork,
    SameSessionVerified,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingTarget {
    Source(SourceId),
    /// The transcript file did not exist yet; a later `Resolved` names it.
    Pending {
        payload_session_id: String,
        payload_transcript_path: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEvidence {
    pub hook_event: String,
    pub received_at: DateTime<Utc>,
    /// The binding writer judged this prompt to supersede its pane's waiting Pending.
    #[serde(default)]
    pub reclaims: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingRecord {
    Bound {
        old: Option<SourceId>,
        new: BindingTarget,
        cause: BindingCause,
        parent_hint: Option<SourceId>,
        evidence: BindingEvidence,
    },
    /// Names the file of the `Pending` bind at `resolves_seq`.
    Resolved { resolves_seq: u64, source: SourceId },
    /// A refused bind may close one Pending without binding a source.
    Rejected {
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closes: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEvent {
    /// Per-channel, starting at 1 and increasing by one.
    pub seq: u64,
    pub channel_id: u64,
    pub provider: ShadowProvider,
    pub tmux_session: String,
    pub execution_nonce: String,
    pub record: BindingRecord,
    pub committed_at: DateTime<Utc>,
}

impl BindingEvent {
    pub fn resolved_source<'a>(
        &'a self,
        events: &'a [BindingEvent],
    ) -> Result<Option<(&'a SourceId, u64)>, &'static str> {
        let BindingRecord::Bound { new, .. } = &self.record else {
            return Ok(None);
        };
        if let BindingTarget::Source(source) = new {
            return Ok(Some((source, self.seq)));
        }
        let mut settled = events.iter().filter(|later| match &later.record {
            BindingRecord::Resolved { resolves_seq, .. } => *resolves_seq == self.seq,
            BindingRecord::Rejected { closes, .. } => *closes == Some(self.seq),
            _ => false,
        });
        let later = settled.next().ok_or("binding resolution missing")?;
        let same_run = later.tmux_session == self.tmux_session
            && later.execution_nonce == self.execution_nonce;
        if settled.next().is_some() || later.seq <= self.seq {
            return Err("binding resolution ambiguous");
        }
        match &later.record {
            BindingRecord::Resolved { source, .. } if same_run => Ok(Some((source, later.seq))),
            BindingRecord::Rejected { .. } => Ok(None),
            _ => Err("binding resolution ambiguous"),
        }
    }
}

pub fn bound_source(event: &BindingEvent) -> Option<&SourceId> {
    match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => Some(source),
        _ => None,
    }
}

pub trait BindingEvents: Send + Sync + 'static {
    /// The channel's events with a seq above `after`, in seq order.
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String>;
    /// The channel's whole log as recorded, with no bind held by the current source policy; a log
    /// without such a policy reads as delivered.
    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        self.binding_events_since(channel, 0)
    }
    #[cfg(unix)]
    fn native_bindings(&self, channel: u64) -> Result<Arc<NativeBindings>, String> {
        NativeBindings::from_log(channel, self.binding_events_since(channel, 0)?)
    }
    #[cfg(unix)]
    fn verify_native_origin(
        &self,
        channel: u64,
        (seq, session, nonce, source): (u64, &str, &str, &SourceId),
    ) -> Result<(), String> {
        let index = self.native_bindings(channel)?;
        let event = index.at(seq).ok_or("native binding missing")?;
        let bound = match &event.record {
            BindingRecord::Bound { new, .. } => match new {
                BindingTarget::Source(source) => Some(source),
                BindingTarget::Pending { .. } => index.first_resolution(event.seq),
            },
            _ => None,
        };
        if event.channel_id != channel
            || event.provider == ShadowProvider::Antigravity
            || event.tmux_session != session
            || event.execution_nonce != nonce
            || seq == 0
            || nonce.is_empty()
            || bound != Some(source)
        {
            return Err("native source binding superseded".into());
        }
        if index
            .refreshed_after(session, source, seq)
            .is_some_and(|new| new != source)
        {
            return Err("native source refresh superseded the proof".into());
        }
        Ok(())
    }
    #[cfg(unix)]
    fn latest_native_binding_seq(&self, channel: u64) -> Result<Option<u64>, String> {
        let index = self.native_bindings(channel)?;
        Ok(index.latest_bound().map(|event| event.seq))
    }
    /// The channel's latest committed seq, updated after each append.
    fn subscribe(&self, channel: u64) -> watch::Receiver<u64>;
}

#[cfg(unix)]
#[derive(Default)]
pub(super) struct OfferLog {
    index: Option<(u64, Arc<NativeBindings>)>,
}

#[cfg(unix)]
impl OfferLog {
    pub(super) fn origins(
        &mut self,
        channel: u64,
        tail: u64,
        bindings: &impl BindingEvents,
    ) -> Result<Arc<NativeBindings>, String> {
        if let Some((at, index)) = &self.index
            && *at == tail
            && tail != u64::MAX
        {
            return Ok(index.clone());
        }
        self.index = None;
        let index = bindings.native_bindings(channel)?;
        self.index = Some((tail, index.clone()));
        Ok(index)
    }

    pub(super) fn current(&self) -> Option<&NativeBindings> {
        self.index.as_ref().map(|(_, index)| index.as_ref())
    }
}

/// The P5 binding event log read as O's port; a corrupt or unreadable log is an error, never a
/// shorter list, so the actor alarms instead of acting on a partial history.
pub struct BindingLog;

impl BindingLog {
    /// Events past `after`, each bind held as `policy` judges it.
    fn read(
        channel: u64,
        after: u64,
        policy: fn(&[&p5::BindingEvent]) -> Vec<bool>,
    ) -> Result<Vec<BindingEvent>, String> {
        let history = p5::binding_judgments(channel).map_err(|e| e.to_string())?;
        let Some(history) = history else {
            return Ok(Vec::new());
        };
        let events: Vec<_> = history.since(after).collect();
        let judged: Vec<_> = events.iter().map(|(event, _)| *event).collect();
        let allowed = policy(&judged);
        (events.into_iter().zip(allowed))
            .map(|((event, reclaims), allowed)| judged_from_p5(event, reclaims, allowed))
            .collect()
    }
}

impl BindingEvents for BindingLog {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        let policy = crate::services::tui_prompt_dedupe::codex_verified_events_allowed;
        Self::read(channel, after, policy)
    }

    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        Self::read(channel, 0, |events| vec![true; events.len()])
    }

    #[cfg(unix)]
    fn native_bindings(&self, channel: u64) -> Result<Arc<NativeBindings>, String> {
        let index = Self::claude_cached(channel)?;
        if index.foreign.is_none() {
            return Ok(index);
        }
        NativeBindings::from_log(channel, self.binding_events_since(channel, 0)?)
    }

    fn subscribe(&self, channel: u64) -> watch::Receiver<u64> {
        p5::subscribe_binding_events(channel).unwrap_or_else(|_| watch::channel(u64::MAX).1)
    }
}

#[cfg(unix)]
impl BindingLog {
    fn claude_cached(channel: u64) -> Result<Arc<NativeBindings>, String> {
        p5::project_binding_history(channel, |history| {
            static REVISION: AtomicU64 = AtomicU64::new(0);
            let (mut events, mut foreign) = (Vec::new(), None);
            let mut seen = std::collections::HashSet::new();
            for (event, reclaims) in history.iter().flat_map(|history| history.since(0)) {
                if !seen.insert(event.seq) {
                    return Err(std::io::Error::other(
                        "native binding sequence is ambiguous",
                    ));
                }
                if event.provider != "claude" {
                    if event.provider != "codex" {
                        return Err(std::io::Error::other(format!(
                            "binding event {} names provider {:?}",
                            event.seq, event.provider
                        )));
                    }
                    foreign.get_or_insert((event.seq, event.channel_id, ShadowProvider::Codex));
                    continue;
                }
                if event.channel_id != channel {
                    foreign.get_or_insert((event.seq, event.channel_id, ShadowProvider::Claude));
                }
                events.push(judged_from_p5(event, reclaims, true).map_err(std::io::Error::other)?);
            }
            let version = REVISION.fetch_add(1, Ordering::Relaxed);
            let mut index = NativeBindings::new(channel, events, Some(version));
            index.foreign = foreign;
            Ok(index)
        })
        .map_err(|e| e.to_string())
    }
}

/// One channel's P5 log as its actor reads it; an event of another channel or provider is an
/// error, so the actor alarms instead of following a foreign bind.
pub struct ChannelBindingLog {
    channel: u64,
    provider: ShadowProvider,
}

impl ChannelBindingLog {
    pub fn new(channel: u64, provider: ShadowProvider) -> Self {
        Self { channel, provider }
    }

    fn own(
        &self,
        channel: u64,
        read: impl FnOnce() -> Result<Vec<BindingEvent>, String>,
    ) -> Result<Vec<BindingEvent>, String> {
        if channel != self.channel {
            return Err(format!(
                "channel {}'s binding log read for {channel}",
                self.channel
            ));
        }
        let events = read()?;
        let foreign = events
            .iter()
            .find(|event| event.channel_id != channel || event.provider != self.provider);
        match foreign {
            Some(event) => Err(format!(
                "binding event {} names channel {} {:?}",
                event.seq, event.channel_id, event.provider
            )),
            None => Ok(events),
        }
    }
}

impl BindingEvents for ChannelBindingLog {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        self.own(channel, || BindingLog.binding_events_since(channel, after))
    }

    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        self.own(channel, || BindingLog.binding_history(channel))
    }

    #[cfg(unix)]
    fn native_bindings(&self, channel: u64) -> Result<Arc<NativeBindings>, String> {
        if channel != self.channel || self.provider == ShadowProvider::Antigravity {
            return Err("native bindings requested outside the owning channel".into());
        }
        if self.provider == ShadowProvider::Codex {
            return NativeBindings::from_log(channel, self.binding_events_since(channel, 0)?);
        }
        let index = BindingLog::claude_cached(channel)?;
        if let Some((seq, actual, provider)) = &index.foreign {
            return Err(format!(
                "binding event {seq} names channel {actual} {provider:?}"
            ));
        }
        Ok(index)
    }

    fn subscribe(&self, _channel: u64) -> watch::Receiver<u64> {
        BindingLog.subscribe(self.channel)
    }
}

/// `event` as O reads it, where `source_allowed` is its Codex source policy verdict.
fn judged_from_p5(
    event: &p5::BindingEvent,
    reclaims: bool,
    source_allowed: bool,
) -> Result<BindingEvent, String> {
    let provider = match event.provider.as_str() {
        "claude" => ShadowProvider::Claude,
        "codex" => ShadowProvider::Codex,
        other => {
            return Err(format!(
                "binding event {} names provider {other:?}",
                event.seq
            ));
        }
    };
    let record = match &event.new {
        p5::BindingTarget::Source(_) | p5::BindingTarget::Resolved { .. } if !source_allowed => {
            BindingRecord::Rejected {
                detail: "Codex source proof or delivery permission held".into(),
                closes: match &event.new {
                    p5::BindingTarget::Resolved { pending_seq, .. } => Some(*pending_seq),
                    _ => None,
                },
            }
        }
        p5::BindingTarget::Source(source) => {
            bound(event, reclaims, BindingTarget::Source(source.clone()))
        }
        p5::BindingTarget::Pending {
            payload_session_id,
            payload_transcript_path,
        } => {
            let payload_transcript_path = payload_transcript_path
                .as_deref()
                .unwrap_or_default()
                .into();
            let pending = BindingTarget::Pending {
                payload_session_id: payload_session_id.clone(),
                payload_transcript_path,
            };
            bound(event, reclaims, pending)
        }
        p5::BindingTarget::Resolved {
            pending_seq,
            source,
        } => BindingRecord::Resolved {
            resolves_seq: *pending_seq,
            source: source.clone(),
        },
        p5::BindingTarget::Rejected { reason, .. } => BindingRecord::Rejected {
            detail: reason.clone(),
            closes: if provider == ShadowProvider::Codex {
                p5::codex::terminal_pending_at_seq(event.channel_id, event.seq)
                    .map_err(|error| error.to_string())?
            } else {
                None
            },
        },
    };
    Ok(BindingEvent {
        seq: event.seq,
        channel_id: event.channel_id,
        provider,
        tmux_session: event.tmux_session.clone(),
        execution_nonce: event.execution_nonce.clone().unwrap_or_default(),
        record,
        committed_at: event.committed_at,
    })
}

fn bound(event: &p5::BindingEvent, reclaims: bool, new: BindingTarget) -> BindingRecord {
    let cause = match event.cause {
        p5::BindingCause::Startup => BindingCause::Startup,
        p5::BindingCause::Resume => BindingCause::Resume,
        p5::BindingCause::Clear => BindingCause::Clear,
        p5::BindingCause::Compact => BindingCause::Compact,
        p5::BindingCause::Continuation => BindingCause::Continuation,
        p5::BindingCause::Fork => BindingCause::Fork,
        p5::BindingCause::SameSessionVerified => BindingCause::SameSessionVerified,
        p5::BindingCause::Unknown => BindingCause::Unknown,
    };
    let evidence = BindingEvidence {
        hook_event: event.evidence.hook_event.clone().unwrap_or_default(),
        received_at: event.evidence.received_at,
        reclaims,
    };
    BindingRecord::Bound {
        old: event.old.clone(),
        new,
        cause,
        parent_hint: event.parent_hint.clone(),
        evidence,
    }
}

#[cfg(unix)]
#[derive(Default)]
struct SourceOrigins {
    first: Option<usize>,
    targeted: HashMap<String, HashMap<String, usize>>,
}

#[cfg(unix)]
type FileKey = (String, PathBuf, u64);

#[cfg(unix)]
#[derive(Default)]
struct Refreshes {
    max_seq: u64,
    rows: Vec<usize>,
}

#[cfg(unix)]
pub struct NativeBindings {
    events: Vec<BindingEvent>,
    at: HashMap<u64, usize>,
    resolved: HashMap<u64, usize>,
    sources: HashMap<SourceId, SourceOrigins>,
    refreshes: HashMap<String, HashMap<FileKey, Refreshes>>,
    latest_bound: Option<usize>,
    version: Option<u64>,
    foreign: Option<(u64, u64, ShadowProvider)>,
}

#[cfg(unix)]
impl NativeBindings {
    fn from_log(channel: u64, events: Vec<BindingEvent>) -> Result<Arc<Self>, String> {
        let provider = events.first().map(|event| event.provider);
        if let Some(event) = events.iter().find(|event| {
            event.channel_id != channel
                || Some(event.provider) != provider
                || event.provider == ShadowProvider::Antigravity
        }) {
            return Err(format!("foreign native binding event {}", event.seq));
        }
        let index = Self::new(channel, events, None);
        if index.at.len() != index.events.len() {
            return Err("native binding sequence is ambiguous".into());
        }
        Ok(Arc::new(index))
    }

    fn new(channel: u64, events: Vec<BindingEvent>, version: Option<u64>) -> Self {
        let own = |event: &BindingEvent| event.channel_id == channel;
        let (mut at, mut resolved, mut resolutions) = (
            HashMap::new(),
            HashMap::new(),
            HashMap::<u64, Vec<&SourceId>>::new(),
        );
        let (mut refreshes, mut latest_bound) =
            (HashMap::<String, HashMap<FileKey, Refreshes>>::new(), None);
        for (index, event) in events.iter().enumerate() {
            at.entry(event.seq).or_insert(index);
            if let BindingRecord::Resolved {
                resolves_seq,
                source,
            } = &event.record
            {
                resolved.entry(*resolves_seq).or_insert(index);
                if own(event) {
                    resolutions.entry(*resolves_seq).or_default().push(source);
                }
            }
            if own(event) && matches!(event.record, BindingRecord::Bound { .. }) {
                latest_bound = Some(index);
            }
            if let Some((_, source)) = event.source_refresh() {
                let entries = refreshes
                    .entry(event.tmux_session.clone())
                    .or_default()
                    .entry((source.session_id.clone(), source.path.clone(), source.ino))
                    .or_default();
                entries.max_seq = entries.max_seq.max(event.seq);
                entries.rows.push(index);
            }
        }
        let mut sources = HashMap::<SourceId, SourceOrigins>::new();
        for (index, event) in events.iter().enumerate() {
            if !own(event)
                || event.seq == 0
                || event.tmux_session.trim().is_empty()
                || event.execution_nonce.trim().is_empty()
            {
                continue;
            }
            let exact;
            let bound = match &event.record {
                BindingRecord::Bound {
                    new: BindingTarget::Source(bound),
                    ..
                } => {
                    exact = [bound];
                    &exact[..]
                }
                BindingRecord::Bound {
                    new: BindingTarget::Pending { .. },
                    ..
                } => resolutions.get(&event.seq).map_or(&[][..], Vec::as_slice),
                _ => continue,
            };
            for source in bound {
                let origins = sources.entry((**source).clone()).or_default();
                origins.first.get_or_insert(index);
                origins
                    .targeted
                    .entry(event.tmux_session.clone())
                    .or_default()
                    .insert(event.execution_nonce.clone(), index);
            }
        }
        Self {
            events,
            at,
            resolved,
            sources,
            refreshes,
            latest_bound,
            version,
            foreign: None,
        }
    }

    fn at(&self, seq: u64) -> Option<&BindingEvent> {
        self.at.get(&seq).map(|index| &self.events[*index])
    }

    fn first_resolution(&self, seq: u64) -> Option<&SourceId> {
        let index = self.resolved.get(&seq)?;
        match &self.events[*index].record {
            BindingRecord::Resolved { source, .. } => Some(source),
            _ => None,
        }
    }

    pub(super) fn latest_bound(&self) -> Option<&BindingEvent> {
        self.latest_bound.map(|index| &self.events[index])
    }

    pub(super) fn version(&self) -> Option<u64> {
        self.version
    }

    pub(super) fn for_source(
        &self,
        source: &SourceId,
        target: Option<&serde_json::Value>,
    ) -> Option<&BindingEvent> {
        match target {
            Some(target) => self.for_execution(
                source,
                target["owner"].as_str()?,
                target["execution_nonce"].as_str()?,
            ),
            None => Some(&self.events[self.sources.get(source)?.first?]),
        }
    }

    pub(super) fn for_execution(
        &self,
        source: &SourceId,
        owner: &str,
        nonce: &str,
    ) -> Option<&BindingEvent> {
        let index = self.sources.get(source)?.targeted.get(owner)?.get(nonce)?;
        Some(&self.events[*index])
    }

    fn refreshed_after(&self, session: &str, source: &SourceId, after: u64) -> Option<&SourceId> {
        let rows = self.refreshes.get(session)?.get(&(
            source.session_id.clone(),
            source.path.clone(),
            source.ino,
        ))?;
        if rows.max_seq <= after {
            return None;
        }
        let row = rows
            .rows
            .iter()
            .rev()
            .map(|i| &self.events[*i])
            .find(|row| row.seq > after)?;
        row.source_refresh().map(|(_, new)| new)
    }
}

#[cfg(all(test, unix))]
#[path = "binding/terminal_tests.rs"]
pub(crate) mod terminal_tests;
