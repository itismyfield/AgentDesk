use crate::services::tui_o::shadow::{UnitKey, capture::stat};
use std::io::{Seek, SeekFrom};
use std::ops::Range;

use super::*;
use crate::services::tui_o::store::ledger::settlement::{
    MAX_HOLES, ReplayHole, ReplayScope, SegmentManifest, SettledCoord, SettledReplayProof,
};

#[derive(Serialize, Deserialize)]
pub(super) struct BodyCopy {
    from_inode: u64,
    copied_inode: u64,
}

impl SegmentHeader {
    pub(super) fn body_inode(&self, inode: u64) -> u64 {
        self.body_copy
            .as_ref()
            .filter(|copy| copy.copied_inode == inode)
            .map_or(inode, |copy| copy.from_inode)
    }
}

pub(in crate::services::tui_o::store) fn rekey_segment_header(
    header: &[u8],
    old: &SourceId,
    new: &SourceId,
    input: &File,
    output: &File,
) -> Result<Vec<u8>, StoreError> {
    let mut value: serde_json::Value = serde_json::from_slice(header)?;
    let header: SegmentHeader = serde_json::from_value(value.clone())?;
    if header.source_id != *old {
        return Err(damage(
            "source refresh segment belongs to a different source",
        ));
    }
    let before = file_identity(&stat::file(input)?).1;
    let after = file_identity(&stat::file(output)?).1;
    value["source_id"] = serde_json::to_value(new)?;
    value["body_copy"] = serde_json::to_value(BodyCopy {
        from_inode: header.body_inode(before),
        copied_inode: after,
    })?;
    Ok(serde_json::to_vec(&value)?)
}

#[derive(Deserialize)]
pub(super) struct StoredCursor {
    #[serde(flatten)]
    pub(super) cursor: Cursor,
    #[serde(default)]
    pub(super) settled_replay: Option<SettledReplayProof>,
    #[serde(default)]
    pub(super) replay_ends: Vec<String>,
    #[serde(default)]
    pub(super) spool_tip: Option<SpoolTip>,
}

#[derive(Serialize)]
pub(in crate::services::tui_o::store) struct CursorDocument<'a> {
    #[serde(flatten)]
    pub(super) cursor: &'a Cursor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) settled_replay: Option<&'a SettledReplayProof>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    pub(super) replay_ends: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) spool_tip: Option<&'a SpoolTip>,
}

pub(super) fn write_cursor(
    dir: &Path,
    key: &str,
    cursor: &Cursor,
    replay: Option<(&SettledReplayProof, &[String])>,
    spool_tip: Option<&SpoolTip>,
) -> Result<(), StoreError> {
    let path = dir.join(CURSOR_DIR).join(format!("{key}.json"));
    durable::replace_json(
        &path,
        &CursorDocument {
            cursor,
            settled_replay: replay.map(|(proof, _)| proof),
            replay_ends: replay.map_or(&[], |(_, ends)| ends),
            spool_tip,
        },
    )
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct SpoolTip {
    #[serde(flatten)]
    pub(super) manifest: SegmentManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) base: Option<(u64, u64, std::time::SystemTime)>,
}

impl SpoolTip {
    pub(super) fn anchor(old: &SegmentManifest) -> (u64, u64, std::time::SystemTime) {
        (old.end, old.body_len, old.modified)
    }

    pub(super) fn proves_extension(&self, old: &SegmentManifest) -> bool {
        self.base == Some(Self::anchor(old)) && self.manifest.extends(old)
    }
}

pub(super) fn eligible(cursor: &Cursor, proof: &SettledReplayProof) -> bool {
    proof.identity_version == IDENTITY_VERSION
        && proof.captured_through <= cursor.captured_through
        && (proof.captured_through != cursor.captured_through
            || proof.prefix_hash == cursor.prefix_hash)
        && proof.previous_through.is_none()
        && proof.open_holes.len() <= MAX_HOLES
        && proof.segment_manifests.last().map(|seg| seg.end) == Some(proof.captured_through)
        && proof
            .segment_manifests
            .iter()
            .all(|seg| seg.start <= seg.end)
        && proof
            .segment_manifests
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start && pair[0].end == pair[1].start)
        && proof.open_holes.iter().all(|hole| {
            hole.source_range.start < hole.source_range.end
                && hole.source_range.end <= proof.captured_through
        })
        && proof
            .open_holes
            .windows(2)
            .all(|pair| pair[0].source_range.end <= pair[1].source_range.start)
}

