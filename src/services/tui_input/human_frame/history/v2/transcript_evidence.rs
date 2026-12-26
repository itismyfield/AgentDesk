use crate::services::tui_o::shadow::capture::stat;
use stat::Metadata;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::services::tui_prompt_dedupe::{binding_events, try_peek_transcript_paths};

pub const MAX_IDLE: Duration = Duration::from_secs(7 * 86_400);

pub fn expired_at(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > MAX_IDLE)
}

pub fn auto_clear_expired_at(modified: SystemTime, now: SystemTime, threshold: Duration) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age > threshold)
}

pub fn inspect(path: &Path, now: SystemTime) -> io::Result<Option<(Metadata, SystemTime, bool)>> {
    let metadata = match stat::link(path) {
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
    Ok(Some((metadata, modified, expired_at(modified, now))))
}

pub fn inspect_auto_clear(
    path: &Path,
    now: SystemTime,
    threshold: Duration,
) -> io::Result<Option<(Metadata, SystemTime, bool)>> {
    Ok(inspect(path, now)?.map(|(metadata, modified, _)| {
        (
            metadata,
            modified,
            auto_clear_expired_at(modified, now, threshold),
        )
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
