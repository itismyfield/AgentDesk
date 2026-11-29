//! One durable obligation per Claude input episode.

use super::super::delivery_record::lock_record_path;
use crate::services::discord::{
    is_synthetic_headless_message_id_raw, runtime_store,
    turn_view_reconciler::{
        TurnViewCapturedPending, TurnViewTerminalMark, TurnViewTerminalOutcome,
    },
};
use crate::services::tui_input::human_frame::history::v2::native::Disposition;
use crate::services::tui_o::writer::input_facts::native::{Evidence, terminal::RawWitness};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(super) const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const RETAIN_MS: u64 = 8 * DAY_MS;
const CAPACITY_WARNING: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct Work {
    version: u8,
    pub channel: u64,
    pub primary: u64,
    pub nonce: String,
    pub generation: u64,
    pub captured: Option<TurnViewCapturedPending>,
    pub source: ReactionSource,
    pub range: (u64, u64),
    pub closer_range: Option<(u64, u64)>,
    pub raw: Option<RawWitness>,
    pub captured_ms: u64,
    pub recovered: bool,
    pub state: State,
    pub attempts: u32,
    pub next_retry_ms: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::discord) struct ReactionSource {
    pub session: String,
    pub path: PathBuf,
    pub file: (u64, u64),
    pub execution_nonce: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub(in crate::services::discord) enum State {
    Owed,
    Proved {
        posted_ms: u64,
        proved_ms: u64,
        mark: TurnViewTerminalMark,
    },
    Done {
        at_ms: u64,
        outcome: TurnViewTerminalOutcome,
    },
    Expired {
        at_ms: u64,
        reason: Expiry,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::services::discord) enum Expiry {
    Unposted,
    Reaction,
}

impl Work {
    pub(in crate::services::discord) fn from_evidence(
        evidence: &Evidence,
        now: u64,
        captured: Option<TurnViewCapturedPending>,
        recovered: bool,
    ) -> Option<Self> {
        let ticket = &evidence.ticket;
        let source = ticket.source.as_ref()?;
        let episode = ticket.owning_episode.as_ref()?;
        let run = evidence.run.as_ref()?;
        if evidence.disposition != Disposition::Executed || source.provider != "claude" {
            return None;
        }
        let work = Self {
            version: 1,
            channel: ticket.channel_id,
            primary: episode.user_message_id,
            nonce: episode.turn_nonce.clone(),
            generation: episode.generation,
            captured,
            source: ReactionSource {
                session: source.session_id.clone(),
                path: source.transcript.clone(),
                file: source.file.into(),
                execution_nonce: source.target["execution_nonce"].as_str()?.into(),
            },
            range: (run.start.max(evidence.range.0), evidence.range.1),
            closer_range: evidence.closer_range,
            raw: evidence.raw.clone(),
            captured_ms: now,
            recovered,
            state: State::Owed,
            attempts: 0,
            next_retry_ms: now,
            last_error: None,
        };
        work.valid().then_some(work)
    }

    fn valid(&self) -> bool {
        self.version == 1
            && self.channel != 0
            && self.primary != 0
            && !is_synthetic_headless_message_id_raw(self.primary)
            && self.generation != 0
            && (self.recovered != self.captured.is_some())
            && !self.nonce.is_empty()
            && !self.source.session.is_empty()
            && self.source.file != (0, 0)
            && !self.source.execution_nonce.is_empty()
            && self.range.0 < self.range.1
            && self.closer_range.is_some_and(|(start, end)| {
                self.range.0 <= start && start < end && end == self.range.1
            })
            && self.raw.as_ref().is_none_or(|raw| {
                !raw.aborted
                    && raw.seals_source(
                        self.closer_range,
                        self.source.file.1,
                        &self.source.execution_nonce,
                    )
            })
    }

    pub(super) fn expiry(&self, now: u64) -> Option<Expiry> {
        match self.state {
            State::Owed if now.saturating_sub(self.captured_ms) >= 2 * DAY_MS => {
                Some(Expiry::Unposted)
            }
            State::Proved { proved_ms, .. } if now.saturating_sub(proved_ms) >= RETAIN_MS => {
                Some(Expiry::Reaction)
            }
            _ => None,
        }
    }

    fn terminal_at(&self) -> Option<u64> {
        match self.state {
            State::Done { at_ms, .. } | State::Expired { at_ms, .. } => Some(at_ms),
            _ => None,
        }
    }

    pub(super) fn retry(&mut self, now: u64, reason: &str) {
        self.attempts = self.attempts.saturating_add(1);
        let wait_ms = (30_000u64 << (self.attempts - 1).min(6)).min(30 * 60 * 1000);
        self.next_retry_ms = now.saturating_add(wait_ms);
        self.last_error = Some(reason.into());
    }
}

// The caller passes the AgentDesk root, which also names the sibling O store.
fn directory(root: &Path) -> PathBuf {
    root.join("runtime")
        .join("discord_native_reactions")
        .join("claude")
}

pub(in crate::services::discord) fn path(
    root: &Path,
    channel: u64,
    primary: u64,
    nonce: &str,
) -> PathBuf {
    directory(root)
        .join(channel.to_string())
        .join(filename(primary, nonce))
}

fn filename(primary: u64, nonce: &str) -> String {
    let hash = blake3::hash(nonce.as_bytes()).to_hex();
    format!("{primary}-{}.json", &hash[..16])
}

fn lock(
    root: &Path,
    path: &Path,
) -> Result<runtime_store::record_lock::DeliveryRecordLock, String> {
    let name = path
        .file_name()
        .ok_or("native reaction record has no name")?;
    // Fixed stripes keep lock files bounded without unlinking a lock held by another process.
    let bucket = blake3::hash(name.as_encoded_bytes()).as_bytes()[0];
    lock_record_path(
        &directory(root)
            .join(".locks")
            .join(format!("{bucket:02x}.json")),
    )
}

pub(super) fn present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn load(path: &Path) -> Result<Option<Work>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !meta.is_file() {
        return Err("native reaction record is not a regular file".into());
    }
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let work: Work = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    let expected_name = filename(work.primary, &work.nonce);
    let expected_channel = work.channel.to_string();
    if !work.valid()
        || path.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str())
        || path
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            != Some(expected_channel.as_str())
    {
        return Err("native reaction record identity mismatch".into());
    }
    Ok(Some(work))
}