pub(super) fn selected<'a>(
    cursor: &Cursor,
    saved: Option<&'a SettledReplayProof>,
    logged: Option<&'a SettledReplayProof>,
) -> Option<&'a SettledReplayProof> {
    saved
        .into_iter()
        .chain(logged)
        .filter(|proof| eligible(cursor, proof))
        .max_by_key(|p| (p.captured_through, std::cmp::Reverse(p.open_holes.len())))
}

pub(super) fn governing_proofs<'a>(
    cursor: &Cursor,
    saved: Option<&'a SettledReplayProof>,
    logged: Option<&'a SettledReplayProof>,
) -> impl Iterator<Item = &'a SettledReplayProof> + use<'a> {
    let primary = selected(cursor, saved, logged);
    let competing = saved.into_iter().chain(logged).find(|other| {
        eligible(cursor, other) && primary.is_some_and(|proof| proof.conflicts_with(other))
    });
    primary.into_iter().chain(competing)
}

#[derive(Clone, Copy)]
pub(in crate::services::tui_o) struct ReplayContext<'a> {
    pub scope: ReplayScope,
    pub ends: &'a [String],
}

impl From<ReplayScope> for ReplayContext<'_> {
    fn from(scope: ReplayScope) -> Self {
        Self { scope, ends: &[] }
    }
}

#[derive(Clone, Copy)]
pub(in crate::services::tui_o) enum ReplayPass {
    Full,
    Proof { skipped_suffix: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::services::tui_o) enum ReplayDecision {
    Proof,
    MissingProof,
    LedgerBlocked,
    IncompatibleProof,
    DependentTail,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::services::tui_o) enum BackfillDecision {
    Saved,
    LedgerBlocked,
    MissingSource,
    CurrentProof,
    NotCertifiable,
}

impl SettledReplayProof {
    pub(super) fn conflicts_with(&self, other: &Self) -> bool {
        self.scope() != other.scope()
            || (self.captured_through == other.captured_through
                && (self.segment_manifests != other.segment_manifests
                    || self.prefix_hash != other.prefix_hash))
    }

    pub(super) fn manifest(&self, start: u64) -> Option<&SegmentManifest> {
        let at = self
            .segment_manifests
            .binary_search_by_key(&start, |seg| seg.start)
            .ok()?;
        self.segment_manifests.get(at)
    }

    pub(super) fn probe_segment(
        &self,
        source: &SourceId,
        start: u64,
        path: &Path,
    ) -> Result<Option<SegmentScan>, StoreError> {
        let Some(proof) = self.manifest(start) else {
            return Ok(None);
        };
        proof.probe_segment(source, path)
    }
}

impl SegmentManifest {
    pub(super) fn extends(&self, older: &Self) -> bool {
        self.start == older.start
            && self.body_inode == older.body_inode
            && self.identity_version == older.identity_version
            && self.end > older.end
            && self.body_len > older.body_len
    }

    pub(super) fn probe_segment(
        &self,
        source: &SourceId,
        path: &Path,
    ) -> Result<Option<SegmentScan>, StoreError> {
        let mut file = BufReader::new(File::open(path)?);
        let (header, body_offset) = read_header(path, &mut file)?;
        let metadata = stat::file(file.get_ref())?;
        let file_inode = file_identity(&metadata).1;
        Ok((header.source_id == *source
            && header.start_offset == self.start
            && header.identity_version == self.identity_version
            && header.body_inode(file_inode) == self.body_inode
            && metadata.len().checked_sub(body_offset) == Some(self.body_len)
            && metadata.modified()? == self.modified)
            .then_some(SegmentScan {
                header,
                end: self.end,
                committed_len: metadata.len(),
                body_offset,
                file_inode,
                torn: false,
            }))
    }
}

impl Segment {
    pub(super) fn manifest(&self) -> Result<SegmentManifest, StoreError> {
        let metadata = stat::path(&self.path)?;
        let body_len = self.bytes - self.body_offset;
        if self.bytes != metadata.len() || file_identity(&metadata).1 != self.file_inode {
            return Err(damage("spool segment changed before settlement"));
        }
        Ok(SegmentManifest {
            start: self.start,
            end: self.end,
            body_len,
            body_inode: self.body_inode,
            identity_version: self.identity_version,
            modified: metadata.modified()?,
        })
    }

