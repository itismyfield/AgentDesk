//! Bounded, read-only snapshots for delivery observers; never recover or repair the writer store.

use super::{CURSOR_DIR, LEDGER_FILE, OStore, SPOOL_DIR, ledger, not_found, rotation, spool};
use crate::services::tui_o::shadow::{UnitKey, capture};
use serde::de::DeserializeOwned;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::SystemTime,
};
use tokio::time::Instant;

mod streaming;

pub fn json<T: DeserializeOwned>(path: &Path, cap: u64) -> Option<T> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= cap)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
}

#[cfg(any(test, feature = "test-support"))]
pub fn source(root: &Path, channel: u64, path: &Path, file: (u64, u64)) -> Option<spool::Cursor> {
    source_for_turn(
        root,
        channel,
        path,
        file,
        (0, 0),
        Some(crate::services::tui_o::shadow::IDENTITY_VERSION),
        Instant::now(),
    )
    .map(|(cursor, _)| cursor)
}

/// `unspooled_version` is used only when no retained segment intersects the requested range.
pub fn source_for_turn(
    root: &Path,
    channel: u64,
    path: &Path,
    file: (u64, u64),
    range: (u64, u64),
    unspooled_version: Option<u32>,
    deadline: Instant,
) -> Option<(spool::Cursor, u32)> {
    let (dir, _publication, cursor) = source_snapshot(root, channel, path, file, None)?;
    let version = spool::turn_version(&dir, &cursor, range, unspooled_version, deadline)?;
    Some((cursor, version))
}

#[cfg(unix)]
pub fn source_for_live_end(
    root: &Path,
    channel: u64,
    path: &Path,
    file: (u64, u64),
    range: (u64, u64),
    deadline: Instant,
) -> Option<(spool::Cursor, u32)> {
    let (dir, _publication, cursor) =
        source_snapshot(root, channel, path, file, Some((range.0, deadline)))?;
    let version = spool::turn_version(
        &dir,
        &cursor,
        range,
        Some(crate::services::tui_o::shadow::IDENTITY_VERSION),
        deadline,
    )?;
    Some((cursor, version))
}

/// Checks whether a bound source can still be captured when its turn has no readable layout.
pub fn source_cursor(
    root: &Path,
    channel: u64,
    path: &Path,
    file: (u64, u64),
) -> Option<spool::Cursor> {
    source_snapshot(root, channel, path, file, None).map(|(_, _, cursor)| cursor)
}

fn source_snapshot(
    root: &Path,
    channel: u64,
    path: &Path,
    file: (u64, u64),
    initial_at: Option<(u64, Instant)>,
) -> Option<(PathBuf, super::durable::LockedFile, spool::Cursor)> {
    let store = OStore::existing(root)?;
    let dir = store.channel_dir(channel);
    let publication = super::source_refresh::snapshot(&dir).ok()??;
    let init = store.read_init(channel).ok()??;
    let boundary = dir.join(rotation::BOUNDARY_FILE);
    let rotation = if boundary.try_exists().ok()? {
        json::<rotation::Rotation>(&boundary, 1024 * 1024)?.links
    } else {
        Default::default()
    };
    // A reboot may renumber the volume's dev while the writer keeps the source it stored first;
    // like the writer, two stored variants of one file are refused rather than guessed between.
    let mut stored = init
        .sources
        .iter()
        .map(|entry| &entry.source_id)
        .chain(rotation.values().map(|link| &link.source))
        .filter(|s| s.path == path && capture::file_match(s, file) != capture::FileMatch::Other);
    let source = stored.next()?;
    if stored.any(|other| other != source) {
        return None;
    }
    let key = spool::source_key(source);
    let cursor_path = dir.join(CURSOR_DIR).join(format!("{key}.json"));
    let cursor: spool::Cursor = match json(&cursor_path, 64 * 1024) {
        Some(cursor) => cursor,
        None => {
            let (offset, deadline) = initial_at?;
            if !not_found(&cursor_path) {
                return None;
            }
            let mut initialized = init
                .sources
                .iter()
                .filter(|entry| &entry.source_id == source);
            let entry = initialized.next()?;
            if entry.delivery_start != offset || initialized.next().is_some() {
                return None;
            }
            let prefix = format!("{key}-");
            for result in fs::read_dir(dir.join(SPOOL_DIR)).ok()? {
                let name = result.ok()?.file_name();
                if Instant::now() >= deadline
                    || name
                        .to_str()
                        .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".seg"))
                {
                    return None;
                }
            }
            if !not_found(&cursor_path) || Instant::now() >= deadline {
                return None;
            }
            spool::Cursor::from(entry)
        }
    };
    (&cursor.source == source).then_some((dir, publication, cursor))
}

