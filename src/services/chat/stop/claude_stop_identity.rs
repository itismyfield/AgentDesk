use std::io::{BufRead, Seek};
use std::path::Path;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeStopTurnIdentity {
    output_path: String,
    file_identity: (u64, u64),
    user_line_start: u64,
    user_line_end: u64,
    user_line_hash: u64,
    user_entry_id: Option<String>,
}

impl ClaudeStopTurnIdentity {
    pub fn capture(output_path: &str) -> Option<Self> {
        latest_claude_user_turn_identity(Path::new(output_path))
    }

    #[cfg(unix)]
    pub(super) fn matches(
        &self,
        uuid: &str,
        receipt: &crate::services::turn_orchestrator::native_settlement::Receipt,
    ) -> bool {
        self.is_prompt(uuid)
            && receipt.source.path == self.output_path
            && receipt.source.ino == self.file_identity.1
            && (receipt.row, receipt.end) == (self.user_line_start, self.user_line_end)
    }

    pub(super) fn is_prompt(&self, id: &str) -> bool {
        self.user_entry_id.as_deref() == Some(id)
    }

    pub(super) fn still_current(&self) -> bool {
        latest_claude_user_turn_identity(Path::new(&self.output_path)).as_ref() == Some(self)
    }
}

#[cfg(unix)]
fn transcript_file_identity(metadata: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
fn transcript_file_identity(metadata: &std::fs::Metadata) -> (u64, u64) {
    let created_ns = metadata
        .created()
        .ok()
        .and_then(|created| created.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    (created_ns, 0)
}

fn latest_claude_user_turn_identity(path: &Path) -> Option<ClaudeStopTurnIdentity> {
    const MAX_TAIL_BYTES: u64 = 256 * 1024;
    match scan_user_turn(path, MAX_TAIL_BYTES)? {
        (None, false) => scan_user_turn(path, u64::MAX)?.0,
        (latest, _) => latest,
    }
}

fn scan_user_turn(path: &Path, window: u64) -> Option<(Option<ClaudeStopTurnIdentity>, bool)> {
    use std::hash::{Hash, Hasher};

    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let file_identity = transcript_file_identity(&metadata);
    let start = metadata.len().saturating_sub(window);
    file.seek(std::io::SeekFrom::Start(start)).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = Vec::new();
    let mut offset = start;
    if start > 0 {
        offset = offset.saturating_add(reader.read_until(b'\n', &mut line).ok()? as u64);
    }

    let mut latest = None;
    loop {
        line.clear();
        let line_start = offset;
        let bytes_read = reader.read_until(b'\n', &mut line).ok()?;
        offset = offset.saturating_add(bytes_read as u64);
        if bytes_read == 0 || !line.ends_with(b"\n") {
            return Some((latest, start == 0));
        }
        if !line.windows(6).any(|word| word == b"\"user\"") {
            continue;
        }
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        let Some((_prompt, user_entry_id)) =
            crate::services::tui_prompt_dedupe::extract_claude_transcript_user_prompt_with_entry_id(
                &json,
            )
        else {
            continue;
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        line.hash(&mut hasher);
        latest = Some(ClaudeStopTurnIdentity {
            output_path: path.display().to_string(),
            file_identity,
            user_line_start: line_start,
            user_line_end: offset,
            user_line_hash: hasher.finish(),
            user_entry_id,
        });
    }
}