    fn locate(&self, range: &Range<u64>) -> Result<Option<(ReplayHole, SpoolFrame)>, StoreError> {
        let mut reader = BufReader::new(File::open(&self.path)?);
        let (mut low, mut high) = (self.body_offset, self.bytes);
        let mut line = Vec::new();
        while low < high {
            let mid = low + (high - low) / 2;
            let start = if mid == low {
                reader.seek(SeekFrom::Start(low))?
            } else {
                reader.seek(SeekFrom::Start(mid - 1))?;
                reader.skip_until(b'\n')?;
                let next = reader.stream_position()?;
                if next >= high {
                    high = mid;
                    continue;
                }
                next
            };
            line.clear();
            let byte_len = reader.read_until(b'\n', &mut line)? as u64;
            let frame = decode_line(&mut line)?;
            match frame.start().cmp(&range.start) {
                std::cmp::Ordering::Less => low = start + byte_len,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => {
                    let hole = ReplayHole {
                        seg_start: self.start,
                        file_pos: start - self.body_offset,
                        byte_len,
                        source_range: range.clone(),
                    };
                    return Ok((frame.end() == range.end).then_some((hole, frame)));
                }
            }
        }
        Ok(None)
    }

    fn replay_tail(
        &self,
        proof: &SettledReplayProof,
        visit: impl FnMut(SpoolFrame),
    ) -> Result<(), StoreError> {
        if self.end <= proof.captured_through {
            return Ok(());
        }
        if self.start >= proof.captured_through {
            return scan_segment(&self.path, visit).map(|_| ());
        }
        let prior = proof
            .manifest(self.start)
            .filter(|old| old.end == proof.captured_through)
            .ok_or_else(|| damage("spool replay tail lacks a prefix boundary"))?;
        let offset = self
            .body_offset
            .checked_add(prior.body_len)
            .filter(|offset| *offset < self.bytes)
            .ok_or_else(|| damage("spool replay tail starts outside segment"))?;
        let mut reader = BufReader::new(File::open(&self.path)?);
        reader.seek(SeekFrom::Start(offset - 1))?;
        let mut last = [0];
        reader.read_exact(&mut last)?;
        if last[0] != b'\n' {
            return Err(damage("spool replay tail starts inside a frame"));
        }
        let (end, bytes, torn) = scan_frames(
            &self.path,
            &mut reader.take(self.bytes - offset),
            (prior.end, offset),
            visit,
        )?;
        if torn || bytes != self.bytes || end != self.end {
            return Err(damage(
                "spool replay tail does not reach the cursor boundary",
            ));
        }
        Ok(())
    }

