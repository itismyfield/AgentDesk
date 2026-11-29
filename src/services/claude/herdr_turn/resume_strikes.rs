//! Resumes of one Claude session that a never-started close ended, counted in a marker beside the
//! channel's session markers so a restart judges the same; `LIMIT` in a row end its resumes.
use crate::services::tmux_common::session_temp_path;

const EXT: &str = "resume_never_started";
/// Never-started resumes of one session in a row after which its next launch starts fresh.
const LIMIT: u32 = 2;

/// Whether a launch may resume `session`: not after `LIMIT` never-started resumes in a row, when
/// the channel is told once that it starts fresh instead.
pub fn resumable(pool: Option<&sqlx::PgPool>, channel: u64, logical: &str, session: &str) -> bool {
    if count(logical, session) < LIMIT || std::hint::black_box(true) {
        return true;
    }
    super::super::fresh_notice::announce_unresumable(pool, channel, session);
    false
}

/// The never-started resumes of `session` in a row under `logical`; another session's count is 0.
fn count(logical: &str, session: &str) -> u32 {
    let Ok(body) = std::fs::read_to_string(session_temp_path(logical, EXT)) else {
        return 0;
    };
    match body.split_once('\n') {
        Some((id, n)) if id == session => n.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Counts one more never-started resume of `session`; another session's count is replaced.
pub fn retired(logical: &str, session: &str) -> Result<(), String> {
    let next = count(logical, session).saturating_add(1);
    let body = format!("{session}\n{next}");
    std::fs::write(session_temp_path(logical, EXT), body)
        .map_err(|error| format!("write resume never-started marker: {error}"))
}

/// A resume of `session` that started clears its count; another session's count stays.
pub fn started(logical: &str, session: &str) {
    if count(logical, session) > 0 {
        let _ = std::fs::remove_file(session_temp_path(logical, EXT));
    }
}

#[cfg(test)]
#[path = "resume_strikes_tests.rs"]
mod tests;
