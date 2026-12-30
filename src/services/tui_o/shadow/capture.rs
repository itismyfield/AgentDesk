pub mod stat;
use stat::Metadata;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::SystemTime;

use super::{CaptureBatch, CaptureOutcome, CaptureSource, CapturedRecord, SourceAnomaly};
use super::{SourceAnomalyKind as Kind, SourceId};

const TAIL_GUARD_BYTES: u64 = 4096;
pub const MAX_PARTIAL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CAPTURED_ROW_BYTES: usize = MAX_PARTIAL_BYTES + super::MAX_READ_BYTES as usize;
const RETAINED_PARTIAL_BYTES: usize = 64 * 1024;

fn release_consumed_partial_capacity(partial: &mut Vec<u8>, consumed: usize) {
    if consumed > 0 && partial.capacity() > RETAINED_PARTIAL_BYTES {
        partial.shrink_to(RETAINED_PARTIAL_BYTES.max(partial.len()));
    }
}

fn report_oversized_record(
    start_offset: u64,
    observed_bytes: usize,
    lf_arrived: bool,
    outcome: &'static str,
) {
    tracing::info!(
        name: "oversized_transcript_record",
        start_offset,
        observed_bytes,
        lf_arrived,
        outcome,
        "[tui_o] oversized transcript record"
    );
}

#[cfg(unix)]
pub fn file_identity(meta: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    let (dev, ino) = (meta.dev(), meta.ino());
    #[cfg(any(test, feature = "test-support"))]
    let dev = renumber::dev(dev, ino);
    (dev, ino)
}

#[cfg(windows)]
pub fn file_identity(meta: &Metadata) -> (u64, u64) {
    meta.identity
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMatch {
    Exact,
    Renumbered,
    Other,
}

impl FileMatch {
    pub(crate) fn between(recorded: (u64, u64), live: (u64, u64)) -> Self {
        match (recorded.1 == live.1, recorded.0 == live.0) {
            (true, true) if cfg!(unix) || live != (0, 0) => Self::Exact,
            (true, false) if cfg!(unix) => Self::Renumbered,
            _ => Self::Other,
        }
    }
}

pub fn file_match(source: &SourceId, (dev, ino): (u64, u64)) -> FileMatch {
    FileMatch::between((source.dev, source.ino), (dev, ino))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub len: u64,
    pub dev: u64,
    pub ino: u64,
    pub modified: SystemTime,
    pub change: (i64, i64),
}

impl Fingerprint {
    pub(crate) fn path_stamp(path: &std::path::Path) -> Option<Option<Fingerprint>> {
        match stat::path(path) {
            Ok(meta) => Some(Some(Fingerprint::of(&meta).ok()?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        }
    }

    pub fn of(meta: &Metadata) -> io::Result<Self> {
        let (dev, ino) = file_identity(meta);
        #[cfg(unix)]
        let change = {
            use std::os::unix::fs::MetadataExt;
            (meta.ctime(), meta.ctime_nsec())
        };
        #[cfg(not(unix))]
        let change = (0, 0);
        Ok(Self {
            len: meta.len(),
            dev,
            ino,
            modified: meta.modified()?,
            change,
        })
    }

    pub fn path(source: &SourceId) -> Result<Self, (Kind, String)> {
        let unreadable = |e: io::Error| (Kind::Unreadable, e.to_string());
        let meta = match stat::path(&source.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(match std::fs::symlink_metadata(&source.path) {
                    Err(entry) if entry.kind() == io::ErrorKind::NotFound => {
                        (Kind::Missing, e.to_string())
                    }
                    Ok(_) => (
                        Kind::Replaced,
                        "pathname entry no longer resolves to the source".into(),
                    ),
                    Err(entry) => unreadable(entry),
                });
            }
            Err(e) => return Err(unreadable(e)),
        };
        if file_match(source, file_identity(&meta)) == FileMatch::Other {
            return Err((Kind::Replaced, "path names a different inode".into()));
        }
        Self::of(&meta).map_err(unreadable)
    }
}

pub fn same_file(a: &SourceId, b: &SourceId) -> bool {
    a.session_id == b.session_id
        && a.path == b.path
        && file_match(a, (b.dev, b.ino)) != FileMatch::Other
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod renumber {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{LazyLock, Mutex};

    static SHIFTED: LazyLock<Mutex<HashMap<(u64, u64), u64>>> = LazyLock::new(Default::default);

    pub(crate) fn dev(dev: u64, ino: u64) -> u64 {
        let shifted = SHIFTED.lock().unwrap_or_else(|e| e.into_inner());
        shifted.get(&(dev, ino)).map_or(dev, |shift| dev ^ shift)
    }

    pub fn shift(path: &Path, shift: u64) -> Guard {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).unwrap();
        let key = (meta.dev(), meta.ino());
        SHIFTED.lock().unwrap().insert(key, shift);
        Guard(key)
    }

    pub struct Guard((u64, u64));

    impl Drop for Guard {
        fn drop(&mut self) {
            SHIFTED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.0);
        }
    }
}

pub struct SourceCapture {
    source: SourceId,
    file: File,
    opened: (u64, u64),
    captured_through: u64,
    verified_open: Option<Fingerprint>,
    last_poll: Option<Fingerprint>,
    prefix: Sha256,
    partial: Vec<u8>,
    guard: Vec<u8>,
    skip_torn_line: bool,
    halted: Option<SourceAnomaly>,
}

pub(crate) fn read_at(mut file: &File, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes)?;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    self::io_trace::record_source(file, "source_capture", bytes.len() as u64);
    #[cfg(any(test, feature = "test-support"))]
    self::io_trace::record(offset, bytes.len() as u64, false);
    Ok(bytes)
}