    fn replay_hole(
        &self,
        reader: &mut BufReader<File>,
        hole: &ReplayHole,
    ) -> Result<SpoolFrame, StoreError> {
        let position = self
            .body_offset
            .checked_add(hole.file_pos)
            .filter(|pos| *pos < self.bytes);
        let position = position.ok_or_else(|| damage("spool hole starts outside segment"))?;
        if hole.byte_len == 0 || hole.byte_len > self.bytes - position {
            return Err(damage("spool hole ends outside segment"));
        }
        if position != self.body_offset {
            reader.seek(SeekFrom::Start(position - 1))?;
            let mut boundary = [0];
            reader.read_exact(&mut boundary)?;
            if boundary[0] != b'\n' {
                return Err(damage("spool hole starts inside a frame"));
            }
        } else {
            reader.seek(SeekFrom::Start(position))?;
        }
        let mut line = Vec::new();
        std::io::Read::take(reader, hole.byte_len).read_to_end(&mut line)?;
        let frame = decode_line(&mut line)?;
        if frame.start() != hole.source_range.start || frame.end() != hole.source_range.end {
            return Err(damage("spool hole has a different source range"));
        }
        Ok(frame)
    }
}

fn decode_line(line: &mut Vec<u8>) -> Result<SpoolFrame, StoreError> {
    if line.pop() != Some(b'\n') || line.contains(&b'\n') {
        return Err(damage("unfinished spool frame"));
    }
    SpoolFrame::decode(line).ok_or_else(|| damage("invalid spool frame"))
}

impl SourceSpool {
    pub(super) fn replay_proof<'a>(
        &'a self,
        ledger: &'a LedgerState,
    ) -> Option<&'a SettledReplayProof> {
        selected(
            &self.cursor,
            self.settled_replay.as_ref(),
            ledger.settled_replay(&self.cursor.source),
        )
    }

    pub(super) fn replay_proof_for_scope<'a>(
        &'a self,
        ledger: &'a LedgerState,
        scope: ReplayScope,
    ) -> Result<Option<&'a SettledReplayProof>, StoreError> {
        self.proof_for_scope(ledger.settled_replay(&self.cursor.source), scope.into())
    }

    fn proof_for_scope<'a>(
        &'a self,
        logged: Option<&'a SettledReplayProof>,
        context: ReplayContext<'_>,
    ) -> Result<Option<&'a SettledReplayProof>, StoreError> {
        let scope = context.scope;
        let scoped = |p: &&SettledReplayProof| p.scope() == scope;
        let saved = self
            .settled_replay
            .as_ref()
            .filter(scoped)
            .filter(|_| self.replay_ends == context.ends);
        let logged = logged.filter(scoped).filter(|_| context.ends.is_empty());
        let first = selected(&self.cursor, saved, logged);
        if let Some(proof) = first
            && self.usable(proof, scope)?
        {
            return Ok(Some(proof));
        }
        let second = selected(
            &self.cursor,
            saved.filter(|p| !first.is_some_and(|f| std::ptr::eq(*p, f))),
            logged.filter(|p| !first.is_some_and(|f| std::ptr::eq(*p, f))),
        );
        match second {
            Some(proof) if self.usable(proof, scope)? => Ok(Some(proof)),
            _ => Ok(None),
        }
    }

    fn segment_for(&self, range: &Range<u64>) -> Option<&Segment> {
        let at = self
            .segments
            .partition_point(|segment| segment.start <= range.start)
            .checked_sub(1)?;
        let segment = &self.segments[at];
        (range.start < range.end && range.end <= segment.end).then_some(segment)
    }

    pub(super) fn save_replay(
        &mut self,
        dir: &Path,
        key: &str,
        proof: SettledReplayProof,
    ) -> Result<(), StoreError> {
        self.save_replay_with_ends(dir, key, proof, &[])
    }

    fn save_replay_with_ends(
        &mut self,
        dir: &Path,
        key: &str,
        proof: SettledReplayProof,
        ends: &[String],
    ) -> Result<(), StoreError> {
        write_cursor(
            dir,
            key,
            &self.cursor,
            Some((&proof, ends)),
            self.spool_tip.as_ref(),
        )?;
        self.settled_replay = Some(proof);
        self.replay_ends = ends.to_vec();
        Ok(())
    }

    pub(super) fn certify<'a>(
        &self,
        context: impl Into<ReplayContext<'a>>,
        holes: &[Range<u64>],
        previous: Option<&SettledReplayProof>,
    ) -> Result<Option<SettledReplayProof>, StoreError> {
        if self.segments.is_empty() {
            return Ok(None);
        }
        let mut holes = holes.to_vec();
        holes.sort_unstable_by_key(|range| (range.start, range.end));
        holes.dedup();
        if holes.len() > MAX_HOLES || holes.windows(2).any(|pair| pair[0].end > pair[1].start) {
            return Ok(None);
        }
        let context = context.into();
        let scope = context.scope;
        let (bind_seq, owed_from, projection) = scope;
        let candidate = if previous.is_none() {
            self.proof_for_scope(None, context)?
        } else {
            selected(
                &self.cursor,
                self.settled_replay
                    .as_ref()
                    .filter(|p| p.scope() == scope && self.replay_ends == context.ends),
                previous.filter(|p| p.scope() == scope),
            )
        };
        if let Some(proof) = candidate
            && proof.captured_through == self.cursor.captured_through
            && proof.open_holes.iter().map(|h| &h.source_range).eq(&holes)
            && self
                .spool_tip
                .as_ref()
                .is_some_and(|tip| proof.manifest(tip.manifest.start) == Some(&tip.manifest))
        {
            return Ok(None);
        }
        let mut open_holes = Vec::new();
        for range in holes {
            let Some(seg) = self.segment_for(&range) else {
                return Ok(None);
            };
            let Some((hole, SpoolFrame::Record(_))) = seg.locate(&range)? else {
                return Ok(None);
            };
            open_holes.push(hole);
        }
        let previous = previous.filter(|p| {
            p.scope() == (bind_seq, owed_from, projection)
                && p.identity_version == IDENTITY_VERSION
                && (p.captured_through < self.cursor.captured_through
                    || (p.captured_through == self.cursor.captured_through
                        && p.prefix_hash == self.cursor.prefix_hash))
        });
        let first = match previous {
            Some(p) if p.captured_through == self.cursor.captured_through => self.segments.len(),
            Some(p) => p.segment_manifests.last().map_or(0, |last| {
                self.segments.partition_point(|seg| seg.start < last.start)
            }),
            None => 0,
        };
        let segment_manifests = self.segments[first..]
            .iter()
            .map(Segment::manifest)
            .collect::<Result<Vec<_>, _>>()?;
        if segment_manifests.last().is_some_and(|stamp| {
            self.spool_tip
                .as_ref()
                .is_none_or(|tip| &tip.manifest != stamp)
        }) {
            return Ok(None);
        }
        Ok(Some(SettledReplayProof {
            captured_through: self.cursor.captured_through,
            prefix_hash: self.cursor.prefix_hash.clone(),
            bind_seq,
            owed_from,
            projection,
            identity_version: IDENTITY_VERSION,
            captured_any: true,
            previous_through: previous.map(|p| p.captured_through),
            segment_manifests,
            open_holes,
        }))
    }

    pub(super) fn usable(
        &self,
        proof: &SettledReplayProof,
        scope: ReplayScope,
    ) -> Result<bool, StoreError> {
        if scope != proof.scope() {
            return Ok(false);
        }
        for segment in self
            .segments
            .iter()
            .take_while(|seg| seg.start < proof.captured_through)
        {
            let stamp = segment.manifest()?;
            let Some(older) = proof.manifest(segment.start) else {
                return Ok(false);
            };
            if *older != stamp
                && !self.spool_tip.as_ref().is_some_and(|tip| {
                    tip.manifest == stamp
                        && tip.manifest.end == self.cursor.captured_through
                        && tip.proves_extension(older)
                })
            {
                return Ok(false);
            }
        }
        Ok(proof.open_holes.iter().all(|hole| {
            self.segment_for(&hole.source_range)
                .is_some_and(|seg| seg.start == hole.seg_start)
        }))
    }
}