pub fn stamp(root: &Path, channel: u64) -> Option<std::time::SystemTime> {
    let store = OStore::existing(root)?;
    let dir = store.channel_dir(channel);
    let _publication = super::source_refresh::snapshot(&dir).ok()??;
    std::fs::metadata(dir.join(LEDGER_FILE))
        .ok()?
        .modified()
        .ok()
}

// Candidates are scoped to one manifest; they never authorize a writer or replace ledger replay.
#[derive(Clone, Default)]
pub struct LocalEvidence {
    pieces: HashMap<(UnitKey, u32), (u64, ledger::PieceRecord)>,
    confirmations: HashMap<u64, Box<ledger::PostConfirmation>>,
    #[cfg(any(test, feature = "test-support"))]
    pub retained_payload_bytes: usize,
    #[cfg(any(test, feature = "test-support"))]
    pub max_line_bytes: usize,
    /// Ledger lines this observation parsed.
    #[cfg(any(test, feature = "test-support"))]
    pub parsed_lines: usize,
}

impl LocalEvidence {
    pub fn confirmed_post(&self, key: &UnitKey, index: u32, bot_id: u64) -> Option<u64> {
        let (serial, piece) = self.latest_piece(key, index)?;
        let confirmation = self.confirmations.get(&serial)?;
        if !confirmation.matches(serial, piece, bot_id) {
            return None;
        }
        match piece.outcome {
            Some(ledger::PieceOutcome::Posted(id)) => Some(id),
            _ => None,
        }
    }

    pub fn latest_piece(&self, key: &UnitKey, index: u32) -> Option<(u64, &ledger::PieceRecord)> {
        self.pieces
            .get(&(key.clone(), index))
            .map(|(serial, record)| (*serial, record))
    }
}

/// Where a completed observation of a ledger ended; the writer only appends and cuts only its last
/// complete line, so the next observation resumes here while that line reads the same.
#[derive(Clone)]
struct Resume {
    path: PathBuf,
    requested: Vec<(UnitKey, u32)>,
    identity: (u64, u64),
    end: u64,
    modified: SystemTime,
    last: (u64, Vec<u8>),
    next_serial: u64,
    payload_bytes: usize,
    state: LocalEvidence,
}

/// A few concurrent terminal frames per host; each entry holds at most the payload cap.
const RESUME_LIMIT: usize = 8;

static RESUMES: LazyLock<Mutex<Vec<Resume>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// The kept observation `file` still extends: the same file, not shorter, rewritten in place only
/// by growing, with its last complete line unchanged. A file without identity never resumes.
fn resume_point(
    file: &mut File,
    path: &Path,
    requested: &[(UnitKey, u32)],
    meta: &std::fs::Metadata,
) -> Option<Resume> {
    let identity = crate::services::tui_o::shadow::capture::file_identity(meta);
    if identity == (0, 0) {
        return None;
    }
    let kept = (RESUMES.lock().unwrap_or_else(PoisonError::into_inner))
        .iter()
        .find(|kept| kept.path == path && kept.requested == requested)?
        .clone();
    if kept.identity != identity
        || meta.len() < kept.end
        || (meta.len() == kept.end && meta.modified().ok()? != kept.modified)
    {
        return None;
    }
    let (start, line) = &kept.last;
    let mut read = vec![0; line.len()];
    file.seek(SeekFrom::Start(*start)).ok()?;
    file.read_exact(&mut read).ok()?;
    (read == *line).then_some(kept)
}

