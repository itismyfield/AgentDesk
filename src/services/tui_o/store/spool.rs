//! Raw spool and capture cursors. Frames are fsynced before the cursor moves, so a restart
//! re-derives from the spool; recovery proves the segments cover every retained byte.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::ledger::{LedgerEntry, LedgerState};
use super::{
    CURSOR_DIR, ChannelStore, HaltReason, InitSource, Initialized, SPOOL_DIR, StoreError, damage,
    durable,
};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::tui_o::shadow::capture::{FileMatch, file_identity, file_match, stat};
use crate::services::tui_o::shadow::{
    CaptureBatch, CapturedRecord, IDENTITY_VERSION, SourceId, THINKING_LABEL_VERSION,
};
use tokio::time::Instant;

/// A segment takes no more appends past this size; GC removes whole segments.
pub const SEGMENT_MAX_BYTES: u64 = 64 << 20;
/// Per-channel spool ceiling; reaching it pauses the source instead of dropping records.
pub const SPOOL_CAP_BYTES: u64 = 1 << 30;
const MIN_READABLE_IDENTITY_VERSION: u32 = 2;
const READABLE_IDENTITY_VERSION_COUNT: usize =
    (IDENTITY_VERSION - MIN_READABLE_IDENTITY_VERSION + 1) as usize;
/// Replay keeps each segment's body-selection version; new appends roll forward to current rules.
pub const READABLE_IDENTITY_VERSIONS: [u32; READABLE_IDENTITY_VERSION_COUNT] = {
    let mut versions = [0; READABLE_IDENTITY_VERSION_COUNT];
    let mut index = 0;
    while index < versions.len() {
        versions[index] = MIN_READABLE_IDENTITY_VERSION + index as u32;
        index += 1;
    }
    versions
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub source: SourceId,
    pub captured_through: u64,
    /// Hex sha256 of source bytes `0..captured_through`.
    pub prefix_hash: String,
    pub retired: bool,
    /// Absent unless an operator's transition cleanup retired the source; never written as null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition_cleanup: Option<TransitionCleanup>,
}

impl From<&InitSource> for Cursor {
    fn from(source: &InitSource) -> Self {
        Self {
            source: source.source_id.clone(),
            captured_through: source.delivery_start,
            prefix_hash: source.prefix_hash.clone(),
            retired: false,
            transition_cleanup: None,
        }
    }
}

mod collection;
mod replay;
mod retention;
pub(super) use replay::rekey_segment_header;
use replay::{BodyCopy, CursorDocument, SpoolTip, StoredCursor};
pub use retention::{
    ExecutionEnd, RetentionBasisV1, RetentionClaimV1, RetentionEvidenceV1, TransitionCleanup,
    VerifiedEnd,
};

/// A spooled span: a complete record, or bytes capture consumed without one (a torn first line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpoolFrame {
    Record(CapturedRecord),
    Skipped { start: u64, end: u64 },
}

impl SpoolFrame {
    pub fn start(&self) -> u64 {
        match self {
            Self::Record(record) => record.start,
            Self::Skipped { start, .. } => *start,
        }
    }

    pub fn end(&self) -> u64 {
        match self {
            Self::Record(record) => record.end,
            Self::Skipped { end, .. } => *end,
        }
    }

    fn misplaced_skip(&self, origin: u64) -> bool {
        matches!(self, Self::Skipped { start, .. } if *start != origin || origin == 0)
    }

    /// One line: `r <start> <end> <raw>` or `s <start> <end>`; raw lines never hold a newline.
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Record(record) => {
                out.extend_from_slice(format!("r {} {} ", record.start, record.end).as_bytes());
                out.extend_from_slice(&record.line);
            }
            Self::Skipped { start, end } => {
                out.extend_from_slice(format!("s {start} {end}").as_bytes())
            }
        }
        out.push(b'\n');
    }

    fn decode(line: &[u8]) -> Option<Self> {
        let mut parts = line.splitn(4, |byte| *byte == b' ');
        let kind = parts.next()?;
        let number = |part: Option<&[u8]>| std::str::from_utf8(part?).ok()?.parse::<u64>().ok();
        let (start, end) = (number(parts.next())?, number(parts.next())?);
        match (kind, parts.next()) {
            (b"r", Some(raw)) if end.checked_sub(start)? == raw.len() as u64 + 1 => {
                let line = raw.to_vec();
                Some(Self::Record(CapturedRecord { start, end, line }))
            }
            (b"s", None) if end > start => Some(Self::Skipped { start, end }),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SegmentHeader {
    source_id: SourceId,
    start_offset: u64,
    identity_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_copy: Option<BodyCopy>,
}

impl SegmentHeader {
    fn continues(&self, source: &SourceId, start: u64, newest_version: u32) -> bool {
        self.start_offset == start
            && self.source_id == *source
            && READABLE_IDENTITY_VERSIONS.contains(&self.identity_version)
            && self.identity_version >= newest_version
    }
}

#[derive(Clone, Debug)]
struct Segment {
    path: PathBuf,
    start: u64,
    end: u64,
    bytes: u64,
    body_offset: u64,
    body_inode: u64,
    file_inode: u64,
    identity_version: u32,
}

/// One source's cursor and retained segments; `origin` is where its spool began.
#[derive(Clone, Debug)]
pub(super) struct SourceSpool {
    cursor: Cursor,
    settled_replay: Option<super::ledger::settlement::SettledReplayProof>,
    spool_tip: Option<SpoolTip>,
    segments: Vec<Segment>,
    origin: u64,
}

impl SourceSpool {
    pub(super) fn cursor_document<'a>(&'a self, cursor: &'a Cursor) -> CursorDocument<'a> {
        CursorDocument {
            cursor,
            settled_replay: self.settled_replay.as_ref(),
            spool_tip: self.spool_tip.as_ref(),
        }
    }

    pub(super) fn segment_starts(&self) -> impl Iterator<Item = u64> + '_ {
        self.segments.iter().map(|segment| segment.start)
    }

    fn end(&self) -> u64 {
        self.segments
            .last()
            .map_or(self.cursor.captured_through, |segment| segment.end)
    }
}

/// File-name key; dev/ino keep distinct files apart even if a lossy path collides.
#[cfg_attr(test, tracing::instrument(level = "trace", skip_all))]
pub fn source_key(source: &SourceId) -> String {
    hex::encode(&Sha256::digest(source_key_input(source).as_bytes())[..16])
}

pub(crate) fn source_key_input(source: &SourceId) -> String {
    let SourceId {
        session_id,
        path,
        dev,
        ino,
    } = source;
    format!("{session_id}\0{}\0{dev}\0{ino}", path.to_string_lossy())
}

fn gap(detail: String) -> StoreError {
    StoreError::halt(HaltReason::SpoolGap, detail)
}

fn rejected(detail: &str) -> StoreError {
    StoreError::Rejected(detail.to_string())
}

impl Cursor {
    pub(crate) fn initial(source: SourceId) -> Self {
        Self {
            source,
            captured_through: 0,
            prefix_hash: hex::encode(Sha256::digest(b"")),
            retired: false,
            transition_cleanup: None,
        }
    }
}

pub(super) fn write_binding_cursor(
    dir: &Path,
    key: &str,
    cursor: &Cursor,
) -> Result<(), StoreError> {
    let saved: Option<StoredCursor> =
        durable::read_json(&dir.join(CURSOR_DIR).join(format!("{key}.json")))?;
    let saved = saved.filter(|old| {
        old.cursor.source == cursor.source
            && old.cursor.captured_through == cursor.captured_through
            && old.cursor.prefix_hash == cursor.prefix_hash
    });
    write_cursor(
        dir,
        key,
        cursor,
        saved.as_ref().and_then(|old| old.settled_replay.as_ref()),
        saved.as_ref().and_then(|old| old.spool_tip.as_ref()),
    )
}

fn write_cursor(
    dir: &Path,
    key: &str,
    cursor: &Cursor,
    settled_replay: Option<&super::ledger::settlement::SettledReplayProof>,
    spool_tip: Option<&SpoolTip>,
) -> Result<(), StoreError> {
    let path = dir.join(CURSOR_DIR).join(format!("{key}.json"));
    Ok(durable::replace(
        &path,
        &serde_json::to_vec(&CursorDocument {
            cursor,
            settled_replay,
            spool_tip,
        })?,
    )?)
}

fn listed(dir: &Path, suffix: &str) -> io::Result<Vec<(String, PathBuf)>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        if let Some(stem) = name.and_then(|name| name.strip_suffix(suffix)) {
            names.push((stem.to_string(), path.clone()));
        }
    }
    Ok(names)
}