pub(crate) trait PrefixConsumer {
    fn prefix_bytes(&mut self, bytes: &[u8]);
}
impl PrefixConsumer for () {
    fn prefix_bytes(&mut self, _bytes: &[u8]) {}
}

fn hash_prefix(file: &File, len: u64) -> io::Result<(Sha256, Vec<u8>)> {
    hash_prefix_into(file, len, &mut ())
}

pub(crate) fn hash_prefix_into(
    file: &File,
    len: u64,
    consumer: &mut dyn PrefixConsumer,
) -> io::Result<(Sha256, Vec<u8>)> {
    hash_range_into(file, 0, len, Sha256::new(), consumer)
}

fn hash_range_into(
    mut file: &File,
    start: u64,
    end: u64,
    mut hasher: Sha256,
    consumer: &mut dyn PrefixConsumer,
) -> io::Result<(Sha256, Vec<u8>)> {
    struct HashPass<'f, 'c> {
        reader: io::Take<&'f File>,
        consumer: &'c mut dyn PrefixConsumer,
    }
    impl Read for HashPass<'_, '_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            let count = self.reader.read(bytes)?;
            self.consumer.prefix_bytes(&bytes[..count]);
            Ok(count)
        }
    }
    file.seek(SeekFrom::Start(start))?;
    let len = end - start;
    let copied = io::copy(
        &mut HashPass {
            reader: file.take(len),
            consumer,
        },
        &mut hasher,
    )?;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    self::io_trace::record_source(file, "source_prefix", copied);
    #[cfg(any(test, feature = "test-support"))]
    self::io_trace::record(start, copied, true);
    if copied < len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let guard_len = end.min(TAIL_GUARD_BYTES);
    Ok((hasher, read_at(file, end - guard_len, guard_len)?))
}

pub(crate) struct VerifiedPrefix {
    stamp: Fingerprint,
    through: u64,
    digest: Sha256,
    guard: Vec<u8>,
}

impl VerifiedPrefix {
    pub(crate) fn stamp(&self) -> &Fingerprint {
        &self.stamp
    }

    pub(crate) fn matches(&self, stamp: &Fingerprint, through: u64, hash: &str) -> bool {
        self.through == through
            && &self.stamp == stamp
            && hex::encode(self.digest.clone().finalize()) == hash
    }

    pub(crate) fn read<T: PrefixConsumer>(
        source: &SourceId,
        through: u64,
        hash: &str,
        cached: Option<(Self, T)>,
        fresh: impl FnOnce() -> T,
    ) -> Option<(Self, T)> {
        let stamp = Fingerprint::path(source).ok()?;
        if stamp.len < through {
            return None;
        }
        if let Some((held, mut consumer)) = cached
            && held.through <= through
            && (held.stamp == stamp
                || (held.stamp.dev == stamp.dev
                    && held.stamp.ino == stamp.ino
                    && held.stamp.len < stamp.len))
        {
            if held.matches(&stamp, through, hash) {
                return Some((held, consumer));
            }
            let file = File::open(&source.path).ok()?;
            let guard_len = held.guard.len() as u64;
            if Fingerprint::of(&stat::file(&file).ok()?).ok()? == stamp
                && (held.stamp == stamp
                    || read_at(&file, held.through - guard_len, guard_len).ok()? == held.guard)
            {
                let (digest, guard) =
                    hash_range_into(&file, held.through, through, held.digest, &mut consumer)
                        .ok()?;
                if hex::encode(digest.clone().finalize()) == hash
                    && Fingerprint::path(source).ok()? == stamp
                {
                    return Some((
                        Self {
                            stamp,
                            through,
                            digest,
                            guard,
                        },
                        consumer,
                    ));
                }
            }
        }
        let (capture, consumer) =
            SourceCapture::reopen_with_prefix(source.clone(), through, hash, fresh()).ok()?;
        if capture.verified_open.as_ref() != Some(&stamp)
            || Fingerprint::path(source).ok()? != stamp
        {
            return None;
        }
        Some((
            Self {
                stamp,
                through,
                digest: capture.prefix,
                guard: capture.guard,
            },
            consumer,
        ))
    }
}

