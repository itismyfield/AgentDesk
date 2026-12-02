/// Stale-resume error detection helpers.
///
/// These functions detect "resume target gone" errors that fire when a
/// provider session has expired, been GC'd, or otherwise become unknown to
/// the CLI on the other side of `--resume` / `--resume-session-id`. The
/// caller — `turn_bridge::mod` — uses the signal to clear the cached
/// `claude_session_id` / `raw_provider_session_id` and re-dispatch the same
/// user turn with a fresh session (issue #2090).
///
/// Two provider surfaces are covered:
///   - **claude CLI**: emits `"Error: No conversation found ..."` when its
///     local `~/.claude/projects/.../<id>.jsonl` session file is missing.
///   - **codex CLI**: emits `"session not found"`, `"could not find session"`,
///     `"Failed to resume"` and similar phrases when its rollout/session
///     store has GC'd the id.
///
/// The phrase set is deliberately narrow to avoid eating unrelated failures.
/// `is_valid_session_id` already rejects malformed ids before launch, so we
/// do NOT match `"invalid session"`-shaped strings — those belong to the
/// pre-flight format validator, not this post-flight resume-failure detector.
pub(super) fn contains_stale_resume_error_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    // Phrase set audited against the actual codex CLI binary
    // (`@openai/codex` 0.130.0). Several seemingly-relevant fragments
    // collide with non-stale codex internal log lines and must NOT be
    // re-added — they are listed here as a "do not add" guard:
    //   - `failed to resume` (un-narrowed) → matches `failed to resume
    //      descendant thread / local thread recorder / live thread for
    //      selection`.
    //   - `session not found` → matches `fuzzy file search session not
    //      found`, `Session not found for request_id`, `Session not found
    //      for thread_id`.
    //   - `unknown session id` → matches codex's exec-server
    //      `file_system_handler.rs` error path.
    //   - `cannot resume thread` / `error resuming thread` → both live in
    //      codex's busy-state cluster (`cannot resume thread ... with history
    //      while it is already running`) and surface concurrency conflicts,
    //      not stale-resume failures.
    //   - `failed to resume session` → matches codex's
    //      `Failed to resume session from <path>` config/app-server load
    //      failure, which is unrelated to a GC'd session id.
    // The shortlist below is the residue that grepped clean against the
    // codex binary while still covering the real resume-target-gone surface
    // for both providers.
    const STALE_PHRASES: &[&str] = &[
        // claude CLI surface (current + a couple of defensive variants).
        "no conversation found",
        "error: no conversation",
        "conversation not found",
        // Generic / codex resume-target-gone phrases — tight enough that
        // codex internals don't false-match.
        "could not find session",
        "could not find conversation",
        "session does not exist",
        "no session with id",
        // Additional codex 0.130.0 user-facing strings that surface when the
        // rollout/session/thread store has GC'd the resume target.
        "no saved session found with id",
        "no rollout found for conversation id",
        // AgentDesk direct-TUI tail surface: Codex accepted a resume launch but
        // never produced/updated a matching rollout transcript for that resume.
        "timeout waiting for codex resumed rollout transcript",
    ];
    STALE_PHRASES.iter().any(|p| lower.contains(p))
}

pub fn result_event_has_stale_resume_error(value: &serde_json::Value) -> bool {
    if value.get("type").and_then(|v| v.as_str()) != Some("result") {
        return false;
    }

    let subtype = value.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
    let is_error = value
        .get("is_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || subtype.starts_with("error");
    if !is_error {
        return false;
    }

    if value
        .get("result")
        .and_then(|v| v.as_str())
        .map(contains_stale_resume_error_text)
        .unwrap_or(false)
    {
        return true;
    }

    value
        .get("errors")
        .and_then(|v| v.as_array())
        .map(|errors| {
            errors.iter().any(|err| {
                err.as_str()
                    .map(contains_stale_resume_error_text)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn output_file_has_stale_resume_error_after_offset(
    output_path: &str,
    start_offset: u64,
) -> bool {
    let Ok(bytes) = std::fs::read(output_path) else {
        return false;
    };
    let start = usize::try_from(start_offset)
        .ok()
        .map(|offset| offset.min(bytes.len()))
        .unwrap_or(bytes.len());

    String::from_utf8_lossy(&bytes[start..])
        .lines()
        .any(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return false;
            }
            serde_json::from_str::<serde_json::Value>(trimmed)
                .ok()
                .map(|value| result_event_has_stale_resume_error(&value))
                .unwrap_or(false)
        })
}

pub fn stream_error_has_stale_resume_error(message: &str, stderr: &str) -> bool {
    contains_stale_resume_error_text(message) || contains_stale_resume_error_text(stderr)
}

pub fn stream_error_requires_terminal_session_reset(message: &str, stderr: &str) -> bool {
    let lower = format!("{} {}", message, stderr).to_ascii_lowercase();
    // A StreamJson process that produced no output cannot safely be resumed.
    // Its persisted selector is the only repeatable input across attempts, so
    // retain neither it nor the in-memory provider session for the next turn.
    lower.contains(crate::services::stream_json_cli::runner::NO_OUTPUT_ERROR_MARKER)
        || lower.contains("qwen session could not be recovered after retry")
        || lower.contains("qwen stream ended without a terminal result")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_codex_stale_phrases() {
        // Codex phrasing varies across releases. The matcher captures the
        // tight substrings that don't collide with codex internal strings
        // (verified by codex review against the 0.130.0 binary).
        assert!(contains_stale_resume_error_text(
            "could not find session with id xyz"
        ));
        assert!(contains_stale_resume_error_text(
            "could not find conversation for resume target"
        ));
        assert!(contains_stale_resume_error_text(
            "session does not exist on this host"
        ));
        assert!(contains_stale_resume_error_text(
            "no session with id matching the resume request"
        ));
        // codex 0.130.0 user-facing surface strings.
        assert!(contains_stale_resume_error_text(
            "No saved session found with ID aaaa-bbbb-cccc"
        ));
        assert!(contains_stale_resume_error_text(
            "no rollout found for conversation id 42"
        ));
        assert!(contains_stale_resume_error_text(
            "Timeout waiting for Codex resumed rollout transcript under /Users/kunkun/.codex/sessions"
        ));
    }

    #[test]
    fn terminal_reset_matchers_cover_no_output_and_existing_provider_failures() {
        assert!(stream_error_requires_terminal_session_reset(
            "[stream-json-no-output] StreamJson CLI produced no output for 90 seconds",
            ""
        ));
        assert!(stream_error_requires_terminal_session_reset(
            "Qwen session could not be recovered after retry",
            ""
        ));
        assert!(stream_error_requires_terminal_session_reset(
            "",
            "Qwen stream ended without a terminal result"
        ));
        assert!(!stream_error_requires_terminal_session_reset(
            "claude error: no conversation found",
            ""
        ));
    }
}
