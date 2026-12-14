use std::collections::HashSet;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::services::tui_prompt_dedupe::{binding_events, try_peek_transcript_paths};

pub const MAX_IDLE: Duration = Duration::from_secs(7 * 86_400);

pub fn expired_at(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > MAX_IDLE)
}

pub struct Transcript {
    pub metadata: Metadata,
    pub modified: SystemTime,
    pub expired: bool,
}

pub fn inspect(path: &Path, now: SystemTime) -> io::Result<Option<Transcript>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular transcript",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let modified = metadata.modified()?;
    Ok(Some(Transcript {
        metadata,
        modified,
        expired: expired_at(modified, now),
    }))
}

pub fn protected_paths() -> io::Result<HashSet<PathBuf>> {
    let mut paths: HashSet<_> = binding_events::resume_transcript_paths()?
        .into_iter()
        .collect();
    paths.extend(
        try_peek_transcript_paths()
            .map_err(|_| io::Error::other("transcript bindings unavailable"))?,
    );
    Ok(paths)
}
