use std::collections::HashMap;

use super::WriterAlarm;
use super::binding::{BindingEvent, BindingRecord, BindingTarget};
use super::rotation::{binding_baseline, bound_source};
use crate::services::tui_o::shadow::capture::{Fingerprint, SourceCapture, same_file};
use crate::services::tui_o::shadow::{ShadowProvider, SourceAnomalyKind, SourceId};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::spool::{Cursor, source_key};

pub(super) fn canonical<'a>(
    cursors: impl Iterator<Item = &'a Cursor>,
    source: &SourceId,
) -> Result<SourceId, String> {
    let mut stored =
        (cursors.map(|cursor| &cursor.source)).filter(|stored| same_file(stored, source));
    match (stored.next(), stored.next()) {
        (None, _) => Ok(source.clone()),
        (Some(one), None) => Ok(one.clone()),
        (Some(_), Some(_)) => Err(ambiguous(source)),
    }
}

pub(super) fn unique<'a>(cursors: impl Iterator<Item = &'a Cursor>) -> Result<(), String> {
    let mut seen: Vec<&SourceId> = Vec::new();
    for cursor in cursors {
        if seen.iter().any(|source| same_file(source, &cursor.source)) {
            return Err(ambiguous(&cursor.source));
        }
        seen.push(&cursor.source);
    }
    Ok(())
}

fn loosely_same(stored: &SourceId, source: &SourceId) -> bool {
    let (one, other) = (&stored.session_id, &source.session_id);
    let sessions = one == other || one.is_empty() || other.is_empty();
    stored.path == source.path && stored.ino == source.ino && sessions
}

pub(crate) fn claude_resume_offset(
    cursors: &[Cursor],
    source: &SourceId,
) -> Result<Option<u64>, String> {
    let exact = canonical(cursors.iter(), source)?;
    if let Some(cursor) = cursors.iter().find(|cursor| cursor.source == exact) {
        return Ok(Some(cursor.captured_through));
    }
    let mut loose = cursors
        .iter()
        .filter(|cursor| loosely_same(&cursor.source, source));
    match (loose.next(), loose.next()) {
        (cursor, None) => Ok(cursor.map(|cursor| cursor.captured_through)),
        (_, Some(_)) => Err(ambiguous(source)),
    }
}

fn ambiguous(source: &SourceId) -> String {
    let path = source.path.display();
    format!("source {path} names more than one stored source")
}

pub(super) fn map_sources(event: &mut BindingEvent, mut map: impl FnMut(&SourceId) -> SourceId) {
    match &mut event.record {
        BindingRecord::Bound {
            old,
            new,
            parent_hint,
            ..
        } => {
            for source in old.iter_mut().chain(parent_hint.iter_mut()) {
                *source = map(source);
            }
            if let BindingTarget::Source(source) = new {
                *source = map(source);
            }
        }
        BindingRecord::Resolved { source, .. } => *source = map(source),
        BindingRecord::Rejected { .. } => {}
    }
}

pub(super) fn first_named(mut events: Vec<BindingEvent>) -> Vec<BindingEvent> {
    let mut first: HashMap<(String, std::path::PathBuf, u64), SourceId> = HashMap::new();
    for event in &mut events {
        map_sources(event, |source| {
            let key = (source.session_id.clone(), source.path.clone(), source.ino);
            first.entry(key).or_insert_with(|| source.clone()).clone()
        });
    }
    events
}

pub(super) fn source_missing(source: &SourceId) -> bool {
    matches!(
        Fingerprint::path(source),
        Err((SourceAnomalyKind::Missing, _))
    )
}

pub(super) fn halt_if_missing(source: &SourceId, detail: impl Into<String>) -> WriterAlarm {
    if source_missing(source) {
        WriterAlarm::HaltedMissingSource {
            source: source.clone(),
            detail: detail.into(),
        }
    } else {
        halted(detail)
    }
}

pub(super) enum Reopen {
    Changed,
    Unread(std::io::Error),
}

impl Reopen {
    pub(super) fn halt_at(self, source: &SourceId) -> WriterAlarm {
        match self {
            Self::Changed => halted("source bytes before the cursor changed"),
            Self::Unread(error) => Self::unread_at(error, source, "source reopen"),
        }
    }

    pub(super) fn unread_at(error: std::io::Error, source: &SourceId, stage: &str) -> WriterAlarm {
        let detail = format!("{stage}: {error}");
        if error.kind() == std::io::ErrorKind::NotFound {
            halt_if_missing(source, detail)
        } else {
            halted(detail)
        }
    }
}

pub(super) fn reopen(cursor: &Cursor) -> Result<SourceCapture, Reopen> {
    let (source, through) = (cursor.source.clone(), cursor.captured_through);
    SourceCapture::reopen(source, through, &cursor.prefix_hash).map_err(|error| {
        match error.kind() {
            std::io::ErrorKind::InvalidData => Reopen::Changed,
            _ => Reopen::Unread(error),
        }
    })
}

pub(super) type Logged = (Vec<BindingEvent>, Vec<BindingEvent>);

pub(super) struct Names {
    provider: ShadowProvider,
    confirmed: HashMap<String, String>,
    ready: bool,
}

impl Names {
    pub(super) fn new(provider: ShadowProvider) -> Self {
        let (confirmed, ready) = (HashMap::new(), false);
        Self {
            provider,
            confirmed,
            ready,
        }
    }

    pub(super) fn from(&self, after: u64) -> u64 {
        if self.ready { after } else { 0 }
    }