pub(crate) fn update_guard(guard: &mut Vec<u8>, chunk: &[u8]) {
    let limit = TAIL_GUARD_BYTES as usize;
    let tail = &chunk[chunk.len().saturating_sub(limit)..];
    guard.drain(..guard.len().saturating_sub(limit - tail.len()));
    let needed = guard.len() + tail.len();
    if needed > guard.capacity() {
        guard.reserve_exact(needed.next_power_of_two().min(limit) - guard.len());
    } else if guard.capacity() > limit {
        guard.shrink_to(limit);
    }
    guard.extend_from_slice(tail);
}

impl CapturedRecord {
    pub(crate) fn physical(&self) -> bool {
        self.end.checked_sub(self.start) == Some(self.line.len() as u64)
    }

    pub(crate) fn hash_into(&self, prefix: &mut Option<Sha256>, through: &mut u64) {
        if *through != self.start {
            *prefix = None;
        }
        if let Some(hash) = prefix {
            hash.update(&self.line);
            if !self.physical() {
                hash.update(b"\n");
            }
        }
        *through = self.end;
    }
}

pub(super) fn take_tail(
    file: &File,
    start: &mut u64,
    partial: &mut Vec<u8>,
    snapshot: &Fingerprint,
) -> io::Result<CapturedRecord> {
    let end = *start + partial.len() as u64;
    if partial.is_empty()
        || end > snapshot.len
        || read_at(file, *start, partial.len() as u64)? != *partial
        || Fingerprint::of(&stat::file(file)?)? != *snapshot
    {
        return Err(io::Error::other("physical transcript range changed"));
    }
    Ok(CapturedRecord {
        start: std::mem::replace(start, end),
        end,
        line: std::mem::take(partial),
    })
}

impl SourceCapture {
    pub fn open(source: SourceId, start_offset: u64) -> io::Result<Self> {
        let file = File::open(&source.path)?;
        let meta = stat::file(&file)?;
        let replaced = file_match(&source, file_identity(&meta)) == FileMatch::Other;
        if replaced || start_offset > meta.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::opened(source, file, &meta, start_offset)
    }

    pub(crate) fn from_snapshot(source: SourceId, file: File, end: u64) -> io::Result<Self> {
        let meta = stat::file(&file)?;
        if !meta.is_file()
            || file_match(&source, file_identity(&meta)) != FileMatch::Exact
            || meta.len() < end
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Self::opened(source, file, &meta, 0)
    }

    pub fn reopen(source: SourceId, through: u64, prefix_hash: &str) -> io::Result<Self> {
        Self::reopen_with_prefix(source, through, prefix_hash, ()).map(|(capture, _)| capture)
    }

