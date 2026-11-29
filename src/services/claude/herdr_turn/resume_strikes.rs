//! Resumes of one Claude session that a never-started close ended, counted in a marker beside the
//! channel's session markers so a restart judges the same; `LIMIT` in a row end its resumes.
use crate::services::tmux_common::session_temp_path;

const EXT: &str = "resume_never_started";
/// Never-started resumes of one session in a row after which its next launch starts fresh.
const LIMIT: u32 = 2;

/// Whether a launch may resume `session`: not after `LIMIT` never-started resumes in a row, when
/// the channel is told once that it starts fresh instead.
pub fn resumable(pool: Option<&sqlx::PgPool>, channel: u64, logical: &str, session: &str) -> bool {
    if count(logical, session) < LIMIT {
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
    write_count(logical, session, count(logical, session).saturating_add(1))
}

fn write_count(logical: &str, session: &str, count: u32) -> Result<(), String> {
    let body = format!("{session}\n{count}");
    std::fs::write(session_temp_path(logical, EXT), body)
        .map_err(|error| format!("write resume never-started marker: {error}"))
}

/// A resume of `session` that started clears its count; another session's count stays.
pub fn started(logical: &str, session: &str) {
    if count(logical, session) > 0
        && let Err(error) = write_count(logical, session, 0)
    {
        tracing::warn!(logical, %error, "started resume count not cleared");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::claude::fresh_notice::posted_for_tests;

    const CHANNEL: u64 = 9_000_000_008_521;
    const LOGICAL: &str = "adk-i8521-resume-strikes";

    fn session() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    // Two never-started resumes of one session in a row send the third launch fresh, told once.
    #[test]
    fn two_never_started_resumes_in_a_row_start_the_next_launch_fresh_with_one_notice() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let lost = session();
        retired(LOGICAL, &lost).unwrap();
        assert!(resumable(None, CHANNEL, LOGICAL, &lost));
        retired(LOGICAL, &lost).unwrap();
        assert!(!resumable(None, CHANNEL, LOGICAL, &lost));
        assert!(!resumable(None, CHANNEL, LOGICAL, &lost));
        assert_eq!(posted_for_tests(&lost), 1);
    }

    // A resume that started between two never-started ones resets the count.
    #[test]
    fn a_started_resume_resets_the_count() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let kept = session();
        retired(LOGICAL, &kept).unwrap();
        started(LOGICAL, &kept);
        retired(LOGICAL, &kept).unwrap();
        assert!(resumable(None, CHANNEL, LOGICAL, &kept));
        assert_eq!(posted_for_tests(&kept), 0);
    }

    // Never-started resumes of different sessions never add up.
    #[test]
    fn never_started_resumes_of_other_sessions_do_not_add_up() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (first, second) = (session(), session());
        retired(LOGICAL, &first).unwrap();
        retired(LOGICAL, &second).unwrap();
        retired(LOGICAL, &first).unwrap();
        assert!(resumable(None, CHANNEL, LOGICAL, &first));
        assert!(resumable(None, CHANNEL, LOGICAL, &second));
        assert_eq!(posted_for_tests(&first) + posted_for_tests(&second), 0);
    }
}