fn keep(resume: Resume) {
    let mut kept = RESUMES.lock().unwrap_or_else(PoisonError::into_inner);
    kept.retain(|old| old.path != resume.path || old.requested != resume.requested);
    if kept.len() >= RESUME_LIMIT {
        kept.remove(0);
    }
    kept.push(resume);
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static AFTER_SNAPSHOT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub const MAX_REQUESTED_KEYS: usize = 256;
const MAX_REQUESTED_KEY_BYTES: usize = 64 * 1024;

pub fn local(
    root: &Path,
    channel: u64,
    requested: &[(UnitKey, u32)],
    deadline: Instant,
) -> Option<LocalEvidence> {
    let mut found = None;
    if batch_end(requested, 0)? != requested.len() {
        return None;
    }
    local_batches(root, channel, requested, deadline, |_, evidence| {
        found = Some(evidence);
        true
    })?;
    found
}

fn batch_end(requested: &[(UnitKey, u32)], start: usize) -> Option<usize> {
    let mut bytes = 0usize;
    let count = requested[start..]
        .iter()
        .take(MAX_REQUESTED_KEYS)
        .take_while(|(key, _)| {
            bytes = bytes.saturating_add(key.native_key.len());
            bytes <= MAX_REQUESTED_KEY_BYTES
        })
        .count();
    (count > 0).then_some(start + count)
}

pub fn local_batches(
    root: &Path,
    channel: u64,
    requested: &[(UnitKey, u32)],
    deadline: Instant,
    mut visit: impl FnMut(std::ops::Range<usize>, LocalEvidence) -> bool,
) -> Option<()> {
    if requested.is_empty() || Instant::now() >= deadline {
        return None;
    }
    let store = OStore::existing(root)?;
    let dir = store.channel_dir(channel);
    let _publication = super::source_refresh::snapshot(&dir).ok()??;
    store.read_init(channel).ok()??;
    let path = dir.join(LEDGER_FILE);
    let mut file = File::open(&path).ok()?;
    let before = file.metadata().ok()?;
    #[cfg(any(test, feature = "test-support"))]
    AFTER_SNAPSHOT.with(|hook| {
        if let Some(hook) = hook.take() {
            hook();
        }
    });
    let mut start = 0;
    while start < requested.len() {
        let end = batch_end(requested, start)?;
        let range = start..end;
        let evidence = scan_local(
            &mut file,
            &path,
            &before,
            &requested[range.clone()],
            deadline,
        )?;
        if !visit(range, evidence) {
            return None;
        }
        start = end;
    }
    Some(())
}

fn scan_local(
    file: &mut File,
    path: &Path,
    before: &std::fs::Metadata,
    requested: &[(UnitKey, u32)],
    deadline: Instant,
) -> Option<LocalEvidence> {
    const LINE_CAP: usize = 1024 * 1024;
    const PAYLOAD_CAP: usize = 2 * 1024 * 1024;
    let identity = capture::file_identity(before);
    let resumed = resume_point(file, path, requested, before);
    let (start, mut state, mut next_serial, mut payload_bytes, mut last) = match resumed {
        Some(kept) => (
            kept.end,
            kept.state,
            kept.next_serial,
            kept.payload_bytes,
            kept.last,
        ),
        None => (0, LocalEvidence::default(), 0, 0, (0, Vec::new())),
    };
    #[cfg(any(test, feature = "test-support"))]
    {
        state.parsed_lines = 0;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = BufReader::new(file.take(before.len().checked_sub(start)?));
    let mut line = Vec::new();
    // An oversized row is skipped without recording where it ended, so that scan is not kept.
    let mut resumable = true;
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let line_start = before.len() - reader.get_ref().limit() - reader.buffer().len() as u64;
        line.clear();
        let read = reader
            .by_ref()
            .take(LINE_CAP as u64 + 1)
            .read_until(b'\n', &mut line)
            .ok()?;
        if read == 0 {
            break;
        }
        if line.len() > LINE_CAP {
            streaming::notice(std::io::Cursor::new(&line).chain(&mut reader), deadline)?;
            resumable = false;
            continue;
        }
        if line.last() != Some(&b'\n') {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        {
            state.max_line_bytes = state.max_line_bytes.max(line.len());
        }
        let parsed: ledger::LedgerLine = serde_json::from_slice(&line).ok()?;
        #[cfg(any(test, feature = "test-support"))]
        {
            state.parsed_lines += 1;
        }
        last.0 = line_start;
        std::mem::swap(&mut last.1, &mut line);
        match parsed.entry {
            ledger::LedgerEntry::Prepared {
                reply_to: _,
                serial,
                unit_key,
                piece_index,
                payload,
                anchor_id,
                epoch,
                nonce,
                local_retry,
                notice_origin,
                ..
            } => {
                if serial != next_serial {
                    return None;
                }
                next_serial = serial.checked_add(1)?;
                if !requested.contains(&(unit_key.clone(), piece_index)) {
                    continue;
                }
                let key = (unit_key.clone(), piece_index);
                if let Some((previous_serial, previous)) = state.pieces.remove(&key) {
                    state.confirmations.remove(&previous_serial);
                    payload_bytes -= previous.payload.len();
                }
                payload_bytes += payload.len();
                if payload_bytes > PAYLOAD_CAP {
                    return None;
                }
                state.pieces.insert(
                    key,
                    (
                        serial,
                        ledger::PieceRecord {
                            tool_card_members: Vec::new(),
                            unit_key,
                            piece_index,
                            payload,
                            posted_payload_nonblank: false,
                            posted_payload_thinking: false,
                            anchor_id,
                            epoch,
                            prepared_at: parsed.at,
                            outcome: None,
                            nonce,
                            local_retry,
                            notice_origin,
                            outcome_at: None,
                        },
                    ),
                );
            }
            entry => {
                let mut posted_confirmation = None;
                let (serial, outcome) = match entry {
                    ledger::LedgerEntry::Posted {
                        serial,
                        msg_id,
                        confirmation,
                        ..
                    } => {
                        posted_confirmation = confirmation;
                        (serial, ledger::PieceOutcome::Posted(msg_id))
                    }
                    ledger::LedgerEntry::Rejected { serial, status } => {
                        (serial, ledger::PieceOutcome::Rejected(status))
                    }
                    ledger::LedgerEntry::NotFound { serial } => {
                        (serial, ledger::PieceOutcome::NotFound)
                    }
                    ledger::LedgerEntry::NotSent { serial } => {
                        (serial, ledger::PieceOutcome::NotSent)
                    }
                    ledger::LedgerEntry::Ambiguous { serial, .. } => {
                        (serial, ledger::PieceOutcome::Ambiguous(Vec::new()))
                    }
                    ledger::LedgerEntry::Unresolved { serial, .. } => {
                        (serial, ledger::PieceOutcome::Unresolved(String::new()))
                    }
                    ledger::LedgerEntry::ExactEvidence { metadata } if !metadata.supported() => {
                        return None;
                    }
                    _ => continue,
                };
                if serial >= next_serial {
                    return None;
                }
                if let Some((_, record)) = state.pieces.values_mut().find(|(s, _)| *s == serial) {
                    if matches!(record.outcome, Some(ledger::PieceOutcome::Posted(_))) {
                        return None;
                    }
                    record.outcome = Some(outcome);
                    record.outcome_at = Some(parsed.at);
                    if let Some(confirmation) = posted_confirmation
                        .filter(|confirmation| confirmation.matches_piece(serial, record))
                    {
                        state.confirmations.insert(serial, confirmation);
                    }
                }
            }
        }
    }
    let after = std::fs::metadata(path).ok()?;
    if crate::services::tui_o::shadow::capture::file_identity(&after) != identity
        || after.len() < before.len()
        || (after.len() == before.len() && after.modified().ok()? != before.modified().ok()?)
        || Instant::now() >= deadline
    {
        return None;
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        state.retained_payload_bytes = payload_bytes;
    }
    if let (true, Ok(modified)) = (resumable && identity != (0, 0), before.modified()) {
        keep(Resume {
            path: path.to_owned(),
            requested: requested.to_vec(),
            identity,
            end: before.len(),
            modified,
            last,
            next_serial,
            payload_bytes,
            state: state.clone(),
        });
    }
    Some(state)
}

#[cfg(all(test, unix))]
mod tests;