    pub(crate) fn reopen_with_prefix<T: PrefixConsumer>(
        source: SourceId,
        through: u64,
        prefix_hash: &str,
        mut consumer: T,
    ) -> io::Result<(Self, T)> {
        let invalid = |detail: String| io::Error::new(io::ErrorKind::InvalidInput, detail);
        let file = File::open(&source.path)?;
        let meta = stat::file(&file)?;
        let (dev, ino) = file_identity(&meta);
        if file_match(&source, (dev, ino)) == FileMatch::Other {
            let detail = format!("source replaced: inode {ino}, cursor names {}", source.ino);
            return Err(invalid(detail));
        }
        if through > meta.len() {
            let detail = format!("source holds {} bytes, cursor at {through}", meta.len());
            return Err(invalid(detail));
        }
        let renumbered = dev != source.dev;
        let mut before = Fingerprint::of(&meta)?;
        let mut opened = Self::opened_with_prefix(source, file, &meta, through, &mut consumer)?;
        let changed = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "source bytes before the cursor changed",
            )
        };
        if opened.prefix_hash() != prefix_hash {
            return Err(changed());
        }
        let mut after = opened.fingerprint()?;
        if after != before && (after.dev, after.ino) == opened.opened && after.len == before.len {
            before = after;
            if !opened.verify_prefix()? {
                return Err(changed());
            }
            after = opened.fingerprint()?;
        }
        if (after.dev, after.ino) != opened.opened || (after != before && after.len <= before.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "source metadata changed during prefix validation",
            ));
        }
        opened.verified_open = (after == before).then_some(before);
        if renumbered {
            let (path, old_dev) = (opened.source.path.display(), opened.source.dev);
            tracing::info!(%path, old_dev, new_dev = dev, "[tui_o] source volume renumbered");
        }
        Ok((opened, consumer))
    }

    fn opened(source: SourceId, file: File, meta: &Metadata, start: u64) -> io::Result<Self> {
        Self::opened_with_prefix(source, file, meta, start, &mut ())
    }

    fn opened_with_prefix(
        source: SourceId,
        file: File,
        meta: &Metadata,
        start: u64,
        consumer: &mut dyn PrefixConsumer,
    ) -> io::Result<Self> {
        let (prefix, guard) = hash_prefix_into(&file, start, consumer)?;
        Ok(Self {
            skip_torn_line: guard.last().is_some_and(|byte| *byte != b'\n'),
            source,
            file,
            opened: file_identity(meta),
            captured_through: start,
            verified_open: None,
            last_poll: None,
            prefix,
            partial: Vec::new(),
            guard,
            halted: None,
        })
    }

    pub(crate) fn take_tail(&mut self, snapshot: &Fingerprint) -> io::Result<CapturedRecord> {
        let record = take_tail(
            &self.file,
            &mut self.captured_through,
            &mut self.partial,
            snapshot,
        )?;
        self.prefix.update(&record.line);
        self.skip_torn_line = false;
        Ok(record)
    }

    pub fn captured_through(&self) -> u64 {
        self.captured_through
    }

    pub fn read_through(&self) -> u64 {
        self.captured_through + self.partial.len() as u64
    }

    pub(crate) fn tail(&self) -> &[u8] {
        &self.partial
    }

    pub fn prefix_hash(&self) -> String {
        hex::encode(self.prefix.clone().finalize())
    }

    pub fn file_len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub fn verify_prefix(&self) -> io::Result<bool> {
        let (disk, _) = hash_prefix(&self.file, self.captured_through)?;
        Ok(hex::encode(disk.finalize()) == self.prefix_hash())
    }

    pub fn fingerprint(&self) -> io::Result<Fingerprint> {
        Fingerprint::of(&stat::file(&self.file)?)
    }

    pub(crate) fn validate_retained_prefix(&self, through: u64, hash: &str) -> io::Result<u64> {
        let before = self.fingerprint()?;
        if before.len < through
            || (before.dev, before.ino) != self.opened
            || self.captured_through != through
            || self.prefix_hash() != hash
            || !self.verify_prefix()?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "retained prefix changed",
            ));
        }
        let after = self.fingerprint()?;
        if (after.dev, after.ino) != self.opened || (after != before && after.len <= before.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "retained prefix changed",
            ));
        }
        Ok(after.len)
    }

    fn reopened_stamp(&self, through: u64, eof_hash: Option<&str>) -> io::Result<Fingerprint> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "source changed during restore");
        let fd = self.fingerprint()?;
        if let Some(before) = &self.verified_open
            && &fd != before
            && fd.len <= before.len
        {
            let hash = eof_hash.ok_or_else(invalid)?;
            if before.len != through || self.verify_eof(through, hash)? != fd {
                return Err(invalid());
            }
        }
        let path = Fingerprint::path(&self.source).map_err(|_| invalid())?;
        if fd.len < through
            || path.len < fd.len
            || (path.len == fd.len && path != fd)
            || self.captured_through != through
            || (fd.dev, fd.ino) != self.opened
            || (path.dev, path.ino) != self.opened
        {
            return Err(invalid());
        }
        Ok(path)
    }

    pub(crate) fn reopened_len(&self, through: u64) -> io::Result<u64> {
        self.reopened_stamp(through, None).map(|path| path.len)
    }

    pub(crate) fn reopened_eof(&self, through: u64, hash: &str) -> io::Result<Option<Fingerprint>> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "source changed during restore");
        if self.read_through() != through || self.prefix_hash() != hash {
            return Err(invalid());
        }
        let path = self.reopened_stamp(through, Some(hash))?;
        if path.len > through {
            return Ok(None);
        }
        if self.verified_open.is_none() {
            return Err(invalid());
        }
        Ok(Some(path))
    }

    pub fn verify_eof(&self, through: u64, hash: &str) -> io::Result<Fingerprint> {
        let invalid = |detail| io::Error::new(io::ErrorKind::InvalidData, detail);
        if self.captured_through != through
            || self.read_through() != through
            || self.prefix_hash() != hash
        {
            return Err(invalid("capture differs from the drained durable cursor"));
        }
        let before = self.fingerprint()?;
        if before.len != through
            || (before.dev, before.ino) != self.opened
            || !self.verify_prefix()?
        {
            return Err(invalid("open source is not at its verified EOF"));
        }
        if before != self.fingerprint()? {
            return Err(invalid("metadata changed during EOF validation"));
        }
        Ok(before)
    }

    pub(crate) async fn poll_checked(&mut self, max_bytes: u64) -> CaptureOutcome {
        let Ok(stamp) = Fingerprint::path(&self.source) else {
            return self.poll(max_bytes);
        };
        if self.halted.is_none()
            && (stamp.dev, stamp.ino) == self.opened
            && let Some(before) = self.last_poll.as_ref().or(self.verified_open.as_ref())
        {
            if before == &stamp && self.read_through() == stamp.len {
                return CaptureOutcome::Batch(CaptureBatch {
                    source: self.source.clone(),
                    captured_through: self.captured_through,
                    records: Vec::new(),
                });
            }
            if before != &stamp && self.read_through() <= stamp.len && stamp.len <= before.len {
                let mut digest = self.prefix.clone();
                let tail = self.partial.clone();
                let through = self.read_through();
                let source = self.source.clone();
                let verified = tokio::task::spawn_blocking(move || {
                    digest.update(tail);
                    Self::reopen(source, through, &hex::encode(digest.finalize()))
                })
                .await;
                match verified {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                        return self.halt(Kind::PrefixMismatch, error.to_string());
                    }
                    Ok(Err(error)) => return self.halt(Kind::Unreadable, error.to_string()),
                    Err(error) => return self.halt(Kind::Unreadable, error.to_string()),
                }
            }
        }
        let result = self.poll(max_bytes);
        if matches!(result, CaptureOutcome::Batch(_)) {
            self.last_poll = Some(stamp);
        }
        result
    }

    fn halt(&mut self, kind: Kind, detail: String) -> CaptureOutcome {
        let anomaly = SourceAnomaly {
            source: self.source.clone(),
            kind,
            captured_through: self.captured_through,
            detail,
        };
        self.halted = Some(anomaly.clone());
        CaptureOutcome::Anomaly(anomaly)
    }

    fn poll_inner(&mut self, max_bytes: u64) -> Result<CaptureBatch, (Kind, String)> {
        let io_err = |error: io::Error| (Kind::Unreadable, error.to_string());
        let len = self.file.metadata().map_err(io_err)?.len();
        let path = Fingerprint::path(&self.source)?;
        if (path.dev, path.ino) != self.opened {
            return Err((Kind::Replaced, "path no longer names the open file".into()));
        }
        let cursor = self.captured_through + self.partial.len() as u64;
        if len < cursor {
            return Err((Kind::Shrunk, format!("len {len} < cursor {cursor}")));
        }
        let guard_len = self.guard.len() as u64;
        if read_at(&self.file, cursor - guard_len, guard_len).map_err(io_err)? != self.guard {
            return Err((
                Kind::PrefixMismatch,
                "bytes behind the cursor changed".into(),
            ));
        }
        let chunk = read_at(&self.file, cursor, (len - cursor).min(max_bytes)).map_err(io_err)?;
        if self.file.metadata().map_err(io_err)?.len() < cursor + chunk.len() as u64 {
            return Err((Kind::Shrunk, "shrank during read".into()));
        }
        let last_newline = chunk.iter().rposition(|b| *b == b'\n');
        let rest = last_newline.map_or(self.partial.len() + chunk.len(), |at| chunk.len() - at - 1);
        if rest > MAX_PARTIAL_BYTES {
            let start = last_newline.map_or(self.captured_through, |at| cursor + at as u64 + 1);
            report_oversized_record(start, rest, false, "halted");
            return Err((
                Kind::Oversized,
                format!("record without newline passed {rest} bytes"),
            ));
        }
        if last_newline.is_some() && !self.partial.is_empty() {
            let disk = read_at(&self.file, self.captured_through, self.partial.len() as u64);
            if disk.map_err(io_err)? != self.partial {
                return Err((Kind::PrefixMismatch, "buffered partial line changed".into()));
            }
        }
        update_guard(&mut self.guard, &chunk);
        let mut search = self.partial.len();
        self.partial.extend_from_slice(&chunk);
        let (mut records, mut consumed) = (Vec::new(), 0);
        while let Some(pos) = self.partial[search..].iter().position(|b| *b == b'\n') {
            let line = &self.partial[consumed..search + pos + 1];
            let start = self.captured_through + consumed as u64;
            self.prefix.update(line);
            (consumed, search) = (search + pos + 1, search + pos + 1);
            if !std::mem::take(&mut self.skip_torn_line) {
                let (end, line) = (start + line.len() as u64, line[..line.len() - 1].to_vec());
                if line.len() > MAX_PARTIAL_BYTES {
                    report_oversized_record(start, line.len(), true, "captured");
                }
                records.push(CapturedRecord { start, end, line });
            }
        }
        self.partial.drain(..consumed);
        release_consumed_partial_capacity(&mut self.partial, consumed);
        self.captured_through += consumed as u64;
        let (source, captured_through) = (self.source.clone(), self.captured_through);
        Ok(CaptureBatch {
            source,
            records,
            captured_through,
        })
    }
}