impl ChannelStore {
    pub(in crate::services::tui_o) fn has_partial_spool(&self, source: &SourceId) -> bool {
        self.ledger.gc_through(source).is_some_and(|from| from != 0)
            || self
                .init
                .sources
                .iter()
                .any(|init| init.source_id == *source && init.delivery_start > 0)
    }

    pub(in crate::services::tui_o) fn settled_retired_capture(
        &self,
        source: &SourceId,
        scope: ReplayScope,
    ) -> Option<bool> {
        let spool = self.sources.get(&source_key(source))?;
        if !spool.cursor.retired
            || self.ledger.violation().is_some()
            || self.ledger.unresolved().is_some()
        {
            return None;
        }
        let proof = spool.replay_proof_for_scope(&self.ledger, scope).ok()??;
        (proof.captured_through == spool.cursor.captured_through && proof.open_holes.is_empty())
            .then_some(proof.captured_any)
    }

    pub(in crate::services::tui_o) fn backfill_replay<'a>(
        &mut self,
        source: &SourceId,
        context: impl Into<ReplayContext<'a>>,
        holes: &[Range<u64>],
        full_replay: bool,
    ) -> Result<BackfillDecision, StoreError> {
        self.mutate(|store| {
            if store.ledger.violation().is_some() || store.ledger.unresolved().is_some() {
                return Ok(BackfillDecision::LedgerBlocked);
            }
            let key = source_key(source);
            let Some(spool) = store.sources.get_mut(&key) else {
                return Ok(BackfillDecision::MissingSource);
            };
            let context = context.into();
            let current = spool.proof_for_scope(store.ledger.settled_replay(source), context)?;
            let can_advance = full_replay || !context.ends.is_empty();
            if current.is_some_and(|proof| {
                !(spool.cursor.retired && holes.is_empty())
                    && !(can_advance && proof.captured_through < spool.cursor.captured_through)
            }) {
                return Ok(BackfillDecision::CurrentProof);
            }
            let current = current.is_some_and(|proof| {
                proof.captured_through == spool.cursor.captured_through
                    && proof
                        .open_holes
                        .iter()
                        .map(|hole| &hole.source_range)
                        .eq(holes)
            });
            if let Some(proof) = spool.certify(context, holes, None)? {
                spool.save_replay_with_ends(&store.dir, &key, proof, context.ends)?;
                return Ok(BackfillDecision::Saved);
            }
            Ok(if current {
                BackfillDecision::CurrentProof
            } else {
                BackfillDecision::NotCertifiable
            })
        })
    }

    pub(in crate::services::tui_o) fn certify_settlement(
        &mut self,
        coord: &mut SettledCoord,
        scope: ReplayScope,
        holes: &[Range<u64>],
    ) -> Result<(), StoreError> {
        self.mutate(|store| {
            if store.ledger.violation().is_none()
                && store.ledger.unresolved().is_none()
                && store.ledger.input_notices().unresolved.is_empty()
                && let Some(spool) = store.sources.get(&source_key(&coord.source))
                && spool.segment_for(&coord.range).is_some()
            {
                let logged = store.ledger.settled_replay(&coord.source);
                coord.replay = spool.certify(scope, holes, logged)?.map(Box::new);
            }
            Ok(())
        })
    }

    pub(in crate::services::tui_o) fn for_each_replay_frame<'a>(
        &mut self,
        source: &SourceId,
        context: impl Into<ReplayContext<'a>>,
        mut allow_tail: impl FnMut(&SpoolFrame, u32, &dyn Fn(&UnitKey) -> bool) -> bool,
        mut visit: impl FnMut(SpoolFrame, u32, &LedgerState, ReplayPass),
    ) -> Result<(bool, ReplayDecision), StoreError> {
        let (replay, decision) = self.mutate(|store| {
            let spool = store
                .sources
                .get(&source_key(source))
                .ok_or_else(|| rejected("source not attached"))?;
            if store.ledger.violation().is_some() || store.ledger.unresolved().is_some() {
                return Ok((None, ReplayDecision::LedgerBlocked));
            }
            let context = context.into();
            let Some(proof) =
                spool.proof_for_scope(store.ledger.settled_replay(source), context)?
            else {
                return Ok((
                    None,
                    if spool.settled_replay.is_some()
                        || store.ledger.settled_replay(source).is_some()
                    {
                        ReplayDecision::IncompatibleProof
                    } else {
                        ReplayDecision::MissingProof
                    },
                ));
            };
            let in_prefix = |key: &_| store.ledger.in_replay_prefix(source, proof, key);
            for segment in spool
                .segments
                .iter()
                .filter(|segment| segment.end > proof.captured_through)
            {
                let mut independent = true;
                segment.replay_tail(proof, |frame| {
                    if independent && frame.end() <= spool.cursor.captured_through {
                        independent = allow_tail(&frame, segment.identity_version, &in_prefix);
                    }
                })?;
                if !independent {
                    return Ok((None, ReplayDecision::DependentTail));
                }
            }
            let mut holes = proof.open_holes.iter().peekable();
            for segment in &spool.segments {
                if segment.start < proof.captured_through {
                    if holes
                        .peek()
                        .is_some_and(|hole| hole.seg_start == segment.start)
                    {
                        let mut reader = BufReader::new(File::open(&segment.path)?);
                        while let Some(hole) = holes.next_if(|hole| hole.seg_start == segment.start)
                        {
                            let frame = segment.replay_hole(&mut reader, hole)?;
                            let skipped_suffix = holes.peek().is_none()
                                && (hole.source_range.end < proof.captured_through
                                    || !context.ends.is_empty());
                            visit(
                                frame,
                                segment.identity_version,
                                &store.ledger,
                                ReplayPass::Proof { skipped_suffix },
                            );
                        }
                    }
                }
                segment.replay_tail(proof, |frame| {
                    if frame.end() <= spool.cursor.captured_through {
                        visit(
                            frame,
                            segment.identity_version,
                            &store.ledger,
                            ReplayPass::Proof {
                                skipped_suffix: false,
                            },
                        );
                    }
                })?;
            }
            Ok((Some(proof.captured_any), ReplayDecision::Proof))
        })?;
        match replay {
            Some(captured_any) => Ok((captured_any, decision)),
            None => self
                .for_each_frame_with_ledger(source, |frame, version, ledger| {
                    visit(frame, version, ledger, ReplayPass::Full)
                })
                .map(|()| (false, decision)),
        }
    }
}