/// Segment versions only increase. The oldest retained segment intersecting the turn decides.
pub(super) fn turn_version(
    dir: &Path,
    cursor: &Cursor,
    (start, end): (u64, u64),
    unspooled_version: Option<u32>,
    deadline: Instant,
) -> Option<u32> {
    let end = end.min(cursor.captured_through);
    if start >= end {
        return unspooled_version;
    }
    let prefix = format!("{}-", source_key(&cursor.source));
    let mut segments = Vec::<(u64, PathBuf)>::new();
    for entry in fs::read_dir(dir.join(SPOOL_DIR)).ok()? {
        if Instant::now() >= deadline {
            return None;
        }
        let entry = entry.ok()?;
        let name = entry.file_name();
        if let Some(offset) = name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix)?.strip_suffix(".seg"))
        {
            let offset = offset.parse().ok()?;
            if offset < end {
                segments.push((offset, entry.path()));
            }
        }
    }
    segments.sort_unstable_by_key(|(offset, _)| *offset);
    let first = segments
        .partition_point(|(offset, _)| *offset <= start)
        .saturating_sub(1);
    let Some((offset, path)) = segments.get(first) else {
        return unspooled_version;
    };
    let mut header = Vec::new();
    BufReader::new(File::open(path).ok()?)
        .take(64 * 1024)
        .read_until(b'\n', &mut header)
        .ok()?;
    let header: SegmentHeader = serde_json::from_slice(&header).ok()?;
    if header.start_offset != *offset
        || header.source_id != cursor.source
        || !READABLE_IDENTITY_VERSIONS.contains(&header.identity_version)
        || Instant::now() >= deadline
    {
        return None;
    }
    Some(header.identity_version.max(THINKING_LABEL_VERSION - 1))
}

struct SegmentScan {
    header: SegmentHeader,
    end: u64,
    committed_len: u64,
    body_offset: u64,
    file_inode: u64,
    torn: bool,
}

/// Streams a segment's frames; a last line without its newline is an unfinished append.
fn scan_segment(path: &Path, visit: impl FnMut(SpoolFrame)) -> Result<SegmentScan, StoreError> {
    let mut reader = BufReader::new(File::open(path)?);
    let (header, body_offset) = read_header(path, &mut reader)?;
    let file_inode = file_identity(&stat::file(reader.get_ref())?).1;
    let (end, committed_len, torn) =
        scan_frames(path, &mut reader, (header.start_offset, body_offset), visit)?;
    Ok(SegmentScan {
        header,
        end,
        committed_len,
        body_offset,
        file_inode,
        torn,
    })
}

fn scan_frames(
    path: &Path,
    reader: &mut impl BufRead,
    (mut end, mut committed_len): (u64, u64),
    mut visit: impl FnMut(SpoolFrame),
) -> Result<(u64, u64, bool), StoreError> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 || line.pop() != Some(b'\n') {
            return Ok((end, committed_len, read > 0));
        }
        let frame = SpoolFrame::decode(&line)
            .ok_or_else(|| damage(format!("{}: frame", path.display())))?;
        if frame.start() != end {
            return Err(gap(format!(
                "{}: frame at {} after {end}",
                path.display(),
                frame.start()
            )));
        }
        (end, committed_len) = (frame.end(), committed_len + read as u64);
        visit(frame);
    }
}

fn read_header(path: &Path, reader: &mut impl BufRead) -> Result<(SegmentHeader, u64), StoreError> {
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line)?;
    let header = (line.last() == Some(&b'\n'))
        .then(|| serde_json::from_slice(&line).ok())
        .flatten()
        .ok_or_else(|| damage(format!("{}: header", path.display())))?;
    Ok((header, line.len() as u64))
}

