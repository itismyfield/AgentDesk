use super::{Bound, Digested, Entry, Passive, Path, PathBuf, Registration, Snapshot, slots};
use crate::services::tui_o::store::unlink_synced;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};

pub(super) const PARTITIONS: usize = 64;
pub(super) const PREFIX: &str = "{\"version\":4,";
const MAX_LINE: usize = 64 * 1024 * 1024;
const CHECKPOINT_AFTER: u64 = 256;
const ROWS_PER_LINE: usize = 128;

fn shard(provider: &str, session: &str) -> u8 {
    let mut hash = blake3::Hasher::new();
    hash.update(&(provider.len() as u64).to_le_bytes());
    hash.update(provider.as_bytes());
    hash.update(session.as_bytes());
    hash.finalize().as_bytes()[0] % PARTITIONS as u8
}

pub(super) fn registration_shard(registration: &Registration) -> u8 {
    let attempt = &registration.key["attempt"];
    let source = &attempt["source"];
    let provider = attempt["provider"].as_str().unwrap_or_default();
    let session = source["session_id"]
        .as_str()
        .or_else(|| source["expected_session_id"].as_str())
        .or_else(|| attempt["target"]["owner"].as_str())
        .unwrap_or(&registration.namespace);
    shard(provider, session)
}

pub(super) fn entry_shard(entry: &Entry) -> u8 {
    shard(&entry.provider, &entry.session)
}

pub(super) fn digest_value(value: &impl Serialize) -> Result<blake3::Hash, String> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, value).map_err(|error| error.to_string())?;
    #[cfg(all(test, unix))]
    super::read_stamp::tests::record_digest(&hasher);
    Ok(hasher.finalize())
}

