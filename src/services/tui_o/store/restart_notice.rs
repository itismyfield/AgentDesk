//! Durable restart-notice intents: one file per restart-interrupted episode and a done marker once
//! the writer settles its ledger piece, so recording the same episode again is always a no-op.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{ChannelStore, STORE_DIR_NAME};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::shadow::capture::Fingerprint;

pub(crate) const DIR_NAME: &str = "o_restart_notices";
static WRITE: Mutex<()> = Mutex::new(());
const DIRECT_RESERVATION: &[u8] = b"direct-attempt";
pub(crate) const RESTART_CUT_TEXT: &str = "재시작으로 턴이 끊겼습니다.";
const OUTPUT_GAP_TEXT: &str = "⚠️ 종료된 턴의 출력 일부를 전달하지 못했습니다.";
type Artifact = crate::services::cluster::intake_router_hook::owner_record::output::Artifact;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    #[default]
    RestartCut,
    OutputGap,
}

/// The exact episode a restart cut: the row's channel, provider, turn nonce and born generation.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub channel: u64,
    pub provider: ShadowProvider,
    pub turn_nonce: String,
    pub born_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<Artifact>,
}

impl Intent {
    /// `None` without an exact episode identity; no notice is ever synthesized from less.
    pub fn exact(
        channel: u64,
        provider: ShadowProvider,
        turn_nonce: Option<&str>,
        born_generation: u64,
    ) -> Option<Self> {
        let turn_nonce = turn_nonce
            .map(str::trim)
            .filter(|nonce| !nonce.is_empty())?;
        (channel != 0 && born_generation != 0).then(|| Self {
            channel,
            provider,
            turn_nonce: turn_nonce.to_string(),
            born_generation,
            reason: None,
            home: None,
            origin: None,
        })
    }

    pub fn body(&self) -> &'static str {
        if self.reason == Some(Reason::OutputGap) {
            OUTPUT_GAP_TEXT
        } else {
            RESTART_CUT_TEXT
        }
    }

    pub fn with_origin(mut self, origin: Option<Artifact>) -> Self {
        self.origin = origin;
        self
    }

    pub(crate) fn origin(&self) -> Option<Artifact> {
        self.origin.clone()
    }

    pub(crate) fn handed_off(&self) -> bool {
        self.reason.is_some()
    }

    pub fn matches_home(&self, home: Option<&str>) -> bool {
        self.home.as_deref() == home
    }

    pub(crate) fn key(&self) -> String {
        let named = format!(
            "{:?}/{}/{}/{}",
            self.provider, self.channel, self.born_generation, self.turn_nonce
        );
        hex::encode(Sha256::digest(named.as_bytes()))
    }
}

impl PartialEq for Intent {
    fn eq(&self, other: &Self) -> bool {
        self.channel == other.channel
            && self.provider == other.provider
            && self.turn_nonce == other.turn_nonce
            && self.born_generation == other.born_generation
    }
}

impl Eq for Intent {}

fn dir(root: &Path, channel: u64) -> PathBuf {
    root.join(DIR_NAME).join(channel.to_string())
}

fn path(root: &Path, intent: &Intent) -> PathBuf {
    dir(root, intent.channel).join(format!("{}.json", intent.key()))
}

fn done(root: &Path, intent: &Intent) -> PathBuf {
    dir(root, intent.channel).join(format!("{}.done", intent.key()))
}

/// Durable before it returns; the same episode recorded again is a no-op.
pub fn record(root: &Path, intent: &Intent) -> Result<(), String> {
    let exact = Intent::exact(
        intent.channel,
        intent.provider,
        Some(&intent.turn_nonce),
        intent.born_generation,
    );
    if exact.is_none_or(|exact| exact.turn_nonce != intent.turn_nonce) {
        return Err("restart notice has no exact episode".into());
    }
    let intent = Intent {
        reason: Some(intent.reason.unwrap_or_default()),
        ..intent.clone()
    };
    let bytes = serde_json::to_vec(&intent).map_err(|error| error.to_string())?;
    record_once(root, &intent, &bytes).map(|_| ())
}

/// The same immutable episode slot is shared by the writer and the direct attempt.
pub fn reserve_direct(root: &Path, intent: &Intent) -> Result<bool, String> {
    record_once(root, intent, DIRECT_RESERVATION)
}