/// Checks spooled bytes past the cursor against the source; returns the prefix hash through `end`.
fn verify_tail(cursor: &Cursor, tail: &[SpoolFrame], end: u64) -> io::Result<Option<String>> {
    let (source, from) = (&cursor.source, cursor.captured_through);
    let Ok(mut file) = File::open(&source.path) else {
        return Ok(None);
    };
    let meta = stat::file(&file)?;
    // A renumbered dev passes here; the prefix hash below proves the file.
    let replaced = file_match(source, file_identity(&meta)) == FileMatch::Other;
    if replaced || meta.len() < end {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    io::copy(&mut (&mut file).take(from), &mut hasher)?;
    if hex::encode(hasher.clone().finalize()) != cursor.prefix_hash {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    (&mut file).take(end - from).read_to_end(&mut bytes)?;
    hasher.update(&bytes);
    let span = |start: u64, stop: u64| bytes.get((start - from) as usize..(stop - from) as usize);
    let same = tail.iter().all(|frame| match frame {
        SpoolFrame::Record(record) => span(record.start, record.end)
            .is_some_and(|raw| raw.split_last() == Some((&b'\n', record.line.as_slice()))),
        SpoolFrame::Skipped { .. } => true,
    });
    Ok(same.then(|| hex::encode(hasher.finalize())))
}

/// Proves coverage of `[retained, cursor]`, finishes a logged GC, then settles a spool tail past the cursor.
/// `gc` is the source's logged GC chain; `violated` withholds every deletion.
fn recover_source(
    dir: &Path,
    key: &str,
    stored: StoredCursor,
    origin: u64,
    ledger: &LedgerState,
    read_records: &mut u64,
    mut paths: Vec<(u64, PathBuf)>,
) -> Result<SourceSpool, StoreError> {
    let StoredCursor {
        cursor,
        settled_replay,
        spool_tip,
    } = stored;
    let (gc, violated) = (
        ledger.gc_segments(&cursor.source),
        ledger.violation().is_some(),
    );
    let proof = (!violated)
        .then(|| {
            replay::selected(
                &cursor,
                settled_replay.as_ref(),
                ledger.settled_replay(&cursor.source),
            )
        })
        .flatten();
    paths.sort();
    if gc.first().is_some_and(|&(start, _)| start != origin) {
        return Err(damage(format!(
            "spool {key} GC chain does not start at {origin}"
        )));
    }
    let retained = gc.last().map_or(origin, |&(_, through)| through);
    let through = cursor.captured_through;
    let (mut expected, mut at_boundary) = (retained, through == retained);
    let mut newest_version = 0;
    let (mut segments, mut tail, mut torn) = (Vec::new(), Vec::new(), None);
    let last = paths.len().saturating_sub(1);
    let mut stable_tip = None;
    for (index, (start, path)) in paths.into_iter().enumerate() {
        let stamp = (index == last).then(|| stat::path(&path)).transpose()?;
        let mut certified = match proof {
            Some(proof) => proof.probe_segment(&cursor.source, start, &path)?,
            None => None,
        };
        let mut anchored_base = None;
        if certified.is_none()
            && index == last
            && let Some(tip) = spool_tip.as_ref().filter(|tip| tip.manifest.end == through)
            && proof
                .and_then(|proof| proof.manifest(start))
                .is_some_and(|old| tip.proves_extension(old))
        {
            certified = tip.manifest.probe_segment(&cursor.source, &path)?;
            if certified.is_some() {
                anchored_base = tip.base;
            }
        }
        if start < retained && !violated {
            // Only a segment matching a logged span exactly is deleted; its entry is durable.
            let end = match &certified {
                Some(scan) => scan.end,
                None => {
                    scan_segment(&path, |frame| {
                        *read_records += u64::from(matches!(frame, SpoolFrame::Record(_)))
                    })?
                    .end
                }
            };
            let span = (start, end);
            if gc.contains(&span) {
                fs::remove_file(&path)?;
                fsync_parent_dir(&path)?;
                continue;
            }
        }
        let mut bad_skip = false;
        let scan = match certified {
            Some(scan) => {
                at_boundary |= scan.end == through;
                scan
            }
            None => scan_segment(&path, |frame| {
                *read_records += u64::from(matches!(frame, SpoolFrame::Record(_)));
                at_boundary |= frame.end() == through;
                bad_skip |= frame.misplaced_skip(origin);
                if frame.start() >= through {
                    tail.push(frame);
                }
            })?,
        };
        let header = &scan.header;
        if !header.continues(&cursor.source, start, newest_version) || bad_skip {
            return Err(damage(format!(
                "{}: header or frames disagree",
                path.display()
            )));
        }
        if start != expected {
            return Err(gap(format!(
                "spool {key} resumes at {start}, expected {expected}"
            )));
        }
        if scan.torn {
            if index != last {
                return Err(damage(format!(
                    "{}: unfinished frame mid-spool",
                    path.display()
                )));
            }
            torn = Some((path.clone(), scan.committed_len));
        }
        expected = scan.end;
        newest_version = header.identity_version;
        let (bytes, identity_version) = (scan.committed_len, newest_version);
        let segment = Segment {
            path,
            start,
            end: expected,
            bytes,
            body_offset: scan.body_offset,
            body_inode: header.body_inode(scan.file_inode),
            file_inode: scan.file_inode,
            identity_version,
        };
        if let Some(stamp) = stamp
            && segment.start < segment.end
            && stamp.len() == bytes
            && file_identity(&stamp).1 == segment.file_inode
            && let Ok(manifest) = segment.manifest()
            && manifest.modified == stamp.modified()?
        {
            stable_tip = Some(SpoolTip {
                manifest,
                base: anchored_base,
            });
        }
        segments.push(segment);
    }
    if through < retained || through > expected || !at_boundary {
        return Err(gap(format!(
            "cursor {through} outside spool {key} [{retained}, {expected}]"
        )));
    }
    let mut cursor = cursor;
    if expected > through {
        let prefix = if cursor.retired {
            None
        } else {
            verify_tail(&cursor, &tail, expected)?
        };
        let Some(prefix_hash) = prefix else {
            let detail = format!("spool {key} tail {through}..{expected} differs from the source");
            return Err(StoreError::halt(HaltReason::SpoolTailMismatch, detail));
        };
        cursor = Cursor {
            captured_through: expected,
            prefix_hash,
            ..cursor
        };
    }
    if let Some((path, len)) = torn {
        durable::truncate_synced(&path, len)?;
    }
    if cursor.captured_through != through {
        write_cursor(
            dir,
            key,
            &cursor,
            settled_replay.as_ref(),
            stable_tip.as_ref(),
        )?;
    }
    Ok(SourceSpool {
        cursor,
        settled_replay,
        spool_tip: stable_tip,
        segments,
        origin,
    })
}

/// Rebuilds every source: init sources default to their delivery start, later ones to offset 0.
pub(super) fn recover_sources(
    dir: &Path,
    init: &Initialized,
    ledger: &LedgerState,
) -> Result<(BTreeMap<String, SourceSpool>, u64), StoreError> {
    let mut records = 0;
    let sources = visit_sources(dir, init, |key, cursor, origin, paths| {
        recover_source(dir, key, cursor, origin, ledger, &mut records, paths)
    })?;
    Ok((sources, records))
}

fn visit_sources<T>(
    dir: &Path,
    init: &Initialized,
    mut visit: impl FnMut(&str, StoredCursor, u64, Vec<(u64, PathBuf)>) -> Result<T, StoreError>,
) -> Result<BTreeMap<String, T>, StoreError> {
    let mut cursors = BTreeMap::new();
    for source in &init.sources {
        cursors.insert(
            source_key(&source.source_id),
            (
                StoredCursor {
                    cursor: Cursor::from(source),
                    settled_replay: None,
                    spool_tip: None,
                },
                source.delivery_start,
            ),
        );
    }
    for (key, path) in listed(&dir.join(CURSOR_DIR), ".json")? {
        let cursor: Option<StoredCursor> = durable::read_json(&path)?;
        let cursor = cursor.filter(|cursor| source_key(&cursor.cursor.source) == key);
        let cursor =
            cursor.ok_or_else(|| damage(format!("{}: cursor unreadable", path.display())))?;
        let origin = cursors.get(&key).map_or(0, |(_, origin)| *origin);
        cursors.insert(key, (cursor, origin));
    }
    let mut segments: BTreeMap<String, Vec<(u64, PathBuf)>> = BTreeMap::new();
    for (stem, path) in listed(&dir.join(SPOOL_DIR), ".seg")? {
        let parsed = stem
            .rsplit_once('-')
            .and_then(|(key, start)| Some((key.to_string(), start.parse().ok()?)));
        let (key, start) =
            parsed.ok_or_else(|| damage(format!("{}: segment name", path.display())))?;
        if !cursors.contains_key(&key) {
            return Err(damage(format!(
                "{}: segment without a cursor",
                path.display()
            )));
        }
        segments.entry(key).or_default().push((start, path));
    }
    cursors
        .into_iter()
        .map(|(key, (cursor, origin))| {
            let value = visit(
                &key,
                cursor,
                origin,
                segments.remove(&key).unwrap_or_default(),
            )?;
            Ok((key, value))
        })
        .collect()
}

/// Frames a batch contiguously after the spool end. One leading skip is allowed: the torn first
/// line of a source that began mid-file, before anything was spooled.
fn frames_for(spool: &SourceSpool, batch: &CaptureBatch) -> Result<Vec<SpoolFrame>, StoreError> {
    let mut pos = spool.end();
    let at_origin = spool.segments.is_empty() && pos == spool.origin && spool.origin > 0;
    let mut frames = Vec::new();
    let ends = batch
        .records
        .iter()
        .map(|record| (record.start, Some(record)));
    for (start, record) in ends.chain([(batch.captured_through, None)]) {
        if start < pos {
            return Err(rejected("batch overlaps or runs behind the spool"));
        }
        if start > pos {
            if !(at_origin && frames.is_empty()) {
                return Err(rejected("batch skips bytes past the spool origin"));
            }
            frames.push(SpoolFrame::Skipped {
                start: pos,
                end: start,
            });
        }
        let Some(record) = record else { break };
        let whole = record.end == record.start + record.line.len() as u64 + 1;
        if !whole || record.line.contains(&b'\n') {
            return Err(rejected("malformed record"));
        }
        frames.push(SpoolFrame::Record(record.clone()));
        pos = record.end;
    }
    Ok(frames)
}

impl ChannelStore {
    pub(crate) fn spool_generation(&self) -> u64 {
        self.spool_generation
    }

    pub fn cursor(&self, source: &SourceId) -> Option<&Cursor> {
        self.sources
            .get(&source_key(source))
            .map(|spool| &spool.cursor)
    }

    pub(super) fn is_retired_key(&self, key: &str) -> bool {
        self.sources
            .get(key)
            .is_some_and(|spool| spool.cursor.retired)
    }

    pub fn cursors(&self) -> impl Iterator<Item = &Cursor> {
        self.sources.values().map(|spool| &spool.cursor)
    }

    pub fn retained_segments(&self, source: &SourceId) -> usize {
        let spool = self.sources.get(&source_key(source));
        spool.map_or(0, |spool| spool.segments.len())
    }

    pub fn spool_bytes(&self) -> u64 {
        let segments = self.sources.values().flat_map(|spool| &spool.segments);
        segments.map(|segment| segment.bytes).sum()
    }

    pub fn attach_source(&mut self, source: &SourceId) -> Result<Cursor, StoreError> {
        if let Some(cursor) = self.cursor(source) {
            return Ok(cursor.clone());
        }
        let cursor = Cursor::initial(source.clone());
        self.mutate(|store| {
            write_binding_cursor(&store.dir, &source_key(source), &cursor)?;
            store.install_binding_cursor(cursor.clone());
            Ok(cursor)
        })
    }

    pub(super) fn install_binding_cursor(&mut self, cursor: Cursor) {
        match self.sources.entry(source_key(&cursor.source)) {
            Entry::Occupied(mut entry) => entry.get_mut().cursor = cursor,
            Entry::Vacant(entry) => {
                entry.insert(SourceSpool {
                    cursor,
                    settled_replay: None,
                    spool_tip: None,
                    segments: Vec::new(),
                    origin: 0,
                });
            }
        }
        self.spool_generation += 1;
    }

    /// Spools a capture batch and fsyncs it, then moves the cursor; `prefix_hash` covers `0..captured_through`.
    pub fn append_spool(
        &mut self,
        batch: &CaptureBatch,
        prefix_hash: &str,
    ) -> Result<(), StoreError> {
        let used = self.spool_bytes();
        self.mutate(|store| {
            let key = source_key(&batch.source);
            let spool = store
                .sources
                .get_mut(&key)
                .ok_or_else(|| rejected("source not attached"))?;
            let frames = frames_for(spool, batch)?;
            if frames.is_empty() {
                return Ok(());
            }
            let mut bytes = Vec::new();
            frames.iter().for_each(|frame| frame.encode(&mut bytes));
            if used + bytes.len() as u64 > store.spool_cap {
                return Err(StoreError::SpoolFull);
            }
            // A frameless older segment covers no bytes and would share the rollover's name.
            if let Some(last) = spool.segments.last()
                && last.identity_version != IDENTITY_VERSION
                && last.start == last.end
            {
                fs::remove_file(&last.path)?;
                fsync_parent_dir(&last.path)?;
                spool.segments.pop();
            }
            if spool.segments.last().is_none_or(|segment| {
                segment.bytes >= store.segment_max || segment.identity_version != IDENTITY_VERSION
            }) {
                let header = SegmentHeader {
                    source_id: batch.source.clone(),
                    start_offset: spool.end(),
                    identity_version: IDENTITY_VERSION,
                    body_copy: None,
                };
                let name = format!("{key}-{:020}.seg", header.start_offset);
                let path = store.dir.join(SPOOL_DIR).join(name);
                let mut line = serde_json::to_vec(&header)?;
                line.push(b'\n');
                durable::create_once(&path, &line)?;
                let file_inode = file_identity(&stat::path(&path)?).1;
                let (start, end, bytes) =
                    (header.start_offset, header.start_offset, line.len() as u64);
                spool.segments.push(Segment {
                    path,
                    start,
                    end,
                    bytes,
                    body_offset: bytes,
                    body_inode: file_inode,
                    file_inode,
                    identity_version: IDENTITY_VERSION,
                });
            }
            let old = spool
                .segments
                .last()
                .and_then(|segment| spool.replay_proof(&store.ledger)?.manifest(segment.start));
            let segment = spool
                .segments
                .last()
                .ok_or_else(|| rejected("no open segment"))?;
            let before = segment.manifest()?;
            let prior = spool
                .spool_tip
                .as_ref()
                .filter(|tip| tip.manifest.start == segment.start);
            if let Some(tip) = prior {
                if tip.manifest != before {
                    return Err(damage("spool tip changed before append"));
                }
            } else {
                let scan = scan_segment(&segment.path, |_| {})?;
                if scan.torn
                    || scan.end != segment.end
                    || scan.committed_len != segment.bytes
                    || scan.file_inode != segment.file_inode
                    || scan.header.source_id != batch.source
                    || scan.header.start_offset != segment.start
                    || scan.header.identity_version != segment.identity_version
                    || segment.manifest()? != before
                {
                    return Err(damage("spool tip changed before append"));
                }
            }
            let base = old
                .filter(|old| **old == before || prior.is_some_and(|tip| tip.proves_extension(old)))
                .map(SpoolTip::anchor);
            let segment = spool
                .segments
                .last_mut()
                .ok_or_else(|| rejected("no open segment"))?;
            durable::append_synced(&segment.path, &bytes)?;
            (segment.end, segment.bytes) =
                (batch.captured_through, segment.bytes + bytes.len() as u64);
            let tip = SpoolTip {
                manifest: segment.manifest()?,
                base,
            };
            let captured_through = batch.captured_through;
            let prefix_hash = prefix_hash.to_string();
            let cursor = Cursor {
                captured_through,
                prefix_hash,
                ..spool.cursor.clone()
            };
            write_cursor(
                &store.dir,
                &key,
                &cursor,
                spool.settled_replay.as_ref(),
                Some(&tip),
            )?;
            spool.spool_tip = Some(tip);
            spool.cursor = cursor;
            store.spool_generation += 1;
            Ok(())
        })
    }

    pub fn set_retired(&mut self, source: &SourceId, retired: bool) -> Result<(), StoreError> {
        self.mutate(|store| {
            let key = source_key(source);
            let spool = store
                .sources
                .get_mut(&key)
                .ok_or_else(|| rejected("source not attached"))?;
            let cursor = Cursor {
                retired,
                ..spool.cursor.clone()
            };
            if retired
                && spool.settled_replay.is_none()
                && store.ledger.unresolved().is_none()
                && store.ledger.violation().is_none()
            {
                spool.settled_replay = spool.replay_proof(&store.ledger).cloned();
            }
            write_cursor(
                &store.dir,
                &key,
                &cursor,
                spool.settled_replay.as_ref(),
                spool.spool_tip.as_ref(),
            )?;
            spool.cursor = cursor;
            store.spool_generation += 1;
            Ok(())
        })
    }

    /// Streams retained frames up to the cursor, oldest first, for re-derivation.
    /// A read I/O error also stops the channel's writes until it is reopened.
    pub fn for_each_frame(
        &mut self,
        source: &SourceId,
        mut visit: impl FnMut(SpoolFrame, u32),
    ) -> Result<(), StoreError> {
        self.for_each_frame_with_ledger(source, |frame, version, _| visit(frame, version))
    }

    pub(in crate::services::tui_o) fn for_each_frame_with_ledger(
        &mut self,
        source: &SourceId,
        mut visit: impl FnMut(SpoolFrame, u32, &LedgerState),
    ) -> Result<(), StoreError> {
        self.mutate(|store| {
            let spool = store
                .sources
                .get(&source_key(source))
                .ok_or_else(|| rejected("source not attached"))?;
            let through = spool.cursor.captured_through;
            for segment in &spool.segments {
                scan_segment(&segment.path, |frame| {
                    if frame.end() <= through {
                        visit(frame, segment.identity_version, &store.ledger);
                    }
                })?;
            }
            Ok(())
        })
    }

    pub(in crate::services::tui_o) fn settled_replay_allows_gc(&self, source: &SourceId) -> bool {
        self.sources.get(&source_key(source)).is_none_or(|spool| {
            spool.replay_proof(&self.ledger).is_none_or(|proof| {
                spool.segments.first().is_none_or(|segment| {
                    segment.end <= proof.captured_through
                        && !proof
                            .open_holes
                            .iter()
                            .any(|hole| hole.seg_start == segment.start)
                })
            })
        })
    }

    /// Deletes the oldest segment the cursor has passed. The caller vouches that every unit in it
    /// is settled in the ledger; a source without a decided owed start is refused.
    pub fn gc_oldest_segment(&mut self, source: &SourceId) -> Result<(), StoreError> {
        self.mutate(|store| {
            if store.ledger.violation().is_some() {
                return Err(rejected("ledger violation withholds GC"));
            }
            if !store.gc_allowed(source)? {
                return Err(rejected("boundary of the source is not decided"));
            }
            let key = source_key(source);
            let spool = store
                .sources
                .get(&key)
                .ok_or_else(|| rejected("source not attached"))?;
            let segment = spool
                .segments
                .first()
                .cloned()
                .ok_or_else(|| rejected("no segment"))?;
            if !store.settled_replay_allows_gc(source) {
                return Err(rejected("settled replay still owes the segment"));
            }
            if segment.end > spool.cursor.captured_through {
                return Err(rejected("cursor has not passed the segment"));
            }
            // A segment without frames covers no bytes, so it leaves the GC chain as it is.
            let (source, segment_start, through) = (source.clone(), segment.start, segment.end);
            if segment_start < through {
                store.write_ledger(LedgerEntry::SpoolGc {
                    source,
                    segment_start,
                    through,
                })?;
            }
            if let Some(detail) = store.ledger.violation() {
                return Err(rejected(&format!("GC entry broke the ledger: {detail}")));
            }
            fs::remove_file(&segment.path)?;
            fsync_parent_dir(&segment.path)?;
            if let Some(spool) = store.sources.get_mut(&key) {
                spool.segments.remove(0);
                if spool.segments.is_empty() {
                    spool.spool_tip = None;
                }
                store.spool_generation += 1;
            }
            Ok(())
        })
    }
}

#[cfg(all(test, unix))]
#[path = "spool_transition_tests.rs"]
mod transition_tests;

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};

    use chrono::Utc;

    use super::super::tests::{enabled, initialized};
    use super::super::{Halt, OEra, OStore, STORE_DIR_NAME};
    use super::*;
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::shadow::capture::SourceCapture;
    use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource};
    use crate::services::tui_o::store::ledger::SettledCoord;

    struct Fixture {
        runtime: tempfile::TempDir,
        path: PathBuf,
        source: SourceId,
        store: OStore,
        era: OEra,
    }

    impl Fixture {
        /// Channel 7 over a transcript holding `body`; `delivery_start` makes it an init source.
        fn new(body: &[u8], delivery_start: Option<u64>) -> Self {
            let runtime = tempfile::tempdir().unwrap();
            let path = runtime.path().join("t.jsonl");
            std::fs::write(&path, body).unwrap();
            let source = source_id_for("s1", &path).unwrap();
            let store = enabled(runtime.path());
            let init_source = |start: u64| InitSource {
                source_id: source.clone(),
                delivery_start: start,
                prefix_hash: hex::encode(Sha256::digest(&body[..start as usize])),
            };
            let sources: Vec<InitSource> = delivery_start.map(init_source).into_iter().collect();
            let init = |channel| Ok(initialized(channel, sources.clone()));
            let era = store.begin_fixture_era(&[7], Utc::now(), init).unwrap();
            Self {
                runtime,
                path,
                source,
                store,
                era,
            }
        }

        fn open(&self) -> Result<ChannelStore, Halt> {
            self.store.open_channel(&self.era, 7).map(Option::unwrap)
        }

        fn grow(&self, bytes: &[u8]) {
            let mut file = OpenOptions::new().append(true).open(&self.path).unwrap();
            file.write_all(bytes).unwrap();
        }

        fn channel_dir(&self) -> PathBuf {
            self.runtime.path().join(STORE_DIR_NAME).join("7")
        }

        fn segments(&self) -> Vec<PathBuf> {
            let mut paths: Vec<_> = listed(&self.channel_dir().join(SPOOL_DIR), ".seg")
                .unwrap()
                .into_iter()
                .map(|(_, path)| path)
                .collect();
            paths.sort();
            paths
        }

        fn cursor_path(&self) -> PathBuf {
            let name = format!("{}.json", source_key(&self.source));
            self.channel_dir().join(CURSOR_DIR).join(name)
        }
    }

    fn poll(capture: &mut SourceCapture) -> (CaptureBatch, String) {
        match capture.poll(1 << 20) {
            CaptureOutcome::Batch(batch) => (batch, capture.prefix_hash()),
            other => panic!("capture failed: {other:?}"),
        }
    }

    fn lines(channel: &mut ChannelStore, source: &SourceId) -> Vec<String> {
        let mut lines = Vec::new();
        channel
            .for_each_frame(source, |frame, _| {
                lines.push(match frame {
                    SpoolFrame::Record(record) => String::from_utf8(record.line).unwrap(),
                    SpoolFrame::Skipped { start, end } => format!("skip {start}..{end}"),
                })
            })
            .unwrap();
        lines
    }

    fn reason(result: Result<ChannelStore, Halt>) -> HaltReason {
        result.err().expect("expected a halt").reason
    }

    /// Attaches a new source and spools `L1`, then `L2` as a second batch.
    fn two_batches(fixture: &Fixture, channel: &mut ChannelStore) -> SourceCapture {
        channel.attach_source(&fixture.source).unwrap();
        let mut capture = SourceCapture::open(fixture.source.clone(), 0).unwrap();
        let (batch, hash) = poll(&mut capture);
        channel.append_spool(&batch, &hash).unwrap();
        fixture.grow(b"L2\n");
        let (batch, hash) = poll(&mut capture);
        channel.append_spool(&batch, &hash).unwrap();
        capture
    }

    #[test]
    fn a_crash_between_spool_fsync_and_cursor_move_is_recovered_by_recomputation() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.attach_source(&fixture.source).unwrap();
        let mut capture = SourceCapture::open(fixture.source.clone(), 0).unwrap();
        let (batch, hash) = poll(&mut capture);
        channel.append_spool(&batch, &hash).unwrap();
        let stale_cursor = std::fs::read(fixture.cursor_path()).unwrap();
        fixture.grow(b"L2\n");
        let (batch, hash) = poll(&mut capture);
        channel.append_spool(&batch, &hash).unwrap();
        std::fs::write(fixture.cursor_path(), stale_cursor).unwrap();
        durable::append_synced(&fixture.segments()[0], b"r 6 9 L").unwrap();
        let mut reopened = fixture.open().unwrap();
        let cursor = reopened.cursor(&fixture.source).unwrap().clone();
        assert_eq!((cursor.captured_through, cursor.prefix_hash), (6, hash));
        fixture.grow(b"L3\n");
        let (batch, hash) = poll(&mut capture);
        reopened.append_spool(&batch, &hash).unwrap();
        assert_eq!(
            lines(&mut fixture.open().unwrap(), &fixture.source),
            ["L1", "L2", "L3"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_renumbered_source_settles_its_spool_tail_unless_its_bytes_changed() {
        use crate::services::tui_o::shadow::capture::renumber;
        for changed in [None, Some(0), Some(3)] {
            let fixture = Fixture::new(b"L1\n", None);
            let mut channel = fixture.open().unwrap();
            two_batches(&fixture, &mut channel);
            let first_spooled = hex::encode(Sha256::digest(b"L1\n"));
            let stale = Cursor {
                source: fixture.source.clone(),
                captured_through: 3,
                prefix_hash: first_spooled,
                retired: false,
                transition_cleanup: None,
            };
            std::fs::write(fixture.cursor_path(), serde_json::to_vec(&stale).unwrap()).unwrap();
            let _reboot = renumber::shift(&fixture.path, 1 << 40);
            if let Some(at) = changed {
                let mut file = OpenOptions::new().write(true).open(&fixture.path).unwrap();
                file.seek(SeekFrom::Start(at)).unwrap();
                file.write_all(b"X").unwrap();
            }
            match changed {
                None => {
                    let mut reopened = fixture.open().unwrap();
                    let cursor = reopened.cursor(&fixture.source).unwrap();
                    assert_eq!(cursor.captured_through, 6);
                    assert_eq!(lines(&mut reopened, &fixture.source), ["L1", "L2"]);
                }
                Some(_) => assert_eq!(reason(fixture.open()), HaltReason::SpoolTailMismatch),
            }
        }
    }

    #[test]
    fn settled_replay_keeps_sparse_debt_across_old_cursor_decode_rekey_tail_and_gc() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.segment_max = 1;
        let mut capture = two_batches(&fixture, &mut channel);
        fixture.grow(b"L3\n");
        let (batch, hash) = poll(&mut capture);
        channel.append_spool(&batch, &hash).unwrap();
        channel.set_retired(&fixture.source, true).unwrap();
        let mut first = Vec::new();
        channel
            .for_each_replay_frame(
                &fixture.source,
                (0, 0, 0),
                |_, _, _| true,
                |frame, _, _, _| first.push(frame.start()),
            )
            .unwrap();
        assert_eq!(first, [0, 3, 6]);
        channel
            .backfill_replay(&fixture.source, (0, 0, 0), std::slice::from_ref(&(3..6)))
            .unwrap();
        let old_wire: Cursor =
            serde_json::from_slice(&fs::read(fixture.cursor_path()).unwrap()).unwrap();
        assert_eq!(old_wire, *channel.cursor(&fixture.source).unwrap());
        let mut channel = fixture.open().unwrap();
        let mut sparse = Vec::new();
        assert!(
            channel
                .for_each_replay_frame(
                    &fixture.source,
                    (0, 0, 0),
                    |_, _, _| true,
                    |frame, _, _, _| {
                        sparse.push(frame.start());
                    }
                )
                .unwrap()
        );
        assert_eq!(sparse, [3]);
        let mut changed_policy = Vec::new();
        assert!(
            !channel
                .for_each_replay_frame(
                    &fixture.source,
                    (0, 0, 1),
                    |_, _, _| true,
                    |frame, _, _, _| changed_policy.push(frame.start()),
                )
                .unwrap()
        );
        assert_eq!(changed_policy, first);

        let shift = 1_000_000_000;
        let alias = crate::services::tui_o::shadow::capture::renumber::shift(&fixture.path, shift);
        let new = source_id_for("s1", &fixture.path).unwrap();
        assert_ne!(
            new.dev.to_string().len(),
            fixture.source.dev.to_string().len()
        );
        channel.refresh_source(&fixture.source, &new).unwrap();
        let mut channel = fixture.open().unwrap();
        assert!(channel.cursor(&fixture.source).is_none());
        assert_eq!(channel.recovery_costs().spool_records, 0);
        channel.gc_oldest_segment(&new).unwrap();
        assert!(channel.gc_oldest_segment(&new).is_err());
        channel.set_retired(&new, false).unwrap();
        let mut new_capture = SourceCapture::open(new.clone(), 9).unwrap();
        fixture.grow(b"L4\n");
        let (batch, hash) = poll(&mut new_capture);
        channel.append_spool(&batch, &hash).unwrap();
        let mut channel = fixture.open().unwrap();
        let mut sparse = Vec::new();
        assert!(
            channel
                .for_each_replay_frame(
                    &new,
                    (0, 0, 0),
                    |_, _, _| true,
                    |frame, _, _, _| sparse.push(frame.start())
                )
                .unwrap()
        );
        assert_eq!(sparse, [3, 9]);
        assert_eq!(lines(&mut channel, &new), ["L2", "L3", "L4"]);
        drop(alias);
    }

    fn exclude(coord: SettledCoord) -> LedgerEntry {
        use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};

        LedgerEntry::Excluded {
            unit_key: UnitKey {
                channel_id: 7,
                provider: ShadowProvider::Claude,
                native_key: format!("fixture-{}", coord.range.start),
                kind: UnitKind::Body,
            },
            reason: "fixture settled".into(),
            settled_coord: Some(coord),
        }
    }

    #[test]
    fn foreign_store_requires_a_complete_settlement_proof_for_raw_spool() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        two_batches(&fixture, &mut channel);
        let settled = || {
            let provider = Some(crate::services::tui_o::shadow::ShadowProvider::Claude);
            OStore::foreign_output_settled(fixture.runtime.path(), 7, provider)
        };
        let source = &fixture.source;
        assert_ne!(settled(), Some(true));
        channel.backfill_replay(source, (0, 0, 0), &[0..3]).unwrap();
        assert_ne!(settled(), Some(true));
        let mut last = SettledCoord::new(source.clone(), 0..3);
        channel
            .certify_settlement(&mut last, (0, 0, 0), &[])
            .unwrap();
        channel.append_ledger(exclude(last)).unwrap();
        assert_eq!(settled(), Some(true));
        fixture.grow(b"uncaptured\n");
        assert_ne!(settled(), Some(true));
    }

    #[test]
    fn foreign_store_settles_a_captured_tail_only_without_undelivered_output() {
        use crate::services::tui_o::shadow::ShadowProvider::{Claude, Codex};

        let snapshot = r#"{"type":"file-history-snapshot","messageId":"m","snapshot":{}}"#;
        let tokens = r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#;
        let question = r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"call_question","delivery":"async","questions":[{"title":"Which scope?"}]}}}"#;
        let ended = r#"{"type":"system","subtype":"turn_duration","uuid":"e"}"#;
        let body = r#"{"type":"assistant","uuid":"a","message":{"id":"msg","role":"assistant","content":[{"type":"text","text":"answer"}]},"apiBlockIndex":0}"#;
        let refusal = r#"{"type":"assistant","uuid":"r","isApiErrorMessage":true,"message":{"stop_reason":"refusal","content":[]}}"#;
        let typed = r#"{"type":"user","uuid":"u","promptId":"p","promptSource":"typed","message":{"role":"user","content":"typed in the terminal"}}"#;
        for (proven, provider, row, expected) in [
            (true, Claude, snapshot, true),
            (true, Codex, tokens, true),
            (true, Claude, ended, true),
            (false, Claude, snapshot, true),
            (true, Claude, body, false),
            (false, Claude, body, false),
            (true, Claude, refusal, false),
            (true, Claude, typed, false),
            (true, Claude, "torn", false),
            (true, Codex, question, true),
        ] {
            let fixture = Fixture::new(b"{}\n", None);
            let mut channel = fixture.open().unwrap();
            channel.attach_source(&fixture.source).unwrap();
            let mut capture = SourceCapture::open(fixture.source.clone(), 0).unwrap();
            let (batch, hash) = poll(&mut capture);
            channel.append_spool(&batch, &hash).unwrap();
            if proven {
                channel
                    .backfill_replay(&fixture.source, (0, 0, 0), &[])
                    .unwrap();
            }
            fixture.grow(format!("{row}\n").as_bytes());
            let (batch, hash) = poll(&mut capture);
            channel.append_spool(&batch, &hash).unwrap();
            let settled = OStore::foreign_output_settled(fixture.runtime.path(), 7, Some(provider));
            assert_eq!(settled == Some(true), expected, "proven={proven} {row}");
        }
    }

    #[test]
    fn foreign_store_judges_open_cards_delivery_start_and_damage() {
        use crate::services::tui_o::shadow::ShadowProvider::Claude;
        use crate::services::tui_o::shadow::{UnitKey, UnitKind};
        use crate::services::tui_o::store::rotation::{Boundary, Rotation, SourceLink};

        let snapshot = r#"{"type":"file-history-snapshot","messageId":"m","snapshot":{}}"#;
        let body = r#"{"type":"assistant","uuid":"a","message":{"id":"msg","role":"assistant","content":[{"type":"text","text":"answer"}]},"apiBlockIndex":0}"#;
        let tool = r#"{"type":"assistant","uuid":"t","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"tool-m1","name":"Bash","input":{"command":"ls"}}]},"apiBlockIndex":0}"#;
        let settled = |fixture: &Fixture| {
            OStore::foreign_output_settled(fixture.runtime.path(), 7, Some(Claude)) == Some(true)
        };
        let spooled = |first: &str, second: &str| {
            let fixture = Fixture::new(format!("{first}\n").as_bytes(), None);
            let mut channel = fixture.open().unwrap();
            channel.segment_max = 1;
            channel.attach_source(&fixture.source).unwrap();
            let mut capture = SourceCapture::open(fixture.source.clone(), 0).unwrap();
            let (batch, hash) = poll(&mut capture);
            channel.append_spool(&batch, &hash).unwrap();
            fixture.grow(format!("{second}\n").as_bytes());
            let (batch, hash) = poll(&mut capture);
            channel.append_spool(&batch, &hash).unwrap();
            (fixture, channel)
        };
        let excluded = |native_key: &str, reason: &str| LedgerEntry::Excluded {
            unit_key: UnitKey {
                channel_id: 7,
                provider: Claude,
                native_key: native_key.into(),
                kind: UnitKind::Tool,
            },
            reason: reason.into(),
            settled_coord: None,
        };

        let (fixture, mut channel) = spooled(snapshot, tool);
        channel
            .append_ledger(excluded("m1:0", "tool_call_card"))
            .unwrap();
        let open_card = settled(&fixture);
        channel
            .append_ledger(excluded("m1:0#card", "tool_card_empty"))
            .unwrap();
        let closed_card = settled(&fixture);

        let (fixture, mut channel) = spooled(body, snapshot);
        let link = SourceLink {
            source: fixture.source.clone(),
            seq: 1,
            parent: None,
            committed_at: Utc::now(),
            boundary: Boundary::Owed {
                from: body.len() as u64 + 1,
            },
            hot_candidate: None,
        };
        let mut rotation = Rotation::default();
        rotation.links.insert(source_key(&fixture.source), link);
        channel.write_rotation(&rotation).unwrap();
        let before_delivery_start = settled(&fixture);
        fixture
            .store
            .seed_boundary_resolved(7, &fixture.source, 0)
            .unwrap();
        assert!(
            !settled(&fixture),
            "conflicting delivery boundaries must not suppress the alarm"
        );

        let (fixture, _channel) = spooled("{}", "{}");
        let intact = settled(&fixture);
        let segments = fixture.segments();
        set_version(&segments[0], 3);
        set_version(&segments[1], 2);
        let regressed = settled(&fixture);

        assert_eq!(
            [
                ("open card", open_card),
                ("closed card", closed_card),
                ("body before the delivery start", before_delivery_start),
                ("intact segments", intact),
                ("regressing segment versions", regressed),
            ],
            [
                ("open card", false),
                ("closed card", true),
                ("body before the delivery start", true),
                ("intact segments", true),
                ("regressing segment versions", false),
            ]
        );
    }

    #[test]
    fn settled_replay_gc_after_uncertified_exclusion() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        two_batches(&fixture, &mut channel);
        let source = &fixture.source;
        channel
            .backfill_replay(source, (0, 0, 0), &[0..3, 3..6])
            .unwrap();
        channel
            .append_ledger(exclude(SettledCoord::new(source.clone(), 0..3)))
            .unwrap();
        assert!(!channel.settled_replay_allows_gc(source));
        let mut last = SettledCoord::new(source.clone(), 3..6);
        channel
            .certify_settlement(&mut last, (0, 0, 0), &[])
            .unwrap();
        channel.append_ledger(exclude(last)).unwrap();
        let mut reopened = fixture.open().unwrap();
        reopened.gc_oldest_segment(source).unwrap();
        assert_eq!(reopened.retained_segments(source), 0);
    }

    #[test]
    fn an_ended_source_certifies_holes_settled_without_a_proof_and_reopens_empty() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        two_batches(&fixture, &mut channel);
        let source = &fixture.source;
        let mut last = SettledCoord::new(source.clone(), 3..6);
        channel
            .certify_settlement(&mut last, (0, 0, 0), std::slice::from_ref(&(0..3)))
            .unwrap();
        channel.append_ledger(exclude(last)).unwrap();
        channel.set_retired(source, true).unwrap();
        assert!(!channel.settled_replay_allows_gc(source), "0..3 unsettled");
        let first = SettledCoord::new(source.clone(), 0..3);
        channel.append_ledger(exclude(first)).unwrap();
        for retired in [false, true] {
            channel.set_retired(source, retired).unwrap();
            channel.backfill_replay(source, (0, 0, 0), &[]).unwrap();
            assert_eq!(channel.settled_replay_allows_gc(source), retired);
        }
        channel.gc_oldest_segment(source).unwrap();
        let reopened = fixture.open().unwrap();
        assert_eq!(reopened.retained_segments(source), 0);
        assert_eq!(
            reopened.settled_retired_capture(source, (0, 0, 0)),
            Some(true)
        );
    }

    #[test]
    fn active_segment_replay_seeks_past_proof_but_never_blesses_a_rewritten_prefix() {
        use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};

        for rewrite in [false, true] {
            let fixture = Fixture::new(b"L1\n", None);
            let mut channel = fixture.open().unwrap();
            let mut capture = two_batches(&fixture, &mut channel);
            let settle = |channel: &mut ChannelStore, range, holes: &[std::ops::Range<u64>]| {
                let mut coord = SettledCoord::new(fixture.source.clone(), range);
                channel
                    .certify_settlement(&mut coord, (0, 0, 0), holes)
                    .unwrap();
                let proof = coord.replay.as_ref().unwrap();
                let delta = (proof.previous_through, proof.segment_manifests.len());
                channel
                    .append_ledger(LedgerEntry::Excluded {
                        unit_key: UnitKey {
                            channel_id: 7,
                            provider: ShadowProvider::Claude,
                            native_key: format!("fixture-{}", coord.range.start),
                            kind: UnitKind::Body,
                        },
                        reason: "fixture settled".into(),
                        settled_coord: Some(coord),
                    })
                    .unwrap();
                delta
            };
            assert_eq!(
                settle(&mut channel, 0..3, std::slice::from_ref(&(3..6))),
                (None, 1)
            );
            fixture.grow(b"L3\n");
            let (batch, hash) = poll(&mut capture);
            channel.append_spool(&batch, &hash).unwrap();
            assert_eq!(channel.retained_segments(&fixture.source), 1);
            let positions = |channel: &mut ChannelStore| {
                let mut out = Vec::new();
                let sparse = channel
                    .for_each_replay_frame(
                        &fixture.source,
                        (0, 0, 0),
                        |_, _, _| true,
                        |frame, _, _, _| out.push(frame.start()),
                    )
                    .unwrap();
                (sparse, out)
            };
            if rewrite {
                let path = &fixture.segments()[0];
                let frame = b"r 0 3 L1\n";
                let at = fs::read(path)
                    .unwrap()
                    .windows(frame.len())
                    .position(|row| row == frame)
                    .unwrap();
                let mut file = OpenOptions::new().write(true).open(path).unwrap();
                file.seek(SeekFrom::Start((at + frame.len() - 2) as u64))
                    .unwrap();
                file.write_all(b"X").unwrap();
                file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
                let mut pending = SettledCoord::new(fixture.source.clone(), 6..9);
                channel
                    .certify_settlement(&mut pending, (0, 0, 0), &[])
                    .unwrap();
                assert!(pending.replay.is_none());
                drop(channel);
                let mut channel = fixture.open().unwrap();
                assert_eq!(lines(&mut channel, &fixture.source)[0], "LX");
                assert_eq!(positions(&mut channel), (false, vec![0, 3, 6]));
                fixture.grow(b"L4\n");
                let (batch, hash) = poll(&mut capture);
                channel.append_spool(&batch, &hash).unwrap();
                assert_eq!(
                    positions(&mut fixture.open().unwrap()),
                    (false, vec![0, 3, 6, 9])
                );
            } else {
                drop(channel);
                let mut channel = fixture.open().unwrap();
                assert_eq!(channel.recovery_costs().spool_records, 0);
                assert_eq!(positions(&mut channel), (true, vec![3, 6]));
                assert_eq!(
                    settle(&mut channel, 3..6, std::slice::from_ref(&(6..9))),
                    (Some(6), 1)
                );
                assert_eq!(settle(&mut channel, 6..9, &[]), (Some(9), 0));
                let mut channel = fixture.open().unwrap();
                assert_eq!(channel.recovery_costs().spool_records, 0);
                assert_eq!(positions(&mut channel), (true, vec![]));
            }
        }
    }

    #[test]
    fn a_lost_spool_segment_halts_with_a_gap_instead_of_resuming() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.segment_max = 1;
        two_batches(&fixture, &mut channel);
        let segments = fixture.segments();
        assert_eq!(segments.len(), 2);
        for lost in &segments {
            let bytes = std::fs::read(lost).unwrap();
            std::fs::remove_file(lost).unwrap();
            assert_eq!(reason(fixture.open()), HaltReason::SpoolGap);
            std::fs::write(lost, bytes).unwrap();
        }
        assert_eq!(
            lines(&mut fixture.open().unwrap(), &fixture.source),
            ["L1", "L2"]
        );
    }

    #[test]
    fn gc_is_logged_before_the_delete_and_recovery_finishes_an_interrupted_one() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.segment_max = 1;
        two_batches(&fixture, &mut channel);
        let oldest = fixture.segments()[0].clone();
        let bytes = std::fs::read(&oldest).unwrap();
        channel.gc_oldest_segment(&fixture.source).unwrap();
        assert_eq!(channel.ledger().gc_through(&fixture.source), Some(3));
        std::fs::write(&oldest, bytes).unwrap();
        let mut reopened = fixture.open().unwrap();
        assert!(!oldest.exists());
        assert_eq!(lines(&mut reopened, &fixture.source), ["L2"]);
    }

    #[test]
    fn a_header_only_segment_is_collected_without_a_gc_entry() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.segment_max = 1;
        let mut capture = two_batches(&fixture, &mut channel);
        // A crash between a segment header and its first frame leaves a segment with no frames.
        let header = SegmentHeader {
            source_id: fixture.source.clone(),
            start_offset: 6,
            identity_version: IDENTITY_VERSION,
            body_copy: None,
        };
        let name = format!("{}-{:020}.seg", source_key(&fixture.source), 6);
        let mut line = serde_json::to_vec(&header).unwrap();
        line.push(b'\n');
        fs::write(fixture.channel_dir().join(SPOOL_DIR).join(name), line).unwrap();
        let mut channel = fixture.open().unwrap();
        assert_eq!(channel.retained_segments(&fixture.source), 3);
        for _ in 0..3 {
            channel.gc_oldest_segment(&fixture.source).unwrap();
        }
        assert_eq!(
            channel.ledger().gc_segments(&fixture.source),
            [(0, 3), (3, 6)]
        );
        assert_eq!(channel.ledger().violation(), None);
        assert!(fixture.segments().is_empty());
        fixture.grow(b"L3\n");
        let (batch, hash) = poll(&mut capture);
        channel.append_spool(&batch, &hash).unwrap();
        assert_eq!(lines(&mut fixture.open().unwrap(), &fixture.source), ["L3"]);
    }

    fn set_version(segment: &Path, version: u32) {
        let bytes = fs::read(segment).unwrap();
        let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_slice(&bytes[..split]).unwrap();
        header["identity_version"] = version.into();
        let mut rewritten = serde_json::to_vec(&header).unwrap();
        rewritten.extend_from_slice(&bytes[split..]);
        fs::write(segment, rewritten).unwrap();
    }

    fn version(segment: &Path) -> u32 {
        let mut line = Vec::new();
        let mut reader = BufReader::new(File::open(segment).unwrap());
        reader.read_until(b'\n', &mut line).unwrap();
        serde_json::from_slice::<SegmentHeader>(&line)
            .unwrap()
            .identity_version
    }

    #[test]
    fn a_v2_spool_recovers_and_the_next_append_rolls_to_a_current_segment() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        let mut capture = two_batches(&fixture, &mut channel);
        let old = fixture.segments()[0].clone();
        for readable in 2..=IDENTITY_VERSION {
            set_version(&old, readable);
            let mut reopened = fixture
                .open()
                .unwrap_or_else(|error| panic!("v{readable}: {error:?}"));
            assert_eq!(lines(&mut reopened, &fixture.source), ["L1", "L2"]);
        }
        set_version(&old, 2);
        let old_bytes = fs::read(&old).unwrap();
        // An older binary that crashed between a segment header and its first frame.
        let header = SegmentHeader {
            source_id: fixture.source.clone(),
            start_offset: 6,
            identity_version: 2,
            body_copy: None,
        };
        let frameless = format!("{}-{:020}.seg", source_key(&fixture.source), 6);
        let mut line = serde_json::to_vec(&header).unwrap();
        line.push(b'\n');
        fs::write(fixture.channel_dir().join(SPOOL_DIR).join(frameless), line).unwrap();
        let mut reopened = fixture.open().unwrap();
        assert_eq!(lines(&mut reopened, &fixture.source), ["L1", "L2"]);
        fixture.grow(b"L3\n");
        let (batch, hash) = poll(&mut capture);
        reopened.append_spool(&batch, &hash).unwrap();
        let segments = fixture.segments();
        assert_eq!(segments.len(), 2);
        assert_eq!(
            fs::read(&old).unwrap(),
            old_bytes,
            "a v2 segment is never rewritten"
        );
        assert_eq!(version(&segments[1]), IDENTITY_VERSION);
        assert_eq!(
            lines(&mut fixture.open().unwrap(), &fixture.source),
            ["L1", "L2", "L3"]
        );
        // Versions only move forward along the spool.
        set_version(&segments[1], 2);
        set_version(&old, 3);
        assert_eq!(reason(fixture.open()), HaltReason::StoreDamage);
        for unknown in [1, IDENTITY_VERSION + 1] {
            set_version(&old, unknown);
            assert_eq!(
                reason(fixture.open()),
                HaltReason::StoreDamage,
                "v{unknown}"
            );
        }
    }

    #[test]
    fn reopening_sweeps_crash_aliases_so_gc_frees_the_segment() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.segment_max = 1;
        two_batches(&fixture, &mut channel);
        let oldest = fixture.segments()[0].clone();
        let alias = PathBuf::from(format!("{}.tmp", oldest.display()));
        fs::hard_link(&oldest, &alias).unwrap();
        let mut reopened = fixture.open().unwrap();
        assert!(!alias.exists());
        reopened.gc_oldest_segment(&fixture.source).unwrap();
        assert!(!oldest.exists() && !alias.exists());
    }

    #[test]
    fn a_gc_entry_outside_the_logged_chain_deletes_nothing_and_halts() {
        let fixture = Fixture::new(b"L1\n", None);
        let mut channel = fixture.open().unwrap();
        channel.segment_max = 1;
        two_batches(&fixture, &mut channel);
        let source = fixture.source.clone();
        let forged = LedgerEntry::SpoolGc {
            source: source.clone(),
            segment_start: 0,
            through: 6,
        };
        assert!(matches!(
            channel.append_ledger(forged),
            Err(StoreError::Rejected(_))
        ));
        let ledger = fixture.channel_dir().join(super::super::LEDGER_FILE);
        let segments = fixture.segments();
        for (segment_start, through) in [(999, 6), (0, 6)] {
            let entry = LedgerEntry::SpoolGc {
                source: source.clone(),
                segment_start,
                through,
            };
            let line = serde_json::json!({ "at": Utc::now(), "entry": entry });
            let saved = fs::read(&ledger).unwrap();
            durable::append_synced(&ledger, format!("{line}\n").as_bytes()).unwrap();
            assert!(
                fixture.open().is_err(),
                "forged GC {segment_start}..{through} opened"
            );
            assert!(segments.iter().all(|segment| segment.exists()));
            fs::write(&ledger, saved).unwrap();
        }
        assert_eq!(lines(&mut fixture.open().unwrap(), &source), ["L1", "L2"]);
    }
}