impl CaptureSource for SourceCapture {
    fn source(&self) -> &SourceId {
        &self.source
    }

    fn poll(&mut self, max_bytes: u64) -> CaptureOutcome {
        if let Some(anomaly) = &self.halted {
            return CaptureOutcome::Anomaly(anomaly.clone());
        }
        let (kind, detail) = match self.poll_inner(max_bytes) {
            Ok(batch) => return CaptureOutcome::Batch(batch),
            Err(failure) => failure,
        };
        self.halt(kind, detail)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_READ_BYTES as MAX, binding_reader::source_id_for};
    use super::*;

    use std::path::PathBuf;

    const FIXTURE: &[u8] =
        include_bytes!("../../../../tests/fixtures/tui_o_shadow/capture_growth.jsonl");

    fn open_fixture(start: u64) -> (tempfile::TempDir, PathBuf, SourceCapture) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, FIXTURE).unwrap();
        let capture = SourceCapture::open(source_id_for("s", &path).unwrap(), start).unwrap();
        (dir, path, capture)
    }

    #[test]
    fn reopened_eof_reuses_the_verified_fd_and_rejects_changed_source() {
        let (_dir, path, original) = open_fixture(0);
        let end = FIXTURE.len() as u64;
        let hash = hex::encode(Sha256::digest(FIXTURE));
        let source = original.source.clone();
        let reopened = SourceCapture::reopen(source, end, &hash).unwrap();
        let verified = reopened.verified_open.as_ref().unwrap();
        assert_eq!(
            reopened.reopened_eof(end, &hash).unwrap().as_ref(),
            Some(verified)
        );
        assert_eq!(
            reopened.reopened_eof(end, &hash).unwrap().as_ref(),
            Some(verified)
        );

        let mut changed = FIXTURE.to_vec();
        changed[0] ^= 1;
        std::fs::write(&path, changed).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(verified.modified - std::time::Duration::from_secs(1)),
            )
            .unwrap();
        let same_len_changed = Fingerprint::path(&reopened.source).unwrap();
        assert_eq!(same_len_changed.len, end);
        assert_ne!(&same_len_changed, verified);
        assert!(reopened.reopened_eof(end, &hash).is_err());
    }

    struct TouchPrefix {
        file: Option<File>,
        rewrite: bool,
    }

    impl PrefixConsumer for TouchPrefix {
        fn prefix_bytes(&mut self, _: &[u8]) {
            use std::io::Write;

            if let Some(mut file) = self.file.take() {
                let modified = file.metadata().unwrap().modified().unwrap();
                if self.rewrite {
                    file.write_all(&[FIXTURE[0] ^ 1]).unwrap();
                }
                file.set_modified(modified - std::time::Duration::from_secs(1))
                    .unwrap();
            }
        }
    }

    #[test]
    fn modified_during_prefix_read_allows_later_append_once() {
        use std::io::Write;

        let (_dir, path, original) = open_fixture(0);
        let end = FIXTURE.len() as u64;
        let hash = hex::encode(Sha256::digest(FIXTURE));
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let touch = TouchPrefix {
            file: Some(file.try_clone().unwrap()),
            rewrite: false,
        };
        let (mut capture, _) =
            SourceCapture::reopen_with_prefix(original.source, end, &hash, touch).unwrap();
        file.write_all(b"tail\n").unwrap();
        assert_eq!(capture.reopened_eof(end, &hash).unwrap(), None);
        let records = poll(&mut capture, MAX).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].line, b"tail");
        assert!(poll(&mut capture, MAX).unwrap().is_empty());
    }

    #[test]
    fn same_length_rewrite_during_prefix_read_is_rejected() {
        let (_dir, path, original) = open_fixture(0);
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let hash = hex::encode(Sha256::digest(FIXTURE));
        let rewrite = TouchPrefix {
            file: Some(file),
            rewrite: true,
        };
        let result = SourceCapture::reopen_with_prefix(
            original.source,
            FIXTURE.len() as u64,
            &hash,
            rewrite,
        );
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    }

    #[test]
    fn appending_during_prefix_read_keeps_reopen_without_certifying_eof() {
        use std::io::Write;

        struct Append(Option<File>);
        impl PrefixConsumer for Append {
            fn prefix_bytes(&mut self, _: &[u8]) {
                if let Some(mut file) = self.0.take() {
                    file.write_all(b"tail\n").unwrap();
                }
            }
        }
        let (dir, path, original) = open_fixture(0);
        let end = FIXTURE.len() as u64;
        let hash = hex::encode(Sha256::digest(FIXTURE));
        let file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let (mut capture, _) =
            SourceCapture::reopen_with_prefix(original.source, end, &hash, Append(Some(file)))
                .unwrap();
        assert_eq!(capture.reopened_len(end).unwrap(), end + 5);
        assert_eq!(capture.reopened_eof(end, &hash).unwrap(), None);
        assert_eq!(poll(&mut capture, MAX).unwrap()[0].line, b"tail");
        drop(dir);
    }

    #[test]
    fn append_then_modified_during_prefix_validation_keeps_reopen() {
        use std::io::Write;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct AppendThenTouch(Option<File>, Arc<AtomicBool>);
        impl PrefixConsumer for AppendThenTouch {
            fn prefix_bytes(&mut self, _: &[u8]) {
                if let Some(mut file) = self.0.take() {
                    file.write_all(b"tail\n").unwrap();
                    let modified = file.metadata().unwrap().modified().unwrap();
                    let stop = self.1.clone();
                    std::thread::spawn(move || {
                        let mut micros = 0;
                        while !stop.load(Ordering::Relaxed) {
                            micros += 1;
                            file.set_modified(modified - std::time::Duration::from_micros(micros))
                                .unwrap();
                        }
                    });
                }
            }
        }
        let (_dir, path, original) = open_fixture(0);
        let body = b"row\n".repeat(2 * 1024 * 1024);
        std::fs::write(&path, &body).unwrap();
        let end = body.len() as u64;
        let hash = hex::encode(Sha256::digest(&body));
        let file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = AppendThenTouch(Some(file), stop.clone());
        let result = SourceCapture::reopen_with_prefix(original.source, end, &hash, consumer);
        stop.store(true, Ordering::Relaxed);
        let (mut capture, _) = result.unwrap_or_else(|error| panic!("{error}"));
        let records = poll(&mut capture, MAX).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].line, b"tail");
    }

    fn poll(capture: &mut SourceCapture, max: u64) -> Result<Vec<CapturedRecord>, Kind> {
        match capture.poll(max) {
            CaptureOutcome::Batch(batch) => Ok(batch.records),
            CaptureOutcome::Anomaly(anomaly) => Err(anomaly.kind),
        }
    }

    fn line_ends() -> Vec<u64> {
        let newlines = FIXTURE.iter().enumerate().filter(|(_, b)| **b == b'\n');
        newlines.map(|(i, _)| i as u64 + 1).collect()
    }

    #[test]
    fn capture_guard_retains_only_the_exact_cursor_tail() {
        let limit = TAIL_GUARD_BYTES as usize;
        let sizes = [17, limit - 18, 2, limit, 64 * limit + 3, 19, 0];
        let bytes: Vec<_> = (0..sizes.iter().sum::<usize>())
            .map(|i| b'!' + (i % 89) as u8)
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("guard.jsonl");
        std::fs::write(&path, &bytes).unwrap();
        let mut capture = SourceCapture::open(source_id_for("s", &path).unwrap(), 0).unwrap();
        let mut cursor = 0;
        for size in sizes {
            if size == 0 {
                capture.guard.reserve_exact(limit);
            }
            assert!(poll(&mut capture, size as u64).unwrap().is_empty());
            cursor += size;
            assert_eq!(capture.guard, bytes[cursor.saturating_sub(limit)..cursor]);
            assert!(capture.guard.capacity() <= limit);
        }
    }

    #[test]
    fn writer_capture_releases_completed_large_partial_capacity() {
        use std::io::Write;

        let start = FIXTURE.len() as u64;
        let (_dir, path, mut capture) = open_fixture(start);
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        let mut completed = vec![b'x'; (MAX + MAX / 2) as usize];
        completed.push(b'\n');
        file.write_all(&completed).unwrap();
        file.write_all(b"tail").unwrap();

        let take = |capture: &mut SourceCapture| match capture.poll(MAX) {
            CaptureOutcome::Batch(batch) => batch,
            CaptureOutcome::Anomaly(anomaly) => panic!("unexpected anomaly: {anomaly:?}"),
        };
        assert!(take(&mut capture).records.is_empty());
        assert_eq!(capture.read_through(), start + MAX);

        let batch = take(&mut capture);
        let end = start + completed.len() as u64;
        let [record] = batch.records.as_slice() else {
            panic!("expected one large record");
        };
        assert_eq!((record.start, record.end), (start, end));
        assert_eq!(record.line, completed[..completed.len() - 1]);
        assert_eq!(batch.captured_through, end);
        assert_eq!(capture.tail(), b"tail");
        let mut prefix = Sha256::new();
        prefix.update(FIXTURE);
        prefix.update(&completed);
        let hash = capture.prefix_hash();
        assert_eq!(hash, hex::encode(prefix.finalize()));
        let retained = capture.partial.capacity();
        println!("SourceCapture.partial after completed row: {retained} bytes");

        let mut reopened = SourceCapture::reopen(batch.source, end, &hash).unwrap();
        file.write_all(b"-end\n").unwrap();
        let tail = take(&mut capture);
        assert_eq!(
            tail.records,
            [CapturedRecord {
                start: end,
                end: end + 9,
                line: b"tail-end".to_vec(),
            }]
        );
        assert_eq!(tail.captured_through, end + 9);
        assert_eq!(tail, take(&mut reopened));
        assert_eq!(capture.prefix_hash(), reopened.prefix_hash());
        assert!(
            retained <= 64 * 1024,
            "retained partial capacity {retained} bytes"
        );
    }

    #[test]
    fn capture_reports_oversized_record_outcomes() {
        use std::collections::BTreeMap;
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::prelude::*;

        #[derive(Default)]
        struct Fields(BTreeMap<&'static str, String>);

        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name(), format!("{value:?}"));
            }
        }

        #[derive(Clone, Default)]
        struct Reports(Arc<Mutex<Vec<BTreeMap<&'static str, String>>>>);

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Reports {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if event.metadata().name() == "oversized_transcript_record" {
                    assert_eq!(*event.metadata().level(), tracing::Level::INFO);
                    let mut fields = Fields::default();
                    event.record(&mut fields);
                    fields.0.remove("message");
                    self.0.lock().unwrap().push(fields.0);
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let prefix = b"previous\n";
        let start = prefix.len() as u64;
        let row_bytes = MAX_PARTIAL_BYTES + 1;
        let chunk = vec![b'a'; MAX as usize];
        let reports = Reports::default();
        let subscriber = tracing_subscriber::registry().with(reports.clone());
        tracing::subscriber::with_default(subscriber, || {
            for (name, suffix) in [("complete", &b"a\n"[..]), ("partial", &b"a"[..])] {
                let path = dir.path().join(name);
                let mut file = File::create(&path).unwrap();
                file.write_all(prefix).unwrap();
                let mut capture =
                    SourceCapture::open(source_id_for(name, &path).unwrap(), 0).unwrap();
                assert_eq!(poll(&mut capture, MAX).unwrap().len(), 1);
                for _ in 0..MAX_PARTIAL_BYTES as u64 / MAX {
                    file.write_all(&chunk).unwrap();
                    assert!(poll(&mut capture, MAX).unwrap().is_empty());
                }
                file.write_all(suffix).unwrap();
                if suffix.ends_with(b"\n") {
                    let records = poll(&mut capture, MAX).unwrap();
                    let [record] = records.as_slice() else {
                        panic!("expected one oversized captured record");
                    };
                    assert_eq!(record.start, start);
                    assert_eq!(record.end, start + row_bytes as u64 + 1);
                    assert_eq!(record.line.len(), row_bytes);
                    assert!(poll(&mut capture, MAX).unwrap().is_empty());
                } else {
                    assert_eq!(poll(&mut capture, MAX), Err(Kind::Oversized));
                    assert_eq!(poll(&mut capture, MAX), Err(Kind::Oversized));
                }
            }
        });

        let event = |lf_arrived: bool, outcome: &str| {
            BTreeMap::from([
                ("start_offset", start.to_string()),
                ("observed_bytes", row_bytes.to_string()),
                ("lf_arrived", lf_arrived.to_string()),
                ("outcome", format!("{outcome:?}")),
            ])
        };
        assert_eq!(
            *reports.0.lock().unwrap(),
            [event(true, "captured"), event(false, "halted")],
        );
    }

    #[test]
    fn observation_releases_large_completed_line_buffer() {
        use super::observation::ObservationCapture;
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("o.jsonl");
        let mut file = File::create(&path).unwrap();
        let big = MAX as usize + MAX as usize / 2;
        file.write_all(&vec![b'x'; big]).unwrap();
        file.write_all(b"\ntail").unwrap();
        let mut capture = ObservationCapture::open(source_id_for("o", &path).unwrap(), 0).unwrap();
        let take = |capture: &mut ObservationCapture| match capture.poll(MAX) {
            CaptureOutcome::Batch(batch) => batch.records,
            CaptureOutcome::Anomaly(anomaly) => panic!("anomaly {:?}", anomaly.kind),
        };
        assert!(take(&mut capture).is_empty());
        let records = take(&mut capture);
        assert_eq!(records.len(), 1);
        assert_eq!((records[0].start, records[0].end), (0, big as u64 + 1));
        assert_eq!(records[0].line.len(), big);
        let retained = capture.partial.capacity();
        assert!(
            retained <= 64 * 1024,
            "retained partial capacity {retained}"
        );
        file.write_all(b"-end\n").unwrap();
        let records = take(&mut capture);
        assert_eq!(records.len(), 1);
        let tail_start = big as u64 + 1;
        assert_eq!(
            (records[0].start, records[0].end),
            (tail_start, tail_start + 9)
        );
        assert_eq!(records[0].line, b"tail-end");
        assert_eq!(capture.captured_through(), tail_start + 9);
    }

    #[cfg(unix)]
    #[test]
    fn open_refuses_a_new_inode_at_the_path_but_takes_a_renumbered_dev() {
        let (dir, path, _held) = open_fixture(0);
        let source = source_id_for("s", &path).unwrap();
        let aside = dir.path().join("aside.jsonl");
        std::fs::rename(&path, &aside).unwrap();
        std::fs::copy(&aside, &path).unwrap();
        let refused = SourceCapture::open(source.clone(), 0)
            .err()
            .map(|e| e.kind());
        assert_eq!(refused, Some(io::ErrorKind::InvalidInput), "a new inode");
        std::fs::rename(&aside, &path).unwrap();

        let _reboot = renumber::shift(&path, 1 << 40);
        let mut capture = SourceCapture::open(source, 0).unwrap();
        let polled = poll(&mut capture, MAX).map(|records| records.len());
        assert_eq!(polled, Ok(line_ends().len()), "a renumbered dev");
    }
}

pub mod observation;

#[cfg(any(test, feature = "test-support"))]
pub mod io_trace {
    use std::cell::RefCell;
    #[cfg(unix)]
    pub(crate) fn record_source(file: &std::fs::File, tag: &'static str, len: u64) {
        crate::services::codex::source_io::read(file, tag, len);
    }
    thread_local! {
        static READS: RefCell<Vec<(u64, u64, bool)>> = const { RefCell::new(Vec::new()) };
    }
    pub(crate) fn record(start: u64, len: u64, hash: bool) {
        READS.with_borrow_mut(|reads| reads.push((start, start + len, hash)));
    }
    pub fn take() -> Vec<(u64, u64, bool)> {
        READS.with_borrow_mut(std::mem::take)
    }
}