    fn stored<'a>(
        &self,
        store: &'a ChannelStore,
        source: &SourceId,
    ) -> Result<Option<(&'a Cursor, bool)>, String> {
        let exact = canonical(store.cursors(), source)?;
        if let Some(cursor) = store.cursors().find(|cursor| cursor.source == exact) {
            return Ok(Some((cursor, false)));
        }
        if self.provider != ShadowProvider::Claude {
            return Ok(None);
        }
        let mut loose = store
            .cursors()
            .filter(|cursor| self.compatible(&cursor.source, source));
        match (loose.next(), loose.next()) {
            (Some(one), None) => Ok(Some((one, true))),
            _ => Ok(None),
        }
    }

    fn compatible(&self, stored: &SourceId, source: &SourceId) -> bool {
        let taken = self.confirmed.get(&source_key(stored));
        loosely_same(stored, source) && taken.is_none_or(|taken| *taken == source.session_id)
    }

    fn confirm(&mut self, stored: &SourceId, source: &SourceId) {
        if stored.session_id.is_empty() && !source.session_id.is_empty() {
            let session = source.session_id.clone();
            self.confirmed.entry(source_key(stored)).or_insert(session);
        }
    }

    pub(super) fn session<'a>(&'a self, source: &'a SourceId) -> &'a str {
        let taken = self.confirmed.get(&source_key(source));
        taken.map_or(source.session_id.as_str(), String::as_str)
    }

    pub(super) fn stored_name(&self, store: &ChannelStore, source: &SourceId) -> Option<SourceId> {
        match self.stored(store, source) {
            Ok(stored) => Some(stored.map_or_else(|| source.clone(), |(c, _)| c.source.clone())),
            Err(_) => None,
        }
    }

    pub(super) fn bind_name(
        &mut self,
        store: &ChannelStore,
        source: &SourceId,
    ) -> Result<SourceId, WriterAlarm> {
        match self.stored(store, source).map_err(halted)? {
            Some((cursor, true)) => {
                reopen(cursor).map_err(|failed| failed.halt_at(&cursor.source))?;
                self.confirm(&cursor.source, source);
                Ok(cursor.source.clone())
            }
            Some((cursor, false)) => Ok(cursor.source.clone()),
            None => Ok(source.clone()),
        }
    }

    pub(super) fn read(
        &mut self,
        store: &ChannelStore,
        events: Vec<BindingEvent>,
        after: u64,
        applied: Option<u64>,
    ) -> Result<Option<Logged>, WriterAlarm> {
        if self.from(after) == 0 {
            self.rebuild(store, &events, applied).map_err(halted)?;
        }
        let mut named = events.clone();
        let mut failed = Ok(());
        for event in &mut named {
            map_sources(event, |source| match self.stored(store, source) {
                Ok(stored) => stored.map_or_else(|| source.clone(), |(c, _)| c.source.clone()),
                Err(error) => {
                    failed = Err(error);
                    source.clone()
                }
            });
        }
        failed.map_err(halted)?;
        let past = |event: &BindingEvent| event.seq > after;
        let (events, named) = (
            events.into_iter().filter(past),
            named.into_iter().filter(past),
        );
        Ok(Some((events.collect(), named.collect())))
    }

    fn rebuild(
        &mut self,
        store: &ChannelStore,
        events: &[BindingEvent],
        applied: Option<u64>,
    ) -> Result<(), String> {
        (self.confirmed, self.ready) = (HashMap::new(), true);
        let resolved: HashMap<u64, &SourceId> = (events.iter())
            .filter_map(|event| match &event.record {
                BindingRecord::Resolved {
                    resolves_seq,
                    source,
                } => Some((*resolves_seq, source)),
                _ => None,
            })
            .collect();
        for event in events
            .iter()
            .filter(|e| applied.is_none_or(|seq| e.seq <= seq))
        {
            let BindingRecord::Bound {
                old,
                new,
                parent_hint,
                ..
            } = &event.record
            else {
                continue;
            };
            let new = match new {
                BindingTarget::Source(source) => Some(source),
                BindingTarget::Pending { .. } => resolved.get(&event.seq).copied(),
            };
            let Some(new) = new else {
                continue;
            };
            for source in old.iter().chain(parent_hint).chain([new]) {
                if let Some((cursor, true)) = self.stored(store, source)? {
                    self.confirm(&cursor.source, source);
                }
            }
        }
        Ok(())
    }

    pub(super) fn start(
        &self,
        store: &ChannelStore,
        (raw, named): &Logged,
    ) -> Result<Option<u64>, WriterAlarm> {
        if let Some(floor) = store.init().binding_floor(None) {
            return Ok(Some(floor));
        }
        if store.init().sources.is_empty() {
            return Ok(Some(0));
        }
        let Some(mut seq) = binding_baseline(named, |source| store.cursor(source).is_some()) else {
            return Ok(None);
        };
        if let Some(refresh) = raw.iter().find(|event| {
            event.seq <= seq
                && event.source_refresh().is_some_and(|(_, new)| {
                    store
                        .cursors()
                        .any(|cursor| cursor.source != *new && same_file(&cursor.source, new))
                })
        }) {
            seq = refresh.seq.saturating_sub(1);
        }
        let source = raw
            .iter()
            .find(|event| event.seq == seq)
            .and_then(bound_source);
        let stored = source.map(|source| self.stored(store, source)).transpose();
        if let Some((cursor, true)) = stored.map_err(halted)?.flatten() {
            if cursor.retired {
                return Err(halted("retired baseline alias has no verified checkpoint"));
            }
            reopen(cursor).map_err(|failed| failed.halt_at(&cursor.source))?;
        }
        Ok(Some(seq))
    }
}

fn halted(detail: impl Into<String>) -> WriterAlarm {
    let detail = detail.into();
    WriterAlarm::Halted { detail }
}