fn directory(path: &Path, follow_link: bool) -> io::Result<PathBuf> {
    let resolved;
    let path = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if !follow_link {
                return Err(io::Error::other("linked history manifest is read-only"));
            }
            resolved = fs::canonicalize(path)?;
            resolved.as_path()
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => path,
    };
    if path
        .file_name()
        .is_some_and(|name| name == "injected_frames.json")
    {
        return Ok(path.with_extension(""));
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".parts");
    Ok(path.with_file_name(name))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tail {
    generation: uuid::Uuid,
    bytes: u64,
    records: u64,
    checkpoint_bytes: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Head {
    version: u32,
    sequence: u64,
    snapshot_version: u32,
    next: [u64; 3],
    partitions: BTreeMap<u8, Tail>,
}

pub(super) struct Staged {
    pub head: Head,
    pub retired: Vec<PathBuf>,
}

impl Head {
    pub(super) fn decode(raw: &str) -> Result<Option<Self>, String> {
        if !raw.starts_with(PREFIX) {
            return Ok(None);
        }
        let value: Self = serde_json::from_str(raw).map_err(|error| error.to_string())?;
        if value.version != 4
            || value.sequence == 0
            || value.sequence == u64::MAX
            || !matches!(value.snapshot_version, 2 | 3)
            || value
                .next
                .iter()
                .any(|&slot| slot > u64::MAX - u64::from(u32::MAX))
            || value.partitions.iter().any(|(&id, tail)| {
                usize::from(id) >= PARTITIONS
                    || tail.bytes == 0
                    || tail.records == 0
                    || tail.records > tail.bytes
                    || tail.checkpoint_bytes > tail.bytes
                    || tail.generation.is_nil()
            })
        {
            return Err("invalid frame history manifest".into());
        }
        Ok(Some(value))
    }

    pub(super) fn encoded(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|error| error.to_string())
    }

    pub(super) fn reap_orphans(&self, logical: &Path) {
        let Ok(dir) = directory(logical, false) else {
            return;
        };
        if !fs::symlink_metadata(&dir).is_ok_and(|metadata| metadata.is_dir()) {
            return;
        }
        let Ok(files) = fs::read_dir(&dir) else {
            return;
        };
        let retired = files.filter_map(|file| {
            let file = file.ok()?;
            let name = file.file_name();
            let name = name.to_str()?;
            let wire = name.strip_suffix(".staged").unwrap_or(name);
            let (part, generation) = wire.strip_suffix(".jsonl")?.split_once('-')?;
            let part = u8::from_str_radix(part, 16).ok()?;
            let generation = uuid::Uuid::parse_str(generation).ok()?;
            if usize::from(part) >= PARTITIONS
                || wire != format!("{part:02x}-{}.jsonl", generation.simple())
                || name == wire
                    && self
                        .partitions
                        .get(&part)
                        .is_some_and(|tail| tail.generation == generation)
                || !file.file_type().ok()?.is_file()
            {
                return None;
            }
            Some(file.path())
        });
        retire_files(retired);
    }

    pub(super) fn load(&self, path: &Path) -> Result<Snapshot, String> {
        let dir = directory(path, true).map_err(|error| error.to_string())?;
        let mut records = RecordSets::default();
        for (&part, &tail) in &self.partitions {
            self.read(&dir, part, tail, Cursor::default(), |row| {
                records.apply(part, row)
            })?;
        }
        Ok(Snapshot {
            version: self.snapshot_version,
            live: slots::Slots::from_records(self.next[0], records.live),
            planned: slots::Slots::from_records(self.next[1], records.planned),
            passive: slots::Slots::from_records(self.next[2], records.passive),
        })
    }

    pub(super) fn refresh(
        &self,
        path: &Path,
        old: &Self,
        state: &mut Snapshot,
    ) -> Result<(), String> {
        if self.sequence <= old.sequence
            || self.next.iter().zip(old.next).any(|(&new, old)| new < old)
            || self.snapshot_version < old.snapshot_version
        {
            *state = self.load(path)?;
            return Ok(());
        }
        let dir = directory(path, true).map_err(|error| error.to_string())?;
        for part in 0..PARTITIONS as u8 {
            let previous = old.partitions.get(&part).copied();
            let tail = self.partitions.get(&part).copied();
            if previous == tail {
                continue;
            }
            let start = match (previous, tail) {
                (Some(old_tail), Some(new_tail)) if old_tail.generation == new_tail.generation => {
                    if old_tail.bytes >= new_tail.bytes || old_tail.records >= new_tail.records {
                        return Err("history partition length went backwards".into());
                    }
                    Cursor {
                        bytes: old_tail.bytes,
                        records: old_tail.records,
                        sequence: old.sequence,
                    }
                }
                _ => {
                    state.live.remove_shard(part);
                    state.planned.remove_shard(part);
                    state.passive.remove_shard(part);
                    Cursor::default()
                }
            };
            if let Some(tail) = tail {
                self.read(&dir, part, tail, start, |row| match row {
                    Row::Live(id, data) => state.live.apply(slots::Edit { id, shard: part }, data),
                    Row::Planned(id, data) => {
                        state.planned.apply(slots::Edit { id, shard: part }, data)
                    }
                    Row::Passive(id, data) => {
                        state.passive.apply(slots::Edit { id, shard: part }, data)
                    }
                })?;
            }
        }
        state.version = self.snapshot_version;
        state.live.set_next(self.next[0]);
        state.planned.set_next(self.next[1]);
        state.passive.set_next(self.next[2]);
        Ok(())
    }

    fn read(
        &self,
        dir: &Path,
        shard: u8,
        tail: Tail,
        start: Cursor,
        mut apply: impl FnMut(Row) -> Result<(), String>,
    ) -> Result<(), String> {
        let path = partition(dir, shard, tail.generation);
        let mut file = existing(&path, false).map_err(|error| error.to_string())?;
        if file.metadata().map_err(|error| error.to_string())?.len() < tail.bytes {
            return Err("history partition lost a committed prefix".into());
        }
        file.seek(SeekFrom::Start(start.bytes))
            .map_err(|error| error.to_string())?;
        let mut reader = BufReader::new(file.take(tail.bytes - start.bytes));
        let (mut line, mut offset, mut sequence, mut count) =
            (Vec::new(), start.bytes, start.sequence, start.records);
        while offset < tail.bytes {
            line.clear();
            let bytes = (&mut reader)
                .take(MAX_LINE as u64)
                .read_until(b'\n', &mut line)
                .map_err(|error| error.to_string())?;
            if !line.ends_with(b"\n") {
                return Err("incomplete committed history record".into());
            }
            offset += bytes as u64;
            count += 1;
            let block = decode(&line)?;
            if block.sequence <= start.sequence
                || block.sequence < sequence
                || block.sequence > self.sequence
                || block.rows.is_empty()
            {
                return Err("invalid frame history record sequence".into());
            }
            sequence = block.sequence;
            for row in block.rows {
                let (kind, id) = row.identity();
                if id >= self.next[kind] {
                    return Err("history record slot is outside the commit".into());
                }
                apply(row)?;
            }
        }
        if count != tail.records {
            return Err("history partition record count disagrees with commit".into());
        }
        Ok(())
    }

    pub(super) fn stage(
        path: &Path,
        previous: Option<&Self>,
        state: &mut Snapshot,
    ) -> Result<Option<Staged>, String> {
        let edits = Changes::read(state)?;
        if previous.is_some_and(|old| edits.is_empty() && old.snapshot_version == state.version) {
            return Ok(None);
        }
        let dir = directory(path, false).map_err(|error| error.to_string())?;
        let sequence = previous.map_or(1, |old| old.sequence + 1);
        if sequence == u64::MAX {
            return Err("history commit sequence exhausted".into());
        }
        let mut head = Self {
            version: 4,
            sequence,
            snapshot_version: state.version,
            next: [
                state.live.next(),
                state.planned.next(),
                state.passive.next(),
            ],
            partitions: previous.map_or_else(BTreeMap::new, |old| old.partitions.clone()),
        };
        let mut retired = Vec::new();
        if previous.is_none() {
            let mut groups: BTreeMap<u8, Vec<WriteRow<'_>>> = BTreeMap::new();
            for (key, value) in state.live.records() {
                groups
                    .entry(key.shard)
                    .or_default()
                    .push(WriteRow::Live(key.id, Some(value)));
            }
            for (key, value) in state.planned.records() {
                groups
                    .entry(key.shard)
                    .or_default()
                    .push(WriteRow::Planned(key.id, Some(value)));
            }
            for (key, value) in state.passive.records() {
                groups
                    .entry(key.shard)
                    .or_default()
                    .push(WriteRow::Passive(key.id, Some(value)));
            }
            for (part, rows) in groups {
                head.partitions
                    .insert(part, write(&dir, part, None, sequence, &rows)?);
            }
        } else {
            for (part, rows) in edits.rows(state) {
                let tail = head.partitions.get(&part).copied();
                let active = (state.live.shard_len(part)
                    + state.planned.shard_len(part)
                    + state.passive.shard_len(part)) as u64;
                if let Some(old) = tail.filter(|old| {
                    active == 0
                        || rows.iter().any(|r| matches!(r, WriteRow::Passive(_, None)))
                        || old.records >= CHECKPOINT_AFTER.max(active.saturating_mul(2))
                        || old.bytes
                            >= (16 * 1024 * 1024).max(old.checkpoint_bytes.saturating_mul(2))
                }) {
                    retired.push(partition(&dir, part, old.generation));
                    if active == 0 {
                        head.partitions.remove(&part);
                    } else {
                        let rows = checkpoint(state, part);
                        head.partitions
                            .insert(part, write(&dir, part, None, sequence, &rows)?);
                    }
                } else {
                    head.partitions
                        .insert(part, write(&dir, part, tail, sequence, &rows)?);
                }
            }
        }
        Ok(Some(Staged { head, retired }))
    }
}

