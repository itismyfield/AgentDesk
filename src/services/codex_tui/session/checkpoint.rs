//! Physical record boundaries are read checkpoints, never delivery receipts.
use crate::services::{cluster::stream_relay::SourceFileIdentity, session_host};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub path: PathBuf,
    pub session_id: Option<String>,
    identity: SourceFileIdentity,
    generation: Option<(SourceFileIdentity, SystemTime)>,
    nonce: Option<String>,
    raw_end: u64,
    pub complete_end: u64,
}

impl Source {
    pub fn matches_path(&self, path: &Path) -> bool {
        crate::services::codex_tui::session::codex_tui_rollout_paths_same(&self.path, path)
    }
    pub fn open(tmux: &str, path: &Path, session_id: Option<String>) -> io::Result<(Self, File)> {
        let mut file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("Codex source is not a regular file"));
        }
        let len = file.metadata()?.len();
        let source = Self {
            path: path.to_path_buf(),
            session_id,
            identity: SourceFileIdentity::from_open_file(&file),
            generation: generation(tmux),
            nonce: nonce(tmux),
            raw_end: len,
            complete_end: boundary(&mut file, len)?,
        };
        source.check(tmux)?;
        Ok((source, file))
    }

    pub fn check(&self, tmux: &str) -> io::Result<()> {
        self.reader(tmux).map(|_| ())
    }

    pub(crate) fn reader(&self, tmux: &str) -> io::Result<File> {
        let file = File::open(&self.path)?;
        if self.identity == SourceFileIdentity::Unavailable
            || SourceFileIdentity::from_open_file(&file) != self.identity
            || file.metadata()?.len() < self.raw_end
            || generation(tmux) != self.generation
            || nonce(tmux) != self.nonce
        {
            return Err(io::Error::other("Codex checkpoint source changed"));
        }
        Ok(file)
    }
}

fn generation(tmux: &str) -> Option<(SourceFileIdentity, SystemTime)> {
    let path = session_host::resolve_session_temp_path(tmux, "generation")?;
    let file = File::open(path).ok()?;
    Some((
        SourceFileIdentity::from_open_file(&file),
        file.metadata().ok()?.modified().ok()?,
    ))
}

fn nonce(tmux: &str) -> Option<String> {
    let path = session_host::resolve_session_temp_path(tmux, "spawn_nonce")?;
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
}

pub fn boundary(file: &mut File, offset: u64) -> io::Result<u64> {
    if offset > file.metadata()?.len() {
        return Err(io::Error::other("Codex checkpoint beyond source"));
    }
    let mut end = offset;
    let mut chunk = [0_u8; 8192];
    while end > 0 {
        let start = end.saturating_sub(chunk.len() as u64);
        let len = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk[..len])?;
        #[cfg(all(any(test, feature = "test-support"), unix))]
        crate::services::codex::source_io::read(file, "checkpoint_boundary", len as u64);
        if let Some(index) = chunk[..len].iter().rposition(|byte| *byte == b'\n') {
            return Ok(start + index as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

pub fn at(path: &Path, offset: u64) -> io::Result<u64> {
    boundary(&mut File::open(path)?, offset)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub assistant_records: u64,
    pub records: u64,
    pub source_bytes: u64,
    pub assistant_bytes: u64,
    pub malformed: u64,
}

impl ScanStats {
    pub fn add(&mut self, stats: Self) {
        self.assistant_records += stats.assistant_records;
        self.records += stats.records;
        self.source_bytes += stats.source_bytes;
        self.assistant_bytes += stats.assistant_bytes;
        self.malformed += stats.malformed;
    }

    pub(crate) fn report(self, source: &Source, start: u64, end: u64) {
        tracing::info!(
            status = "unknown",
            source = ?source.identity, start, end,
            assistant_records = self.assistant_records,
            records = self.records,
            source_bytes = self.source_bytes,
            unknown_assistant_bytes = self.assistant_bytes,
            malformed = self.malformed,
            "Codex observed a physical span"
        );
    }
    pub fn observe(&mut self, bytes: usize, json: Option<&serde_json::Value>) {
        self.records += 1;
        self.source_bytes += bytes as u64;
        let Some(json) = json else {
            self.malformed += 1;
            return;
        };
        let payload = &json["payload"];
        if json["type"] == "response_item"
            && payload["type"] == "message"
            && payload["role"] == "assistant"
        {
            self.assistant_records += 1;
            if let Some(content) = payload["content"].as_array() {
                self.assistant_bytes += content
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .map(|text| text.len() as u64)
                    .sum::<u64>();
            }
        } else if json["type"] == "event_msg" && payload["type"] == "agent_message" {
            self.assistant_records += 1;
            self.assistant_bytes += payload["message"]
                .as_str()
                .map_or(0, |text| text.len() as u64);
        }
    }
}