fn confirm(path: &Path) -> Result<(), String> {
    runtime_store::fsync_parent_and_ancestors(path).map_err(|error| error.to_string())
}

fn publish(path: &Path, work: &Work) -> Result<(), String> {
    let raw = serde_json::to_string(work).map_err(|error| error.to_string())?;
    runtime_store::atomic_write(path, &raw)?;
    confirm(path)
}

pub(in crate::services::discord) fn create(root: &Path, work: &Work) -> Result<bool, String> {
    if !work.valid() || work.state != State::Owed {
        return Err("invalid native reaction capture".into());
    }
    let path = path(root, work.channel, work.primary, &work.nonce);
    let _lock = lock(root, &path)?;
    if let Some(saved) = load(&path)? {
        if saved.nonce != work.nonce {
            return Err("native reaction nonce hash collision".into());
        }
        confirm(&path)?;
        return Ok(false);
    }
    publish(&path, work)?;
    Ok(true)
}

pub(super) struct Locked {
    _lock: runtime_store::record_lock::DeliveryRecordLock,
    path: PathBuf,
    pub work: Work,
}

impl Locked {
    pub(super) fn open(root: &Path, path: &Path) -> Result<Option<Self>, String> {
        let lock = lock(root, path)?;
        let Some(work) = load(path)? else {
            return Ok(None);
        };
        if self::path(root, work.channel, work.primary, &work.nonce) != path {
            return Err("native reaction record is outside the store".into());
        }
        // A preceding rename may have succeeded even when its directory sync failed.
        confirm(path)?;
        Ok(Some(Self {
            _lock: lock,
            path: path.to_path_buf(),
            work,
        }))
    }

    pub(super) async fn save(self) -> Result<Self, String> {
        tokio::task::spawn_blocking(move || {
            publish(&self.path, &self.work)?;
            Ok(self)
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

fn entries(path: &Path) -> Result<impl Iterator<Item = std::io::Result<fs::DirEntry>>, String> {
    match fs::read_dir(path) {
        Ok(dir) => Ok(Some(dir).into_iter().flatten()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None.into_iter().flatten()),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn has_work_for_message(
    root: &Path,
    channel: u64,
    primary: u64,
) -> Result<bool, String> {
    let prefix = format!("{primary}-");
    for entry in entries(&directory(root).join(channel.to_string()))? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|name| name.strip_suffix(".json"))
            .is_some_and(|hash| {
                hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn live_in_channels(
    root: &Path,
    channels: impl IntoIterator<Item = u64>,
) -> Result<Vec<PathBuf>, String> {
    let mut live = Vec::new();
    for channel in channels {
        for entry in entries(&directory(root).join(channel.to_string()))? {
            let path = entry.map_err(|error| error.to_string())?.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                match load(&path) {
                    Ok(Some(work)) if work.terminal_at().is_none() => live.push(path),
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(path = %path.display(), %error, "native reaction wake could not read work")
                    }
                }
            }
        }
    }
    Ok(live)
}

/// Collects aged tombstones and lists live work for the next settle pass.
pub(in crate::services::discord) fn maintain(
    root: &Path,
    now: u64,
) -> Result<Vec<PathBuf>, String> {
    let mut live = Vec::new();
    let mut retained = 0;
    for channel in entries(&directory(root))? {
        let channel = channel.map_err(|error| error.to_string())?;
        if channel
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
            .is_none()
        {
            continue;
        }
        for entry in entries(&channel.path())? {
            let file = entry.map_err(|error| error.to_string())?.path();
            if file.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let old = |at: u64| now.saturating_sub(at) >= RETAIN_MS;
            let result = (|| {
                let Some(work) = load(&file)? else {
                    return Ok::<_, String>(false);
                };
                match work.terminal_at() {
                    None => live.push(file.clone()),
                    Some(at) if old(at) => {
                        let Some(record) = Locked::open(root, &file)? else {
                            return Ok(false);
                        };
                        if record.work.terminal_at().is_some_and(old) {
                            fs::remove_file(&file).map_err(|error| error.to_string())?;
                            confirm(&file)?;
                            return Ok(false);
                        }
                    }
                    Some(_) => {}
                }
                Ok(true)
            })();
            match result {
                Ok(present) => retained += usize::from(present),
                Err(error) => {
                    retained += 1;
                    tracing::warn!(path = %file.display(), %error, "native reaction store maintenance failed");
                }
            }
        }
    }
    if retained > CAPACITY_WARNING {
        tracing::warn!(
            retained,
            live = live.len(),
            "native reaction store exceeds capacity"
        );
    }
    Ok(live)
}