pub fn at_home(intent: &Intent, home: Option<String>, gap: bool) -> Intent {
    Intent {
        reason: gap.then_some(Reason::OutputGap),
        home,
        ..intent.clone()
    }
}

pub fn suppress(root: &Path, intent: &Intent) -> Result<(), String> {
    reserve_direct(root, intent)?;
    settle(root, intent).map_err(|error| error.to_string())
}

pub(crate) fn suppressed(root: &Path, intent: &Intent) -> bool {
    fs::symlink_metadata(done(root, intent)).is_ok()
}

fn record_once(root: &Path, intent: &Intent, bytes: &[u8]) -> Result<bool, String> {
    let write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let target = path(root, intent);
    let direct = bytes == DIRECT_RESERVATION;
    let already_recorded = || fsync_parent_dir(&target).map(|()| false);
    let advance = || -> io::Result<bool> {
        let now = fs::read(&target)?;
        if direct || now == bytes || now == DIRECT_RESERVATION {
            return already_recorded();
        }
        match serde_json::from_slice::<Intent>(&now) {
            Ok(prior)
                if prior == *intent
                    && !prior.handed_off()
                    && (prior.home.is_none() || prior.home == intent.home) =>
            {
                super::durable::replace(&target, bytes).map(|()| true)
            }
            Ok(prior) if prior == *intent && prior.home == intent.home => already_recorded(),
            _ => Err(io::Error::other(
                "restart notice key already names another episode",
            )),
        }
    };
    super::durable::ensure_dir(&root.join(DIR_NAME)).map_err(|error| error.to_string())?;
    super::durable::ensure_dir(&dir(root, intent.channel)).map_err(|error| error.to_string())?;
    let written = match if target.exists() {
        advance()
    } else {
        super::durable::create_once(&target, bytes).map(|()| true)
    } {
        Ok(written) => Ok(written),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            advance().map_err(|error| error.to_string())
        }
        Err(error) => Err(error.to_string()),
    };
    drop(write);
    if written == Ok(true) && !direct {
        super::wake::wake(intent.channel);
    }
    written
}

/// This channel's recorded, unsettled episodes; an unreadable file stays for a later pass.
pub fn pending(root: &Path, channel: u64) -> Vec<Intent> {
    scan(root, channel).0
}

pub(crate) fn scan(root: &Path, channel: u64) -> (Vec<Intent>, bool) {
    let entries = match fs::read_dir(dir(root, channel)) {
        Ok(entries) => entries,
        Err(error) => return (Vec::new(), error.kind() != io::ErrorKind::NotFound),
    };
    let mut intents = Vec::new();
    let mut unreadable = false;
    for entry in entries {
        let Ok(entry) = entry else {
            unreadable = true;
            continue;
        };
        if !entry.file_name().to_string_lossy().ends_with(".json") {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path()) else {
            unreadable = true;
            continue;
        };
        if let Ok(intent) = serde_json::from_slice::<Intent>(&bytes)
            && intent.channel == channel
            && fs::symlink_metadata(done(root, &intent)).is_err()
        {
            intents.push(intent);
        }
    }
    intents.sort_by(|a, b| (a.born_generation, a.key()).cmp(&(b.born_generation, b.key())));
    (intents, unreadable)
}

/// Marks an episode whose piece reached a final outcome; nothing is deleted.
pub(crate) fn settle(root: &Path, intent: &Intent) -> io::Result<()> {
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let target = done(root, intent);
    if fs::symlink_metadata(&target).is_err() {
        super::durable::create_once(&target, b"")?;
    }
    #[cfg(any(test, feature = "test-support"))]
    super::durable::fault::strike(&target, super::durable::fault::Step::RestartNoticeDirSync)?;
    fsync_parent_dir(&target)
}

impl ChannelStore {
    pub(crate) fn restart_notice_root(&self) -> Option<&Path> {
        let parent = self.dir.parent()?;
        (parent.file_name()? == STORE_DIR_NAME)
            .then(|| parent.parent())
            .flatten()
    }

    pub(crate) fn restart_notice_stamp(&self) -> io::Result<Option<Fingerprint>> {
        let Some(root) = self.restart_notice_root() else {
            return Ok(None);
        };
        match fs::metadata(dir(root, self.init().channel)) {
            Ok(meta) => Fingerprint::of(&meta).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
}