#[derive(Default)]
struct Cursor {
    bytes: u64,
    records: u64,
    sequence: u64,
}

#[derive(Serialize, Deserialize)]
struct Block<T> {
    sequence: u64,
    rows: T,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum WriteRow<'a> {
    Live(u64, Option<&'a Bound>),
    Planned(u64, Option<&'a Registration>),
    Passive(u64, Option<&'a Digested<Passive>>),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Row {
    Live(u64, Option<Bound>),
    Planned(u64, Option<Registration>),
    Passive(u64, Option<Digested<Passive>>),
}

impl Row {
    fn identity(&self) -> (usize, u64) {
        match self {
            Self::Live(id, _) => (0, *id),
            Self::Planned(id, _) => (1, *id),
            Self::Passive(id, _) => (2, *id),
        }
    }
}

#[derive(Default)]
struct RecordSets {
    live: BTreeMap<u64, (u8, Bound)>,
    planned: BTreeMap<u64, (u8, Registration)>,
    passive: BTreeMap<u64, (u8, Digested<Passive>)>,
}

impl RecordSets {
    fn apply(&mut self, shard: u8, row: Row) -> Result<(), String> {
        fn apply<T>(
            map: &mut BTreeMap<u64, (u8, T)>,
            id: u64,
            shard: u8,
            value: Option<T>,
        ) -> Result<(), String> {
            let previous = map.get(&id).map(|(p, _)| *p);
            if previous.is_some_and(|p| p != shard) || (value.is_none() && previous.is_none()) {
                return Err("history partition replay disagrees with slot ownership".into());
            }
            if let Some(value) = value {
                map.insert(id, (shard, value));
            } else {
                map.remove(&id);
            }
            Ok(())
        }
        match row {
            Row::Live(id, value) => apply(&mut self.live, id, shard, value),
            Row::Planned(id, value) => apply(&mut self.planned, id, shard, value),
            Row::Passive(id, value) => apply(&mut self.passive, id, shard, value),
        }
    }
}

struct Changes {
    live: Vec<slots::Edit>,
    planned: Vec<slots::Edit>,
    passive: Vec<slots::Edit>,
}

impl Changes {
    fn read(state: &mut Snapshot) -> Result<Self, String> {
        Ok(Self {
            live: state.live.edits()?,
            planned: state.planned.edits()?,
            passive: state.passive.edits()?,
        })
    }

    fn is_empty(&self) -> bool {
        self.live.is_empty() && self.planned.is_empty() && self.passive.is_empty()
    }

    fn rows(self, state: &Snapshot) -> BTreeMap<u8, Vec<WriteRow<'_>>> {
        let mut rows: BTreeMap<u8, Vec<WriteRow<'_>>> = BTreeMap::new();
        for edit in self.live {
            rows.entry(edit.shard)
                .or_default()
                .push(WriteRow::Live(edit.id, state.live.by_id(edit.id)));
        }
        for edit in self.planned {
            rows.entry(edit.shard)
                .or_default()
                .push(WriteRow::Planned(edit.id, state.planned.by_id(edit.id)));
        }
        for edit in self.passive {
            rows.entry(edit.shard)
                .or_default()
                .push(WriteRow::Passive(edit.id, state.passive.by_id(edit.id)));
        }
        rows
    }
}

fn checkpoint(state: &Snapshot, shard: u8) -> Vec<WriteRow<'_>> {
    state
        .live
        .records()
        .filter(|(edit, _)| edit.shard == shard)
        .map(|(edit, value)| WriteRow::Live(edit.id, Some(value)))
        .chain(
            state
                .planned
                .records()
                .filter(|(edit, _)| edit.shard == shard)
                .map(|(edit, value)| WriteRow::Planned(edit.id, Some(value))),
        )
        .chain(
            state
                .passive
                .records()
                .filter(|(edit, _)| edit.shard == shard)
                .map(|(edit, value)| WriteRow::Passive(edit.id, Some(value))),
        )
        .collect()
}

fn partition(dir: &Path, shard: u8, generation: uuid::Uuid) -> PathBuf {
    dir.join(format!("{shard:02x}-{}.jsonl", generation.simple()))
}

fn existing(path: &Path, write: bool) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing history partition directory"))?;
    if !fs::symlink_metadata(path)?.is_file() || !fs::symlink_metadata(parent)?.is_dir() {
        return Err(io::Error::other(
            "history partition is not a regular file in its directory",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    #[cfg(unix)]
    let single_link = {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 1
    };
    #[cfg(not(unix))]
    let single_link = true;
    if metadata.is_file() && single_link {
        Ok(file)
    } else {
        Err(io::Error::other(
            "history partition descriptor is not a regular standalone file",
        ))
    }
}

fn write(
    dir: &Path,
    shard: u8,
    previous: Option<Tail>,
    sequence: u64,
    rows: &[WriteRow<'_>],
) -> Result<Tail, String> {
    let mut tail = previous.unwrap_or_else(|| Tail {
        generation: uuid::Uuid::new_v4(),
        bytes: 0,
        records: 0,
        checkpoint_bytes: 0,
    });
    let target = partition(dir, shard, tail.generation);
    let staged = target.with_extension("jsonl.staged");
    let mut file = if previous.is_some() {
        let mut file = existing(&target, true).map_err(|error| error.to_string())?;
        let len = file.metadata().map_err(|error| error.to_string())?.len();
        if len < tail.bytes {
            return Err("history partition lost a committed prefix".into());
        }
        if len > tail.bytes {
            file.set_len(tail.bytes)
                .map_err(|error| error.to_string())?;
        }
        file.seek(SeekFrom::Start(tail.bytes))
            .map_err(|error| error.to_string())?;
        file
    } else {
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        if !fs::symlink_metadata(dir)
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            return Err("history partition directory is not a directory".into());
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .map_err(|error| error.to_string())?
    };
    let mut out = BufWriter::with_capacity(1 << 15, &mut file);
    for batch in rows.chunks(ROWS_PER_LINE) {
        let (bytes, records) = append(&mut out, sequence, batch)?;
        tail.bytes = tail
            .bytes
            .checked_add(bytes)
            .ok_or("history partition size exhausted")?;
        tail.records = tail
            .records
            .checked_add(records)
            .ok_or("history record count exhausted")?;
    }
    out.flush().map_err(|error| error.to_string())?;
    drop(out);
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    if previous.is_none() {
        #[cfg(not(windows))]
        fs::rename(&staged, &target).map_err(|error| error.to_string())?;
        #[cfg(windows)]
        crate::services::discord::runtime_store::durable_publish::rename_write_through(
            &staged, &target,
        )
        .map_err(|error| error.to_string())?;
        crate::domain::file_sync::fsync_parent_dir(&target).map_err(|error| error.to_string())?;
        crate::domain::file_sync::fsync_parent_dir(dir).map_err(|error| error.to_string())?;
        tail.checkpoint_bytes = tail.bytes;
    }
    Ok(tail)
}

fn append(
    out: &mut impl Write,
    sequence: u64,
    rows: &[WriteRow<'_>],
) -> Result<(u64, u64), String> {
    let body = serde_json::to_vec(&Block { sequence, rows }).map_err(|error| error.to_string())?;
    if body.len() + 70 > MAX_LINE {
        if rows.len() <= 1 {
            return Err("history record exceeds its maximum length".into());
        }
        drop(body);
        let (a, b) = rows.split_at(rows.len() / 2);
        let (a_bytes, a_records) = append(out, sequence, a)?;
        let (b_bytes, b_records) = append(out, sequence, b)?;
        return Ok((a_bytes + b_bytes, a_records + b_records));
    }
    let checksum = format!("{:x}", Sha256::digest(&body));
    out.write_all(b"[\"")
        .and_then(|_| out.write_all(checksum.as_bytes()))
        .and_then(|_| out.write_all(b"\","))
        .and_then(|_| out.write_all(&body))
        .and_then(|_| out.write_all(b"]\n"))
        .map_err(|error| error.to_string())?;
    Ok(((body.len() + 70) as u64, 1))
}

fn decode(line: &[u8]) -> Result<Block<Vec<Row>>, String> {
    let wrapped = line
        .strip_prefix(b"[\"")
        .and_then(|line| line.strip_suffix(b"]\n"))
        .ok_or("invalid history record envelope")?;
    let (checksum, rest) = wrapped
        .split_at_checked(64)
        .ok_or("invalid history record checksum")?;
    let body = rest
        .strip_prefix(b"\",")
        .ok_or("invalid history record delimiter")?;
    if format!("{:x}", Sha256::digest(body)).as_bytes() != checksum {
        return Err("history record checksum mismatch".into());
    }
    serde_json::from_slice(body).map_err(|error| error.to_string())
}

pub(super) fn retire_files(retired: impl IntoIterator<Item = PathBuf>) {
    for path in retired {
        if let Err(error) = unlink_synced(&path, false)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "retired frame partition could not be removed");
        }
    }
}
