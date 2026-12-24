//! Source rotation state: the consumed binding seq and each bound source's start boundary.
//! Both files are replaced atomically; only resolution or explicit provisional refinement changes a decided boundary.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::ledger::{self, LedgerEntry};
use super::spool::{Cursor, source_key, write_binding_cursor};
use super::{ChannelStore, LEDGER_FILE, OStore, StoreError, damage, durable};
use crate::services::tui_o::shadow::capture::{Fingerprint, stat};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingRecord, BindingTarget,
};

pub const CHECKPOINT_FILE: &str = "binding_checkpoint";
pub const BOUNDARY_FILE: &str = "boundary";
pub(crate) const FRESH_SELECTION_FILE: &str = "fresh_selection";
pub(crate) const TAKEOVER_END_FILE: &str = "takeover_end";

/// The end of the execution a late takeover took; its source and nonce tie it to that init.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakeoverEnd {
    pub source: SourceId,
    pub nonce: String,
    pub basis: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FreshSelection {
    schema: u32,
    channel: u64,
    pub(crate) nonce: String,
    pub(crate) keys: Vec<String>,
}

impl ChannelStore {
    /// The stored fresh selection's nonce, for upper-crate tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn fresh_selection_nonce_for_test(&self) -> Result<Option<String>, StoreError> {
        Ok(self.fresh_selection()?.map(|selection| selection.nonce))
    }

    pub(crate) fn fresh_selection(&self) -> Result<Option<FreshSelection>, StoreError> {
        let read: Option<FreshSelection> =
            durable::read_json(&self.dir.join(FRESH_SELECTION_FILE))?;
        if let Some(record) = &read {
            let valid = record.schema == 1
                && record.channel == self.init.channel
                && !record.nonce.trim().is_empty()
                && record.keys.iter().all(|key| {
                    key.len() == 32
                        && key
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
                && record.keys.windows(2).all(|keys| keys[0] < keys[1]);
            if !valid {
                return Err(damage("fresh selection identity or keys are invalid"));
            }
        }
        Ok(read)
    }

    pub(crate) fn write_fresh_selection(
        &mut self,
        nonce: String,
        mut keys: Vec<String>,
    ) -> Result<(), StoreError> {
        keys.sort();
        keys.dedup();
        let record = FreshSelection {
            schema: 1,
            channel: self.init.channel,
            nonce,
            keys,
        };
        self.mutate(|store| durable::replace_json(&store.dir.join(FRESH_SELECTION_FILE), &record))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Boundary {
    /// Still inside the inherited prefix; nothing from the source is owed yet.
    Undecided,
    /// Records starting at or after `from` are owed.
    Owed { from: u64 },
    /// The source spools but posts nothing until its delivery start is known.
    Pending { candidates: Vec<u64> },
}

impl Boundary {
    pub(in crate::services::tui_o) fn owes(&self, start: u64) -> bool {
        matches!(self, Self::Owed { from } if start >= *from)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLink {
    pub source: SourceId,
    pub seq: u64,
    /// The verified parent; rows whose identities its consumed bytes hold are not owed again.
    pub parent: Option<SourceId>,
    pub committed_at: DateTime<Utc>,
    pub boundary: Boundary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_candidate: Option<HotCandidate>,
}

/// Fixed at first hot attachment; an old Pending never gains this eligibility on restore.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotCandidate {
    pub channel: u64,
    pub pane: String,
    pub nonce: String,
    pub parent: SourceId,
}

/// The binding and captured snapshots that justified an automatic start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundaryEvidence {
    pub candidate: HotCandidate,
    pub seq: u64,
    pub through: u64,
    pub prefix_hash: String,
    pub parent_through: u64,
    pub parent_hash: String,
}

/// The source an old one was rotated to and what that hop measured. The extra fields sit beside
/// the source's own, so a reader that knows only `SourceId` reads the same identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Successor {
    #[serde(flatten)]
    pub source: SourceId,
    /// Seq of the bind that made the hop; absent in records written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmux_session: Option<String>,
    /// The old source's length when the hop was applied; the successor waits until it is spooled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_to: Option<u64>,
    /// Seq of the provider record showing the old source's session was left, or of the hop's own
    /// bind when a confirmed clear end shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<u64>,
}

impl From<SourceId> for Successor {
    /// The shape of a record written before the hop's fields were kept.
    fn from(source: SourceId) -> Self {
        Self {
            source,
            seq: None,
            tmux_session: None,
            drain_to: None,
            proof: None,
            replaced_by: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rotation {
    /// Sources a bind attached, by spool key.
    pub links: BTreeMap<String, SourceLink>,
    /// The source each old one was rotated to; binding a source again clears its entry.
    pub successors: BTreeMap<String, Successor>,
    /// Devices linked by a prefix-verified rekey, indexed by the installed source key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) devices: BTreeMap<String, Vec<u64>>,
    /// Presence records the warning; a settled prefix also permits skipping replay.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) missing_parked: BTreeMap<String, Option<SettledParkedPrefix>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SettledParkedPrefix {
    pub(crate) through: u64,
    pub(crate) prefix_hash: String,
    pub(crate) bind_seq: u64,
    pub(crate) owed_from: u64,
    pub(crate) captured_any: bool,
}

impl Rotation {
    pub(super) fn delivery_scope(
        &self,
        key: &str,
        source: &SourceId,
        ledger: &ledger::LedgerState,
    ) -> Option<(u64, u64)> {
        let scope = match self.links.get(key) {
            Some(link) if &link.source == source => link.spool_gc_start()?,
            Some(_) => return None,
            None => (0, 0),
        };
        let resolved = ledger.boundary_resolved(source);
        resolved.is_none_or(|from| from == scope.1).then_some(scope)
    }

    pub(crate) fn devices(&self, source: &SourceId) -> &[u64] {
        self.devices
            .get(&source_key(source))
            .map_or(&[], Vec::as_slice)
    }

    pub fn link(&self, source: &SourceId) -> Option<&SourceLink> {
        self.links.get(&source_key(source))
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Checkpoint {
    channel: u64,
    seq: u64,
    #[serde(default)]
    atomic: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BindingPublication {
    checkpoint: Checkpoint,
    rotation: Rotation,
    cursor: Option<Cursor>,
}

impl BindingPublication {
    pub(super) fn install(self, dir: &Path) -> Result<(), StoreError> {
        if !dir.ends_with(self.checkpoint.channel.to_string()) || !self.checkpoint.atomic {
            return Err(damage("binding publication names another channel"));
        }
        replace_rotation(dir, &self.rotation)?;
        if let Some(cursor) = self.cursor {
            write_binding_cursor(dir, &source_key(&cursor.source), &cursor)?;
        }
        self.checkpoint.write(dir)
    }
}

impl Checkpoint {
    fn read(dir: &Path, channel: u64) -> Result<Option<Self>, StoreError> {
        let read: Option<Self> = durable::read_json(&dir.join(CHECKPOINT_FILE))?;
        if read.is_some_and(|checkpoint| checkpoint.channel != channel) {
            return Err(damage("binding checkpoint names another channel"));
        }
        Ok(read)
    }

    fn write(self, dir: &Path) -> Result<(), StoreError> {
        durable::replace_json(&dir.join(CHECKPOINT_FILE), &self)
    }
}

pub(crate) struct RefinedLink {
    before: SourceLink,
    pub(crate) after: SourceLink,
    _ledger: durable::LockedFile,
}

fn replace_rotation(dir: &Path, next: &Rotation) -> Result<(), StoreError> {
    durable::replace_json(&dir.join(BOUNDARY_FILE), next)
}

fn immutable_boundaries(
    current: &Rotation,
    next: &Rotation,
    refined: Option<&RefinedLink>,
) -> Result<(), StoreError> {
    for (key, link) in &current.links {
        let kept = next.links.get(key).is_some_and(|next| {
            (next.source == link.source
                && (link.boundary == Boundary::Undecided || next.boundary == link.boundary))
                || refined.is_some_and(|edit| &edit.before == link && &edit.after == next)
        });
        if !kept {
            return Err(StoreError::Rejected(format!(
                "boundary of {key} is decided"
            )));
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct UnsettledCache {
    ready: Option<(Fingerprint, u64, usize)>,
}

impl ChannelStore {
    pub(crate) fn unsettled_rotation(
        &self,
        cache: &mut UnsettledCache,
    ) -> Result<usize, StoreError> {
        let previous = cache.ready.take();
        let _publication = super::source_refresh::snapshot(&self.dir)?;
        let path = self.dir.join(BOUNDARY_FILE);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let metadata = stat::file(&file)?;
        if !metadata.is_file() {
            return Err(damage("rotation is not a regular file"));
        }
        let fingerprint = cfg!(unix)
            .then(|| Fingerprint::of(&metadata).ok())
            .flatten();
        let generation = self.spool_generation();
        let stable = |file: &File| -> Result<(), StoreError> {
            if let Some(before) = &fingerprint
                && Fingerprint::of(&stat::file(&file)?)?.ne(before)
            {
                return Err(io::Error::from(io::ErrorKind::WouldBlock).into());
            }
            Ok(())
        };
        if let (Some(stamp), Some((before, epoch, count))) = (&fingerprint, previous)
            && before == *stamp
            && epoch == generation
        {
            let mut probe = [0];
            if file.read(&mut probe)? != usize::from(stamp.len != 0) {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            stable(&file)?;
            cache.ready = Some((before, generation, count));
            return Ok(count);
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        stable(&file)?;
        let rotation: Rotation = serde_json::from_slice(&bytes)
            .map_err(|error| damage(format!("{}: {error}", path.display())))?;
        let count = rotation
            .successors
            .keys()
            .filter(|key| !self.is_retired_key(key))
            .count();
        cache.ready = fingerprint.map(|stamp| (stamp, generation, count));
        Ok(count)
    }

    pub fn binding_checkpoint(&self) -> Result<Option<u64>, StoreError> {
        let _publication = super::source_refresh::snapshot(&self.dir)?;
        Checkpoint::read(&self.dir, self.init.channel)
            .map(|read| read.map(|checkpoint| checkpoint.seq))
    }

    pub(crate) fn binding_snapshot(&self) -> Result<(Rotation, Option<u64>, bool), StoreError> {
        let _publication = super::source_refresh::snapshot(&self.dir)?;
        let checkpoint = Checkpoint::read(&self.dir, self.init.channel)?;
        Ok((
            self.rotation_unlocked()?,
            checkpoint.map(|p| p.seq),
            checkpoint.is_some_and(|p| p.atomic),
        ))
    }

    pub(super) fn rotation_unlocked(&self) -> Result<Rotation, StoreError> {
        Ok(durable::read_json(&self.dir.join(BOUNDARY_FILE))?.unwrap_or_default())
    }

    pub fn rotation(&self) -> Result<Rotation, StoreError> {
        let _publication = super::source_refresh::snapshot(&self.dir)?;
        self.rotation_unlocked()
    }

    pub fn write_rotation(&mut self, next: &Rotation) -> Result<(), StoreError> {
        self.mutate(|store| {
            let _publication = super::source_refresh::lock_for_publish(&store.dir)?;
            immutable_boundaries(&store.rotation_unlocked()?, next, None)?;
            replace_rotation(&store.dir, next)
        })
    }

    pub(crate) fn commit_binding(
        &mut self,
        next: &Rotation,
        seq: u64,
        cursor: Option<Cursor>,
        refined: Option<RefinedLink>,
    ) -> Result<(), StoreError> {
        self.mutate(|store| {
            let _publication = super::source_refresh::lock_for_publish(&store.dir)?;
            let current = store.rotation_unlocked()?;
            let previous = Checkpoint::read(&store.dir, store.init.channel)?;
            if let Some(previous) = previous {
                if seq < previous.seq
                    || !previous.atomic && seq > previous.seq
                    || seq == previous.seq
                        && (cursor.is_some()
                            || refined.is_some()
                            || previous.atomic && current != *next)
                {
                    return Err(StoreError::Rejected(
                        "binding checkpoint is no longer current".into(),
                    ));
                }
                if previous.atomic && seq == previous.seq {
                    return Ok(());
                }
            }
            if refined.as_ref().is_some_and(|edit| {
                current.link(&edit.before.source) != Some(&edit.before)
                    || next.link(&edit.after.source) != Some(&edit.after)
            }) {
                return Err(StoreError::Rejected("boundary refinement changed".into()));
            }
            immutable_boundaries(&current, next, refined.as_ref())?;
            let checkpoint = Checkpoint {
                channel: store.init.channel,
                seq,
                atomic: true,
            };
            if current == *next && cursor.is_none() {
                return checkpoint.write(&store.dir);
            }
            super::source_refresh::publish_binding(
                &store.dir,
                BindingPublication {
                    checkpoint,
                    rotation: next.clone(),
                    cursor: cursor.clone(),
                },
            )?;
            if let Some(cursor) = cursor {
                store.install_binding_cursor(cursor);
            }
            Ok(())
        })
    }

    fn lock_unresolved_ledger(&self, source: &SourceId) -> Result<durable::LockedFile, StoreError> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(self.dir.join(LEDGER_FILE))?;
        let mut file = durable::LockedFile::try_lock(file)?;
        if ledger::resolution(&mut file, source)?.is_some() {
            return Err(StoreError::Rejected(
                "boundary already resolved; reopen the writer".into(),
            ));
        }
        Ok(file)
    }

    pub(crate) fn plan_provisional_hot_link(
        &self,
        expected: &SourceLink,
        event: &BindingEvent,
    ) -> Result<Option<RefinedLink>, StoreError> {
        let BindingRecord::Bound {
            new: BindingTarget::Source(source),
            cause,
            parent_hint,
            ..
        } = &event.record
        else {
            return Ok(None);
        };
        let Some(candidate) = &expected.hot_candidate else {
            return Ok(None);
        };
        if !matches!(expected.boundary, Boundary::Pending { .. })
            || event.seq <= expected.seq
            || event.channel_id != self.init.channel
            || event.channel_id != candidate.channel
            || event.provider != ShadowProvider::Claude
            || event.tmux_session != candidate.pane
            || event.execution_nonce != candidate.nonce
            || *source != expected.source
            || candidate.parent == *source
            || candidate.pane.is_empty()
            || candidate.nonce.is_empty()
            || self.cursor(&candidate.parent).is_none()
        {
            return Ok(None);
        }
        let (parent, boundary) = match cause {
            BindingCause::Fork | BindingCause::Continuation | BindingCause::Compact => {
                (Some(candidate.parent.clone()), Boundary::Undecided)
            }
            BindingCause::Resume => {
                let parent = parent_hint
                    .clone()
                    .filter(|p| p != source && self.cursor(p).is_some());
                let boundary = if parent.is_some() {
                    Boundary::Undecided
                } else {
                    expected.boundary.clone()
                };
                (parent, boundary)
            }
            BindingCause::Clear | BindingCause::Startup => (None, Boundary::Owed { from: 0 }),
            _ => return Ok(None),
        };
        let ledger = self.lock_unresolved_ledger(source)?;
        if self.rotation()?.link(source) != Some(expected) {
            return Ok(None);
        }
        Ok(Some(RefinedLink {
            before: expected.clone(),
            after: SourceLink {
                boundary,
                parent,
                hot_candidate: None,
                seq: event.seq,
                committed_at: event.committed_at,
                ..expected.clone()
            },
            _ledger: ledger,
        }))
    }

    /// Only a source whose owed start is known may lose spool segments.
    pub(super) fn gc_allowed(&self, source: &SourceId) -> Result<bool, StoreError> {
        let rotation = self.rotation()?;
        let boundary = rotation.link(source).map(|link| &link.boundary);
        Ok(matches!(boundary, None | Some(Boundary::Owed { .. })))
    }

    /// Moves each pending boundary to the start its durable `BoundaryResolved` names.
    pub fn apply_resolved_boundaries(&mut self) -> Result<Vec<SourceId>, StoreError> {
        self.apply_resolved_boundaries_filtered(|_| true)
    }

    pub(crate) fn apply_resolved_boundaries_filtered(
        &mut self,
        mut selected: impl FnMut(&SourceId) -> bool,
    ) -> Result<Vec<SourceId>, StoreError> {
        self.mutate(|store| {
            let _publication = super::source_refresh::lock_for_publish(&store.dir)?;
            let mut rotation = store.rotation_unlocked()?;
            let mut applied = Vec::new();
            for link in rotation.links.values_mut() {
                if !selected(&link.source) {
                    continue;
                }
                let from = store.ledger.boundary_resolved(&link.source);
                if let (Boundary::Pending { .. }, Some(from)) = (&link.boundary, from) {
                    if let Some(evidence) = store.ledger.boundary_evidence(&link.source) {
                        if link.hot_candidate.as_ref() != Some(&evidence.candidate)
                            || link.seq != evidence.seq
                            || evidence.candidate.channel != store.init.channel
                            || evidence.candidate.parent == link.source
                            || from >= evidence.through
                        {
                            return Err(damage("automatic boundary evidence does not match link"));
                        }
                        if !selected(&evidence.candidate.parent) {
                            return Err(StoreError::Rejected(
                                "boundary parent is suspended".into(),
                            ));
                        }
                        link.parent = Some(evidence.candidate.parent.clone());
                    } else {
                        link.hot_candidate = None;
                    }
                    link.boundary = Boundary::Owed { from };
                    applied.push(link.source.clone());
                }
            }
            if !applied.is_empty() {
                replace_rotation(&store.dir, &rotation)?;
            }
            Ok(applied)
        })
    }

    /// Appends/fsyncs proof before applying parent and start together through the resolution path.
    pub(crate) fn resolve_automatic_boundary(
        &mut self,
        source: &SourceId,
        from: u64,
        evidence: BoundaryEvidence,
        parent_prefix: impl FnOnce(&super::spool::Cursor) -> Option<(u64, String)>,
    ) -> Result<bool, StoreError> {
        let _ledger = self.lock_unresolved_ledger(source)?;
        let rotation = self.rotation()?;
        let link = rotation
            .link(source)
            .ok_or_else(|| damage("missing pending link"))?;
        let snapshot = |source: &SourceId, through, hash: &str| {
            self.cursor(source)
                .is_some_and(|c| c.captured_through == through && c.prefix_hash == hash)
        };
        if !matches!(link.boundary, Boundary::Pending { .. })
            || link.seq != evidence.seq
            || link.hot_candidate.as_ref() != Some(&evidence.candidate)
            || evidence.candidate.channel != self.init.channel
            || evidence.candidate.parent == *source
            || from >= evidence.through
            || !snapshot(source, evidence.through, &evidence.prefix_hash)
            || self.ledger.boundary_resolved(source).is_some()
        {
            return Err(damage("stale automatic boundary proof"));
        }
        if !self
            .cursor(&evidence.candidate.parent)
            .and_then(parent_prefix)
            .is_some_and(|(through, hash)| {
                through == evidence.parent_through && hash == evidence.parent_hash
            })
        {
            return Ok(false);
        }
        self.append_ledger(LedgerEntry::BoundaryResolved {
            source: source.clone(),
            from,
            excluded_range: 0..from,
            operator: "claude_content_continuity".into(),
            at: Utc::now(),
            evidence: Some(Box::new(evidence)),
        })?;
        self.apply_resolved_boundaries()?;
        Ok(true)
    }

    /// Appends/fsyncs a start of 0 for a fresh Codex source's `Pending{[0]}` link bound at `seq`,
    /// then applies it through the resolution path.
    pub(crate) fn resolve_codex_fresh_boundary(
        &mut self,
        source: &SourceId,
        seq: u64,
    ) -> Result<(), StoreError> {
        let _ledger = self.lock_unresolved_ledger(source)?;
        let rotation = self.rotation()?;
        let link = rotation
            .link(source)
            .ok_or_else(|| damage("missing pending link"))?;
        if link.boundary
            != (Boundary::Pending {
                candidates: vec![0],
            })
            || link.seq != seq
            || link.parent.is_some()
            || link.hot_candidate.is_some()
            || self.ledger.boundary_resolved(source).is_some()
        {
            return Err(damage("stale Codex fresh boundary"));
        }
        self.append_ledger(LedgerEntry::BoundaryResolved {
            source: source.clone(),
            from: 0,
            excluded_range: 0..0,
            operator: "codex_fresh_launch".into(),
            at: Utc::now(),
            evidence: None,
        })?;
        self.apply_resolved_boundaries()?;
        Ok(())
    }
}

impl OStore {
    /// The channel's binding checkpoint read without opening the channel: nothing is swept or
    /// recovered, and a checkpoint naming another channel is damage.
    pub fn peek_binding_checkpoint(&self, channel: u64) -> Result<Option<u64>, StoreError> {
        let dir = self.channel_dir(channel);
        let Some(_publication) = super::source_refresh::snapshot(&dir)? else {
            return Ok(None);
        };
        Checkpoint::read(&dir, channel).map(|read| read.map(|checkpoint| checkpoint.seq))
    }

    /// The channel's rotation record read without opening the channel.
    pub fn peek_rotation(&self, channel: u64) -> Result<Rotation, StoreError> {
        let dir = self.channel_dir(channel);
        let Some(_publication) = super::source_refresh::snapshot(&dir)? else {
            return Ok(Rotation::default());
        };
        let read = durable::read_json(&dir.join(BOUNDARY_FILE))?;
        Ok(read.unwrap_or_default())
    }

    pub fn takeover_end(&self, channel: u64) -> Result<Option<TakeoverEnd>, StoreError> {
        durable::read_json(&self.channel_dir(channel).join(TAKEOVER_END_FILE))
    }

    /// The channel's cursors read without opening it, an init source without a file at its delivery
    /// start as opening recovers it; an unreadable cursor is an error, never an absent one.
    pub fn peek_cursors(&self, channel: u64) -> Result<Vec<super::spool::Cursor>, StoreError> {
        let dir = self.channel_dir(channel);
        let Some(_publication) = super::source_refresh::snapshot(&dir)? else {
            return Ok(Vec::new());
        };
        let mut cursors = Vec::new();
        let entries = match std::fs::read_dir(dir.join(super::CURSOR_DIR)) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        for entry in entries.into_iter().flatten() {
            let entry = entry?.path();
            if entry.extension().is_some_and(|ext| ext == "json") {
                cursors.extend(durable::read_json::<super::spool::Cursor>(&entry)?);
            }
        }
        let init = self.read_init(channel)?;
        for source in init.map_or_else(Vec::new, |init| init.sources) {
            let key = source_key(&source.source_id);
            let stored = |cursor: &super::spool::Cursor| source_key(&cursor.source) == key;
            if !cursors.iter().any(stored) {
                cursors.push(super::spool::Cursor {
                    source: source.source_id,
                    captured_through: source.delivery_start,
                    prefix_hash: source.prefix_hash,
                    retired: false,
                    transition_cleanup: None,
                });
            }
        }
        Ok(cursors)
    }
}

#[cfg(test)]
#[path = "rotation_tests.rs"]
mod tests;
