pub(crate) mod claude_footer;
pub mod runtime_activity;
pub mod runtime_hint_fence;
mod session_markers;
#[cfg(unix)]
pub mod spawn_markers;
#[cfg(any(test, feature = "test-support"))]
pub use session_markers::write_tmux_runtime_kind_marker;
pub use session_markers::{
    AuthMarkers, advance_claude_session_auth, claude_session_auth,
    resolve_tmux_runtime_kind_marker, tmux_session_auth_profile_matches,
};
#[cfg(unix)]
pub use session_markers::{
    claude_session_auth_matches, write_claude_session_auth,
    write_tmux_runtime_kind_marker_under_fence,
};

use std::fs::File;
use std::path::Path;

use crate::services::claude_tui::busy_inject::screen as claude_screen;
pub use crate::services::claude_tui::busy_inject::screen::CLAUDE_TUI_READINESS_SCAN_LINES;
use crate::services::session_host::{
    CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT, TmuxSourceAuthority, legacy_tmp_session_path,
    session_temp_path, with_tmux_source_authority,
};

const CLAUDE_TUI_READY_SCAN_LINES: usize = 12;
const CLAUDE_TUI_READY_BANNER: &str = "Ready for input (type message + Enter)";
const CLAUDE_TUI_PROMPT_MARKER: &str = "\u{276f}";

fn trim_prompt_line(line: &str) -> &str {
    line.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{00a0}')
}

pub fn tmux_capture_indicates_claude_tui_prompt_marker(capture: &str) -> bool {
    claude_screen::has_prompt(&claude_screen::recent(capture))
}

/// Strict modal veto for machine steering. Normal busy chrome (including
/// `esc to interrupt` and the persistent `bypass permissions` footer) is not a
/// modal. Permission approval cards, startup/resume selectors, and generic
/// confirmation selectors are rejected before any machine key is sent.
pub fn tmux_capture_indicates_claude_tui_interactive_modal(capture: &str) -> bool {
    claude_screen::controls(capture).modal
}

pub fn tmux_capture_indicates_claude_tui_ready_for_input(capture: &str) -> bool {
    let active_forward = claude_screen::recent(capture);
    if active_forward
        .iter()
        .any(|line| line.contains(CLAUDE_TUI_READY_BANNER))
    {
        return true;
    }
    if tmux_recent_lines_show_claude_tui_active_work(&active_forward) {
        return false;
    }
    claude_screen::has_prompt(&active_forward)
}

/// #3107: inflight-INDEPENDENT "the pane is in an active TUI turn" signal.
///
/// A multi-step agentic Claude TUI turn can lose its dcserver inflight mid-turn
/// (a momentary idle observation between tool calls trips the completion gate,
/// commits, and clears inflight) while the pane keeps producing assistant
/// output. Once inflight is gone every later batch is treated as ownerless and
/// suppressed (`should_skip_streaming_placeholder_without_inflight` /
/// `should_suppress_post_terminal_output_without_inflight`), so the live turn
/// goes dark even though the watcher is still alive.
///
/// This predicate gives the suppression/reclaim paths a way to tell a genuinely
/// finished turn (returned to ready-for-input, or showing idle-suggestion
/// chrome — the real post-finish ghost noise we DO want to suppress) apart from
/// a live turn that merely lost its inflight.
///
/// #3107 codex re-review (P2#1): the original definition was
/// `!ready_for_input && !idle_suggestion`, i.e. it treated the *absence* of
/// idle markers as "streaming". That false-positived on every pane that is
/// neither idle-marked nor busy: a scrolled pane, an error screen, a
/// non-Claude-TUI pane, or a generic prompt-waiting pane all read as
/// "streaming" → spurious un-suppress + re-acquire + reclaim-block. We now
/// require a POSITIVE Claude-TUI busy signal, not merely the absence of idle
/// chrome. `true` means: the pane IS a Claude TUI showing an active/busy
/// indicator AND is not ready-for-input ⇒ a live turn that lost its inflight.
/// Anything ambiguous (blank / error / scrolled / non-Claude / generic prompt)
/// biases to `false` (keep suppressing) — the safe direction.
pub fn tmux_capture_indicates_claude_tui_actively_streaming(capture: &str) -> bool {
    if capture.trim().is_empty() {
        return false;
    }
    if tmux_capture_indicates_claude_tui_ready_for_input(capture) {
        return false;
    }
    // Positive busy signal required (bias to FALSE/suppress when ambiguous).
    tmux_capture_indicates_claude_tui_busy(capture)
}

/// #3107 codex re-review (P2#1, F2): a POSITIVE "Claude TUI is mid-response
/// right now" signal that requires Claude-TUI-SPECIFIC CHROME, not generic
/// words. The previous implementation accepted any recent line containing the
/// bare substrings `processing` / `thinking` / `running`. Those words routinely
/// appear in ASSISTANT BODY TEXT (e.g. the model writing "the test is
/// running…") and in non-Claude program output, so a finished or even
/// non-Claude pane could read as "actively streaming" → wrongly un-suppress /
/// re-acquire / block reclaim.
///
/// The reliable in-progress markers the Claude TUI actually RENDERS are:
///   1. the `esc to interrupt` footer — the strongest, unambiguous signal; it
///      only renders while a turn is in flight; and
///   2. structured spinner chrome — a leading spinner glyph, a compact status
///      phrase, and an ellipsis, optionally followed by duration/token/interrupt
///      chrome. This admits multi-word and earliest truncated frames without a
///      fixed verb allowlist while excluding ordinary prose and balanced fenced
///      examples.
/// Plus the explicit `⏺ Running command / Searching for / Reading / Editing …`
/// active-work markers via `tmux_recent_lines_show_claude_tui_active_work`.
///
/// Bare `processing`/`thinking`/`running` NOT anchored to spinner structure or
/// the `esc to interrupt` footer are DROPPED. Anything that is not a
/// recognizable Claude-TUI in-progress frame biases to FALSE.
pub fn tmux_capture_indicates_claude_tui_busy(capture: &str) -> bool {
    let recent = claude_screen::recent(capture);
    !recent.is_empty()
        && (tmux_recent_lines_show_claude_tui_interrupt_chrome(&recent)
            || tmux_capture_indicates_claude_tui_structured_spinner(capture)
            || tmux_recent_forward_lines_show_claude_tui_active_work(&recent))
}

/// A conservative live-turn signal for Claude TUI spinner chrome. The status
/// line must have a spinner glyph, a compact status phrase, and an ellipsis.
/// Parenthesized duration/interrupt chrome is a strong positive signal, while an
/// early suffix-free frame must use a known work-status shape or phrase.
/// Only candidates inside a fence pair that is balanced in this capture are
/// excluded. An unmatched fence can be a closing fence whose opener scrolled
/// away, so it must not hide later live status chrome.
pub fn tmux_capture_indicates_claude_tui_structured_spinner(capture: &str) -> bool {
    let lines = capture.lines().collect::<Vec<_>>();
    let recent_start = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .rev()
        .nth(CLAUDE_TUI_READINESS_SCAN_LINES.saturating_sub(1))
        .map(|(index, _)| index)
        .unwrap_or(0);
    let balanced_fences = claude_tui_balanced_markdown_fence_ranges(&lines);
    lines.iter().enumerate().any(|(index, line)| {
        index >= recent_start
            && !balanced_fences
                .iter()
                .any(|(open, close)| index > *open && index < *close)
            && tmux_line_is_claude_tui_structured_spinner(trim_prompt_line(line))
    })
}

/// #3521: `true` when the Claude TUI pane shows a BACKGROUND AGENT still pending — the
/// `✻ Waiting for N background agent(s) to finish` footer, or a fresh `Backgrounded agent`
/// spawn line. Distinct from `tmux_capture_indicates_claude_tui_busy`: a detached background
/// agent leaves the FOREGROUND turn JSONL-idle (no `esc to interrupt`, no spinner) while it
/// keeps running, so the completion gate must treat this as not-yet-idle to keep the live
/// footer/turn alive — otherwise the turn finalizes and the panel vanishes mid-run (#3521).
/// Markers are TUI chrome (`waiting for` + `background agent`, or `backgrounded agent`),
/// anchored tightly so assistant body text that merely mentions a "background agent" (e.g.
/// the voice handoff line) does NOT trip a false keep-alive.
pub(crate) fn tmux_capture_indicates_claude_tui_background_agent_pending(capture: &str) -> bool {
    let recent = claude_screen::recent(capture).join("\n");
    !crate::services::claude_tui::prompt_readiness::claude_tui_background_agent_status_line_indexes(
        &recent,
    )
    .is_empty()
}

fn is_claude_tui_spinner_glyph(glyph: char) -> bool {
    const SPINNER_GLYPHS: [char; 8] = ['·', '✢', '✳', '✶', '✻', '✽', '✦', '∗'];
    SPINNER_GLYPHS.contains(&glyph)
}

fn line_has_claude_tui_interrupt_chrome(line: &str) -> bool {
    let line = trim_prompt_line(line);
    let lower = line.to_ascii_lowercase();
    let Some(interrupt_start) = lower.find("esc to interrupt") else {
        return false;
    };
    let after_interrupt = &line[interrupt_start + "esc to interrupt".len()..];
    // Complete footer chrome ends at its closing parenthesis. Any trailing
    // non-whitespace turns the line into assistant prose quoting the footer.
    if after_interrupt.trim() != ")" {
        return false;
    }
    let before_interrupt = &line[..interrupt_start];
    let has_status_group = before_interrupt.starts_with('(')
        && !before_interrupt[1..].contains(')')
        && before_interrupt[1..].contains('·');
    let spinner_prefix = line.chars().next().is_some_and(is_claude_tui_spinner_glyph);
    has_status_group || (spinner_prefix && lower[..interrupt_start].contains('…'))
}

fn lines_reconstruct_claude_tui_interrupt_chrome(first: &str, second: &str) -> bool {
    let mut combined = String::with_capacity(first.len() + second.len());
    combined.push_str(trim_prompt_line(first));
    combined.push_str(trim_prompt_line(second));
    line_has_claude_tui_interrupt_chrome(&combined)
}

fn tmux_lines_after_claude_prompt_have_interrupt_footer(lines: &[&str]) -> bool {
    // The composer's border starts at column 0; an indented one is a draft's continuation text.
    let Some(bottom) = lines.iter().position(|line| {
        let border = trim_prompt_line(line);
        !line.starts_with(char::is_whitespace)
            && border.chars().count() >= 8
            && border.chars().all(|ch| ch == '─')
    }) else {
        return false;
    };
    lines[bottom + 1..]
        .iter()
        .any(|line| claude_footer::bypass_interrupt(line) == Some(true))
}

pub fn tmux_recent_lines_show_claude_tui_interrupt_chrome(lines: &[&str]) -> bool {
    let footer = lines
        .iter()
        .rposition(|line| trim_prompt_line(line).starts_with(CLAUDE_TUI_PROMPT_MARKER))
        .is_some_and(|prompt| {
            tmux_lines_after_claude_prompt_have_interrupt_footer(&lines[prompt + 1..])
        });
    footer
        || lines.iter().enumerate().any(|(index, line)| {
            line_has_claude_tui_interrupt_chrome(line)
                || index.checked_sub(1).is_some_and(|previous_index| {
                    lines_reconstruct_claude_tui_interrupt_chrome(lines[previous_index], line)
                })
        })
}

fn claude_tui_markdown_fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = trim_prompt_line(line).trim_start_matches(|character: char| {
        matches!(character, '│' | '┃' | '┆' | '┊' | '▏' | '▕')
    });
    let trimmed = trimmed.trim_start();
    let marker = trimmed.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let length = trimmed
        .chars()
        .take_while(|character| *character == marker)
        .count();
    (length >= 3).then_some((marker, length))
}

fn claude_tui_balanced_markdown_fence_ranges(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open_fence = None;
    for (index, line) in lines.iter().enumerate() {
        let Some(marker) = claude_tui_markdown_fence_marker(line) else {
            continue;
        };
        match open_fence {
            Some((open_index, open_char, open_len))
                if marker.0 == open_char && marker.1 >= open_len =>
            {
                ranges.push((open_index, index));
                open_fence = None;
            }
            None => open_fence = Some((index, marker.0, marker.1)),
            _ => {}
        }
    }
    ranges
}

fn tmux_line_is_claude_tui_structured_spinner(line: &str) -> bool {
    let line = line.trim_start();
    let mut chars = line.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !is_claude_tui_spinner_glyph(first) {
        return false;
    }

    let rest = chars.as_str().trim_start();
    let (status, suffix) = if let Some(status_end) = rest.find('…') {
        (&rest[..status_end], &rest[status_end + '…'.len_utf8()..])
    } else if let Some(status_end) = rest.find("...") {
        (&rest[..status_end], &rest[status_end + 3..])
    } else {
        return false;
    };
    let status = status.trim();
    if !claude_tui_spinner_status_phrase_is_compact(status) {
        return false;
    }
    if !claude_tui_spinner_status_is_known(status) {
        return false;
    }
    let suffix = suffix.trim_start();
    if suffix.is_empty() {
        return true;
    }
    if !suffix.starts_with('(') {
        return false;
    }
    line_has_claude_tui_spinner_status_fragment(suffix)
}

fn claude_tui_spinner_status_phrase_is_compact(status: &str) -> bool {
    !status.is_empty()
        && status.chars().count() <= 48
        && status.split_whitespace().count() <= 5
        && status.chars().all(|character| {
            character.is_alphanumeric()
                || matches!(character, ' ' | '-' | '_' | '/' | ':' | '\'' | '’')
        })
}

fn claude_tui_spinner_status_is_known(status: &str) -> bool {
    const SPECIAL_STATUSES: [&str; 3] = [
        "Beboppin'",
        "Compacting conversation",
        "Mapping distant galaxies",
    ];
    if SPECIAL_STATUSES
        .iter()
        .any(|candidate| status.eq_ignore_ascii_case(candidate))
    {
        return true;
    }
    !status.chars().any(char::is_whitespace) && status.to_ascii_lowercase().ends_with("ing")
}

fn line_has_claude_tui_spinner_status_fragment(line: &str) -> bool {
    let Some(open) = line.find('(') else {
        return false;
    };
    let after_open = &line[open + 1..];
    let (group, closed) = if let Some(close) = after_open.find(')') {
        if !after_open[close + 1..].trim().is_empty() {
            return false;
        }
        (&after_open[..close], true)
    } else {
        (after_open, false)
    };
    let lower = group.to_ascii_lowercase();
    let has_status = lower.contains("esc to interrupt")
        || lower.contains("tokens")
        || group.contains('·')
        || group
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(is_claude_tui_duration_token);
    has_status && (closed || !group.trim().is_empty())
}

fn is_claude_tui_duration_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 2
        && matches!(bytes[bytes.len() - 1], b's' | b'm')
        && bytes[..bytes.len() - 1]
            .iter()
            .all(|byte| byte.is_ascii_digit())
}

fn tmux_recent_lines_show_claude_tui_active_work(forward: &[&str]) -> bool {
    // Prompt-marker detection intentionally consumes only decisive in-flight
    // chrome. A suffix-free early spinner can coexist briefly with an already
    // painted empty composer, so it remains marker-ready here; the final
    // readiness boundary independently applies the full structured-spinner busy
    // veto to the same capture.
    tmux_recent_lines_show_claude_tui_interrupt_chrome(forward)
        || tmux_recent_forward_lines_show_claude_tui_active_work_without_spinner(forward)
}

fn tmux_recent_forward_lines_show_claude_tui_active_work(lines: &[&str]) -> bool {
    lines
        .iter()
        .any(|line| tmux_line_is_claude_tui_structured_spinner(trim_prompt_line(line)))
        || tmux_recent_forward_lines_show_claude_tui_active_work_without_spinner(lines)
}

fn tmux_recent_forward_lines_show_claude_tui_active_work_without_spinner(lines: &[&str]) -> bool {
    lines.iter().any(|line| {
        let line = trim_prompt_line(line);
        line.starts_with('⏺')
            && ((line.contains("Running ") && line.contains("command"))
                || line.contains("Searching for ")
                || line.contains("Reading ")
                || line.contains("Editing "))
    })
}

pub(crate) fn tmux_capture_indicates_generic_ready_banner(capture: &str) -> bool {
    capture
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(CLAUDE_TUI_READY_SCAN_LINES)
        .any(|l| l.contains(CLAUDE_TUI_READY_BANNER))
}

pub const CLAUDE_TUI_HOOK_SETTINGS_TEMP_EXT: &str = "claude-tui-settings.json";
pub const CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT: &str = "claude-tui.sh";
pub(crate) const CODEX_TUI_HOME_TEMP_EXT: &str = "codex-tui-home";
pub const TMUX_RUNTIME_KIND_TEMP_EXT: &str = "runtime-kind";
pub(crate) const TMUX_CHANNEL_TEMP_EXT: &str = "channel";

const TMUX_AUTH_PROFILE_TEMP_EXT: &str = "auth_profile";
const CLAUDE_SESSION_AUTH_TEMP_EXT: &str = "auth_session";

/// Delete all known session temp files for the given tmux session.
/// Idempotent — missing files are not errors. Hits both the new persistent
/// location and the legacy `/tmp/` location so cleanup is total regardless
/// of where the wrapper originally wrote.
pub fn cleanup_session_temp_files(session_name: &str) {
    #[cfg(unix)]
    let result = runtime_hint_fence::RuntimeHintFence::acquire(session_name)
        .and_then(|fence| cleanup_session_temp_files_under_fence(&fence, session_name));
    #[cfg(not(unix))]
    let result = with_tmux_source_authority(session_name, |authority| {
        cleanup_session_temp_files_under_source_authority(authority, session_name)
    });
    if let Err(error) = result {
        tracing::warn!(session_name, %error, "session temp cleanup fence refused");
    }
}

#[cfg(unix)]
pub fn cleanup_session_temp_files_under_fence(
    fence: &runtime_hint_fence::RuntimeHintFence,
    session_name: &str,
) -> Result<(), String> {
    fence.validate(session_name)?;
    with_tmux_source_authority(session_name, |authority| {
        cleanup_session_temp_files_under_source_authority(authority, session_name, fence)
    })
}

pub fn cleanup_session_temp_files_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    session_name: &str,
    #[cfg(unix)] fence: &runtime_hint_fence::RuntimeHintFence,
) -> Result<(), String> {
    #[cfg(unix)]
    fence.validate(session_name)?;
    if authority.session() != session_name {
        return Err("runtime hint cleanup source differs".into());
    }
    // All extensions we ever allocate under the session prefix.
    const EXTS: &[&str] = &[
        "jsonl",
        "input",
        "prompt",
        "owner",
        "sh",
        "generation",
        TMUX_AUTH_PROFILE_TEMP_EXT,
        CLAUDE_SESSION_AUTH_TEMP_EXT,
        // Remove the old spawn nonce so a failed respawn cannot inherit its instance key.
        "spawn_nonce",
        "exit_reason",
        TMUX_RUNTIME_KIND_TEMP_EXT,
        TMUX_CHANNEL_TEMP_EXT,
        CLAUDE_TUI_HOOK_SETTINGS_TEMP_EXT,
        CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
        CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    ];
    if EXTS.iter().chain([&CODEX_TUI_HOME_TEMP_EXT]).any(|ext| {
        std::fs::symlink_metadata(session_temp_path(session_name, ext)).is_ok()
            || std::fs::symlink_metadata(legacy_tmp_session_path(session_name, ext)).is_ok()
    }) {
        authority.invalidate();
    }
    for ext in EXTS {
        let _ = std::fs::remove_file(session_temp_path(session_name, ext));
        let _ = std::fs::remove_file(legacy_tmp_session_path(session_name, ext));
    }
    let _ = std::fs::remove_dir_all(session_temp_path(session_name, CODEX_TUI_HOME_TEMP_EXT));
    let _ = std::fs::remove_dir_all(legacy_tmp_session_path(
        session_name,
        CODEX_TUI_HOME_TEMP_EXT,
    ));
    Ok(())
}

/// Path to the owner marker file for a tmux session.
pub fn tmux_owner_path(tmux_session_name: &str) -> String {
    session_temp_path(tmux_session_name, "owner")
}

/// Path to the durable Discord channel binding for a tmux session.
pub fn tmux_channel_path(tmux_session_name: &str) -> String {
    session_temp_path(tmux_session_name, TMUX_CHANNEL_TEMP_EXT)
}

/// Persist the Discord channel owning a tmux session across dcserver restarts.
#[cfg(any(test, feature = "test-support"))]
pub fn write_tmux_channel_binding(tmux_session_name: &str, channel_id: u64) -> Result<(), String> {
    with_tmux_source_authority(tmux_session_name, |authority| {
        write_tmux_channel_binding_with_name(authority, tmux_session_name, channel_id)
    })
}

pub(crate) fn write_tmux_channel_binding_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    channel_id: u64,
) -> Result<(), String> {
    write_tmux_channel_binding_with_name(authority, authority.session(), channel_id)
}

fn write_tmux_channel_binding_with_name(
    authority: &TmuxSourceAuthority<'_>,
    tmux_session_name: &str,
    channel_id: u64,
) -> Result<(), String> {
    if channel_id == 0 {
        return Err("tmux channel binding requires a non-zero channel id".to_string());
    }
    let path = std::path::PathBuf::from(tmux_channel_path(tmux_session_name));
    let temp_path = path.with_extension("channel.tmp");
    let changed = read_tmux_channel_binding(tmux_session_name) != Some(channel_id);
    std::fs::write(&temp_path, channel_id.to_string())
        .and_then(|_| {
            if changed {
                authority.invalidate();
            }
            std::fs::rename(&temp_path, &path)
        })
        .map_err(|e| format!("Failed to write tmux channel binding: {e}"))
}

/// Read a durable Discord channel binding for a surviving tmux session.
pub fn read_tmux_channel_binding(tmux_session_name: &str) -> Option<u64> {
    std::fs::read_to_string(tmux_channel_path(tmux_session_name))
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .filter(|value: &u64| *value != 0)
}

/// Public name of the JSONL `type` field for the ready-for-input sentinel.
pub const WRAPPER_READY_FOR_INPUT_EVENT: &str = "ready_for_input";

#[cfg(unix)]
pub(crate) fn rotation_target_was_swapped(file: &File, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let opened = file.metadata()?;
    match std::fs::symlink_metadata(path) {
        Ok(entry) => Ok(entry.dev() != opened.dev() || entry.ino() != opened.ino()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

#[cfg(not(unix))]
pub(crate) fn rotation_target_was_swapped(_file: &File, _path: &Path) -> std::io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod channel_binding_tests {
    use super::*;

    #[test]
    fn channel_binding_round_trips_for_restart_recovery() {
        // `set_agentdesk_root_for_test` holds `shared_test_env_lock` for the
        // lifetime of the guard and restores `AGENTDESK_ROOT_DIR` on drop, so
        // `runtime_root` stays fixed between the write and the read below. The
        // held lock is what fixes this test, not the tempdir alone: a sibling
        // that swaps the ambient root is what used to delete the path out from
        // under it. Do not narrow this to a variant that skips the lock.
        let runtime_root = tempfile::tempdir().expect("tempdir");
        let _root_guard = crate::config::set_agentdesk_root_for_test(runtime_root.path());

        let session = "AgentDesk-claude-dm-4145-test";
        cleanup_session_temp_files(session);
        write_tmux_channel_binding(session, 1_479_235_289_540_000_000).unwrap();
        assert_eq!(
            read_tmux_channel_binding(session),
            Some(1_479_235_289_540_000_000)
        );
        cleanup_session_temp_files(session);
        assert_eq!(read_tmux_channel_binding(session), None);
    }
}

#[cfg(test)]
mod selector_overlay_tests {
    use super::*;

    #[test]
    fn selector_open_detected_for_effort_slider_footer() {
        // Claude Code 2.1.x `/effort` is a horizontal slider with a
        // `←/→ to adjust` footer while the overlay is open.
        let pane = "\
Claude Code v2.1.141

  Effort   low ─ medium ─ [high] ─ xhigh ─ max

  ←/→ to adjust · Enter to confirm · Esc to cancel";

        assert!(claude_screen::controls(pane).selector);
    }

    #[test]
    fn selector_open_detected_with_spaced_arrow_footer() {
        let pane = "\
  Effort
  ← / → to adjust   Enter to confirm";

        assert!(claude_screen::controls(pane).selector);
    }

    #[test]
    fn selector_open_false_when_only_footer_present_in_scrollback() {
        // A stale scrollback line that mentions the adjust footer but has no
        // accompanying Effort heading must not read as a live overlay.
        let pane = "\
Claude Code v2.1.141

  README: press ←/→ to adjust the carousel
❯
  ⏵⏵ bypass permissions on";

        assert!(!claude_screen::controls(pane).selector);
    }

    #[test]
    fn selector_open_false_when_only_effort_word_present() {
        // A line that merely mentions "effort" without the adjust footer is
        // not a live slider overlay either.
        let pane = "\
Claude Code v2.1.141

⏺ I adjusted the effort estimate in the doc.
❯
  ⏵⏵ bypass permissions on";

        assert!(!claude_screen::controls(pane).selector);
    }

    #[test]
    fn selector_open_false_for_plain_ready_prompt() {
        let pane = "\
Claude Code v2.1.141

❯
  CLAUDE.md: 1, MCP: 2 │ Tools: 0 done
  ⏵⏵ bypass permissions on";

        assert!(!claude_screen::controls(pane).selector);
    }

    #[test]
    fn selector_open_false_for_composer_draft_mentioning_adjust() {
        // A draft that merely contains the word "adjust" without the slider
        // arrow footer must not be mistaken for an open slider overlay.
        let pane = "\
Claude Code v2.1.141

❯ adjust the layout margins
  CLAUDE.md: 1, MCP: 2 │ Tools: 0 done";

        assert!(!claude_screen::controls(pane).selector);
    }
}

#[cfg(test)]
mod sentinel_tests {
    use super::*;
    use crate::services::session_host;

    /// `true` when `line` is a Claude TUI spinner progress footer: a leading spinner
    /// glyph (the rotating set the TUI cycles through) directly followed by a work
    /// verb. Anchoring the verb to the spinner glyph is what distinguishes the TUI
    /// chrome from the same verb appearing in assistant body text.
    fn tmux_line_is_claude_tui_spinner_progress(line: &str) -> bool {
        let line = line.trim_start();
        let mut chars = line.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !is_claude_tui_spinner_glyph(first) {
            return false;
        }
        // The remainder after the glyph (and its following space) must lead with a
        // work verb the TUI uses for the streaming footer. Completed-work summaries
        // (`✻ Churned for 4m 56s`, `✻ Worked for 2s`) use a past-tense "<verb> for
        // <duration>" shape and must NOT count as in-progress.
        let rest = chars.as_str().trim_start();
        let lower = rest.to_ascii_lowercase();
        if lower.contains(" for ") && !lower.contains("esc to interrupt") {
            return false;
        }
        const WORK_VERBS: [&str; 7] = [
            "actioning",
            "musing",
            "thinking",
            "processing",
            "running",
            "crunching",
            "churning",
        ];
        if !WORK_VERBS.iter().any(|verb| lower.starts_with(verb)) {
            return false;
        }
        // #3107 codex re-review (F2): the leading glyph + work verb alone is NOT
        // enough — a plain assistant sentence that happens to begin with a spinner
        // glyph and a verb (e.g. `· Thinking through the problem and running the
        // tests`) would otherwise read as the streaming footer. The REAL Claude TUI
        // spinner line ALWAYS carries a status SUFFIX — it renders like
        // `✻ Thinking… (12s · ↑ 1.2k tokens · esc to interrupt)`. Require at least
        // one of those status markers so assistant prose can't trip it:
        //   - the literal `esc to interrupt`, OR
        //   - a parenthesized TUI status group containing a duration (`<N>s` /
        //     `<N>m`), a `tokens` count, and/or the `·` separator the TUI uses.
        if line_has_claude_tui_interrupt_chrome(line) {
            return true;
        }
        line_has_claude_tui_spinner_status_group(line)
    }

    /// `true` when `line` contains the parenthesized status group the Claude TUI
    /// spinner footer renders next to the work verb, e.g.
    /// `(12s · ↑ 1.2k tokens · esc to interrupt)`. The group must carry at least one
    /// of: a duration token (`<N>s` / `<N>m`), a `tokens` count, or the interior `·`
    /// separator the TUI draws between status fields. A bare parenthetical in
    /// assistant prose (no such marker) does NOT qualify.
    fn line_has_claude_tui_spinner_status_group(line: &str) -> bool {
        let Some(open) = line.find('(') else {
            return false;
        };
        let after_open = &line[open + 1..];
        let Some(close_rel) = after_open.find(')') else {
            return false;
        };
        if !after_open[close_rel + 1..].trim().is_empty() {
            return false;
        }
        let group = &after_open[..close_rel];
        let lower = group.to_ascii_lowercase();
        if lower.contains("esc to interrupt") || lower.contains("tokens") || group.contains('·') {
            return true;
        }
        // A standalone duration token such as `12s` / `4m` inside the group.
        group
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(is_claude_tui_duration_token)
    }

    #[cfg(unix)]
    #[test]
    fn agentdesk_temp_dir_ensures_sessions_dir_once_per_runtime_root() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mode = |dir: &Path| std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        let first_root = tempfile::tempdir().expect("first root");
        let second_root = tempfile::tempdir().expect("second root");

        {
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                first_root.path(),
            );
            let dir = std::path::PathBuf::from(session_host::agentdesk_temp_dir());
            assert_eq!(dir, first_root.path().join("runtime/sessions"));
            assert_eq!(mode(&dir), 0o700);

            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            for _ in 0..8 {
                let _ = session_temp_path("issue-8385-sess", "jsonl");
                let _ = session_host::agentdesk_temp_dir();
            }
            assert_eq!(
                mode(&dir),
                0o755,
                "repeat path builds for the same runtime root must not redo the sessions dir ensure"
            );
        }

        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            second_root.path(),
        );
        let dir = std::path::PathBuf::from(session_host::agentdesk_temp_dir());
        assert_eq!(dir, second_root.path().join("runtime/sessions"));
        assert_eq!(mode(&dir), 0o700, "a new runtime root must be ensured");

        use std::os::unix::fs::MetadataExt;
        if std::fs::metadata(second_root.path()).unwrap().uid() == 0 {
            return;
        }
        let failing_root = tempfile::tempdir().expect("failing root");
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            failing_root.path(),
        );
        let dir = failing_root.path().join("runtime/sessions");
        std::fs::create_dir(failing_root.path().join("runtime")).unwrap();
        std::os::unix::fs::symlink("/", &dir).unwrap();
        let _ = session_host::agentdesk_temp_dir();
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = session_host::agentdesk_temp_dir();
        assert_eq!(
            mode(&dir),
            0o700,
            "a sessions dir whose permission setup failed must not count as ensured"
        );
    }

    #[test]
    fn claude_ready_prompt_rejects_active_work_chrome() {
        let capture = "\
⏺ Running 1 shell command…
· Actioning… (4m 7s · ↓ 9.4k tokens)
  ⎿  Tip: Use /btw to ask a quick side question without interrupting Claude's
     current work
─────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
─────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ █░░░░░░░░░ │ 7%
  CLAUDE.md: 1, MCP: 2 │ Tools: 12 done
  ⏵⏵ bypass permissions on";

        assert!(!tmux_capture_indicates_claude_tui_ready_for_input(capture));
    }

    #[test]
    fn claude_ready_prompt_accepts_idle_empty_prompt() {
        let capture = "\
✻ Churned for 4m 56s
─────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
─────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ █░░░░░░░░░ │ 7%
  CLAUDE.md: 1, MCP: 2 │ Tools: 17 done
  ⏵⏵ bypass permissions on";

        assert!(tmux_capture_indicates_claude_tui_ready_for_input(capture));
    }

    #[test]
    fn claude_ready_prompt_accepts_submitted_prompt_with_idle_footer() {
        let capture = "\
✻ Crunched for 32s
─────────────────────────────────────────────────────────────────────────────
❯\u{00a0}claude-e 추가 채널 확장 진행해
─────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ █░░░░░░░░░ │ 5%
  CLAUDE.md: 1, MCP: 2 │ Tools: 4 done
  ⏵⏵ bypass permissions on (shift+tab to cycle) · ← for agents";

        assert!(tmux_capture_indicates_claude_tui_ready_for_input(capture));
    }

    #[test]
    fn claude_ready_prompt_accepts_zero_tool_idle_and_draft_panes() {
        let ready = ["", "unfinished draft"].map(|text| {
            let pane = format!(
                "⏺ previous response
✻ Brewed for 2s
─────────────────────────────────────────────────────────────────────────────
❯\u{00a0}{text}
─────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ ██░░░░░░░░ │ 24%
  CLAUDE.md: 1, MCP: 2 │ Tools: 0 done
  ⏵⏵ bypass permissions on"
            );
            tmux_capture_indicates_claude_tui_ready_for_input(&pane)
        });
        assert_eq!(ready, [true, true]);
    }

    #[test]
    fn actively_streaming_detects_busy_pane_with_esc_to_interrupt() {
        // #3107: a live agentic turn that lost its inflight — the pane still
        // shows the busy/"esc to interrupt" marker and is producing.
        let capture = "\
⏺ Running 1 shell command…
· Actioning… (4m 7s · esc to interrupt)
─────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
─────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ █░░░░░░░░░ │ 7%";

        assert!(!tmux_capture_indicates_claude_tui_ready_for_input(capture));
        assert!(tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_rejects_ready_for_input_pane() {
        // A genuinely finished turn returned to ready-for-input: not streaming.
        let capture = "\
✻ Churned for 4m 56s
─────────────────────────────────────────────────────────────────────────────
❯\u{00a0}
─────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ █░░░░░░░░░ │ 7%
  CLAUDE.md: 1, MCP: 2 │ Tools: 17 done
  ⏵⏵ bypass permissions on";

        assert!(tmux_capture_indicates_claude_tui_ready_for_input(capture));
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_rejects_idle_suggestion_chrome() {
        // Idle-suggestion chrome is real post-finish ghost noise, not a live
        // turn — must not be treated as actively streaming.
        let capture = "\
⏺ TUI-E2E marker
✻ Worked for 2s
────────────────────────────────────────────────────────────────────────────
❯\u{00a0}좋아, 잘 동작하네
────────────────────────────────────────────────────────────────────────────
  🤖 Opus(H) │ ░░░░░░░░░░ │ 4%
  CLAUDE.md: 1, MCP: 2 │ Tools: 0 done
  ⏵⏵ bypass permissions on";

        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_rejects_empty_capture() {
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(""));
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            "   \n  \n"
        ));
    }

    // #3107 codex re-review (P2#1): the original `!ready && !idle` definition
    // false-positived any pane that was merely not-idle as "streaming". The
    // tightened definition requires a POSITIVE busy signal, so a non-Claude /
    // error / scrolled / generic-prompt pane biases to FALSE (keep suppressing).
    #[test]
    fn actively_streaming_rejects_non_claude_pane() {
        // A plain shell prompt — not a Claude TUI at all — has no busy marker.
        let capture = "\
user@host ~/work %\u{00a0}
$ ls -la
total 0
$ ";
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_rejects_error_screen() {
        // An error/backtrace screen left in the pane is finished, not streaming.
        let capture = "\
thread 'main' panicked at src/lib.rs:42:9:
called `Result::unwrap()` on an `Err` value: Broken pipe
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace
error: process didn't exit successfully (exit status: 101)";
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_rejects_scrolled_pane_without_busy_marker() {
        // A scrolled-back pane showing prior assistant output with no live
        // busy/spinner marker must not read as streaming.
        let capture = "\
⏺ Here is the summary of the changes I made earlier.
  ⎿  Edited 3 files, ran the test suite, all green.
some scrolled-back prose line
another scrolled-back prose line";
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_rejects_generic_prompt_waiting_pane() {
        // A generic prompt-waiting pane (no Claude busy chrome) is ambiguous and
        // must bias to FALSE (suppress), not be relayed as streaming.
        let capture = "\
Press any key to continue . . .
> ";
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_accepts_claude_busy_spinner_verb() {
        // A real Claude TUI mid-response with a spinner verb + active-work marker
        // (no ready/idle chrome) is the genuine "live turn lost its inflight" case.
        let capture = "\
⏺ Reading src/main.rs
· Musing… (12s · ↓ 2.1k tokens)";
        assert!(tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    // #3107 codex re-review (P2, F2): the busy classifier previously accepted any
    // recent line containing the bare substrings `running`/`processing`/`thinking`.
    // Those words appear in normal ASSISTANT BODY text, so a pane that has
    // finished but still shows such prose was mis-read as streaming. The marker
    // must be Claude-TUI chrome (spinner glyph / `esc to interrupt`), not a word.
    #[test]
    fn actively_streaming_rejects_assistant_body_with_busy_words_but_no_chrome() {
        // Assistant body text mentions "running" / "processing" / "thinking" but
        // there is NO `esc to interrupt` footer and NO spinner progress line.
        let capture = "\
⏺ I checked the build: the test suite is running in CI and the worker is
  still processing the queue while thinking through the edge cases.
some more scrolled-back assistant prose
another line of prior output";
        assert!(!tmux_capture_indicates_claude_tui_busy(capture));
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn background_agent_pending_detects_chrome_not_body_text() {
        // #3521: the `✻ Waiting for N background agent to finish` footer and the
        // `Backgrounded agent` spawn line ARE detected (keep the turn/footer alive);
        // foreground-idle panes and assistant prose merely mentioning a background
        // agent are NOT (no false keep-alive → no stuck turn).
        assert!(tmux_capture_indicates_claude_tui_background_agent_pending(
            "⏺ reading docs\n✻ Waiting for 1 background agent to finish\n────────────────────────────────────────────────────\n❯ "
        ));
        assert!(tmux_capture_indicates_claude_tui_background_agent_pending(
            "⏺ Agent(read story)\n  ⎿  Backgrounded agent (↓ to manage · ctrl+o to expand)\n❯ "
        ));
        assert!(!tmux_capture_indicates_claude_tui_background_agent_pending(
            "⏺ done.\n❯ \n  🤖 Opus"
        ));
        assert!(!tmux_capture_indicates_claude_tui_background_agent_pending(
            "I will hand that to the background agent.\n❯ "
        ));
        assert!(!tmux_capture_indicates_claude_tui_background_agent_pending(
            "◯ reviewer       Watching CI                         6m 13s\n\
             ◯ quoted agent status                         3m 52s\n\
             I am waiting for 3 background agents to finish."
        ));
    }

    // #3107 F2: a real Claude TUI in-progress frame keyed only on the strongest
    // marker (`esc to interrupt`) — no spinner verb, no `⏺` active-work line —
    // must still read as streaming.
    #[test]
    fn actively_streaming_accepts_esc_to_interrupt_footer_only() {
        let capture = "\
some earlier assistant prose still on screen
(13s · ↓ 1.2k tokens · esc to interrupt)";
        // Claude renders this parenthesized footer as a standalone status line
        // while a turn is active. It is intentionally sufficient busy evidence;
        // prose with the same text embedded mid-line is rejected below.
        assert!(tmux_capture_indicates_claude_tui_busy(capture));
        assert!(tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn busy_rejects_assistant_interrupt_prose_above_idle_composer() {
        let capture = "\
⏺ Press Esc to interrupt the current Claude Code turn.
✻ Baked for 2s
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2 │ Tools: 1 done";

        assert!(!tmux_capture_indicates_claude_tui_busy(capture));
        assert!(tmux_capture_indicates_claude_tui_ready_for_input(capture));

        for parenthesized_prose in [
            "\
⏺ The footer shows (12s · esc to interrupt) while the turn is running.
✻ Baked for 2s
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2 │ Tools: 1 done",
            "\
(12s · esc to interrupt) is the footer example
✻ Baked for 2s
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2 │ Tools: 1 done",
        ] {
            assert!(!tmux_capture_indicates_claude_tui_busy(parenthesized_prose));
            assert!(tmux_capture_indicates_claude_tui_ready_for_input(
                parenthesized_prose
            ));
        }
    }

    // #3107 codex re-review (F2 PARTIAL close): a spinner-progress line keyed on
    // ONLY the leading glyph + work verb still false-positived on assistant prose
    // that happens to begin with a spinner glyph and a verb. The real Claude TUI
    // spinner footer ALWAYS carries a status SUFFIX (`esc to interrupt`, a
    // duration, a token count, and/or the `·` separator). The recognizer now
    // requires that suffix, so bare prose can no longer trip it.
    #[test]
    fn actively_streaming_rejects_glyph_verb_prose_without_status_suffix() {
        // Assistant body line: leading spinner glyph + work verb, but NO Claude
        // TUI status suffix → NOT a spinner-progress footer → NOT busy.
        let capture = "\
· Thinking through the problem and running the tests
some more scrolled-back assistant prose
another line of prior output";
        assert!(!tmux_line_is_claude_tui_spinner_progress(
            "· Thinking through the problem and running the tests"
        ));
        assert!(!tmux_capture_indicates_claude_tui_busy(capture));
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }

    #[test]
    fn actively_streaming_accepts_real_spinner_with_status_suffix() {
        // The genuine Claude TUI spinner footer: glyph + verb + parenthesized
        // status group with a duration, token count, and `esc to interrupt`.
        let line = "✻ Thinking… (12s · ↑ 1.2k tokens · esc to interrupt)";
        assert!(tmux_line_is_claude_tui_spinner_progress(line));
        let capture = format!("earlier assistant prose\n{line}");
        assert!(tmux_capture_indicates_claude_tui_busy(&capture));
        assert!(tmux_capture_indicates_claude_tui_actively_streaming(
            &capture
        ));
    }

    #[test]
    fn actively_streaming_accepts_spinner_with_duration_only_status() {
        // A spinner footer whose status group carries only a bare duration token
        // (no `esc to interrupt`, no `tokens`) still qualifies.
        let line = "✻ Thinking… (12s)";
        assert!(tmux_line_is_claude_tui_spinner_progress(line));
    }

    #[test]
    fn structured_spinner_accepts_unknown_and_early_status_frames() {
        let capture = "\
earlier assistant prose
✳ Architecting…
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2 │ ⏵⏵ bypass permissions on";
        assert!(!tmux_line_is_claude_tui_spinner_progress("✳ Architecting…"));
        assert!(tmux_line_is_claude_tui_structured_spinner(
            "✳ Architecting…"
        ));
        assert!(tmux_capture_indicates_claude_tui_busy(capture));
        for line in [
            "· Thinking…",
            "✳ Beboppin'…",
            "✳ Beboppin'… (12s)",
            "✳ Dilly-dallying…",
            "✦ Mapping distant galaxies…",
            "✦ Mapping distant galaxies… (12s",
            "· Compacting conversation… (30s)",
        ] {
            assert!(
                tmux_line_is_claude_tui_structured_spinner(line),
                "live early or duration spinner must be recognized: {line}"
            );
        }
        let live_early_spinner_with_stale_prompt = "\
· Thinking…
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2";
        assert!(tmux_capture_indicates_claude_tui_ready_for_input(
            live_early_spinner_with_stale_prompt
        ));
        assert!(tmux_capture_indicates_claude_tui_busy(
            live_early_spinner_with_stale_prompt
        ));
    }

    #[test]
    fn compact_footer_displaced_bottom_composer_is_ready_4888() {
        let mut lines = vec![
            "compact summary".to_string(),
            "────────────────────────".to_string(),
            "❯".to_string(),
        ];
        lines.extend((0..30).map(|index| {
            if index == 29 {
                "  ◯ background agent finished 30s".to_string()
            } else {
                format!("  footer/status row {index}")
            }
        }));
        let capture = lines.join("\n");

        assert!(tmux_capture_indicates_claude_tui_ready_for_input(&capture));
    }

    #[test]
    fn displaced_composer_does_not_override_foreground_spinner_veto_4888() {
        let mut lines = vec![
            "✳ Compacting conversation… (12s · esc to interrupt)".to_string(),
            "❯".to_string(),
        ];
        lines.extend((0..30).map(|index| format!("  footer/status row {index}")));
        let capture = lines.join("\n");

        assert_eq!(
            capture
                .lines()
                .rev()
                .position(|line| line.starts_with('✳'))
                .expect("spinner depth"),
            31,
            "regression fixture must keep the spinner beyond the old 24-line veto"
        );
        assert!(tmux_capture_indicates_claude_tui_busy(&capture));
        assert!(!tmux_capture_indicates_claude_tui_ready_for_input(&capture));
    }

    #[test]
    fn wrapped_interrupt_tail_requires_adjacent_open_spinner_head() {
        for live_wrapped_spinner in [
            "\
✳ Beboppin'… (12s · ↓ 1.2k tokens ·
esc to interrupt)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2",
            "\
(13s · ↓ 1.2k tokens · esc to interrupt
)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2",
            "\
(13s · ↓ 1.2k tokens · esc to interru
pt)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2",
        ] {
            assert!(!tmux_capture_indicates_claude_tui_ready_for_input(
                live_wrapped_spinner
            ));
            assert!(tmux_capture_indicates_claude_tui_busy(live_wrapped_spinner));
        }

        let stale_isolated_wrapped_tail = "\
⏺ completed response
✻ Baked for 2s
esc to interrupt)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2 │ Tools: 1 done";
        assert!(tmux_capture_indicates_claude_tui_ready_for_input(
            stale_isolated_wrapped_tail
        ));
        assert!(!tmux_capture_indicates_claude_tui_busy(
            stale_isolated_wrapped_tail
        ));
    }

    #[test]
    fn structured_spinner_rejects_prose_and_non_status_parentheticals() {
        assert!(!tmux_line_is_claude_tui_structured_spinner(
            "✳ Architecting the response (12s)"
        ));
        assert!(!tmux_line_is_claude_tui_structured_spinner(
            "✳ Architecting… (a fresh idea)"
        ));
        assert!(!tmux_line_is_claude_tui_structured_spinner(
            "✳ Architecting… (12s) is displayed here"
        ));
        assert!(!tmux_capture_indicates_claude_tui_busy(
            "✳ Architecting… (12s) is displayed here\n────────────────────────\n❯"
        ));
        for verb in ["Actioning", "Musing"] {
            let prose = format!(
                "· {verb}… (12s) is displayed here\n✻ Baked for 2s\n────────────────────────\n❯\n────────────────────────\n  Tools: 1 done"
            );
            assert!(!tmux_capture_indicates_claude_tui_busy(&prose));
            assert!(tmux_capture_indicates_claude_tui_ready_for_input(&prose));
        }
        assert!(!tmux_line_is_claude_tui_structured_spinner(
            "Architecting… (12s)"
        ));
        assert!(!tmux_line_is_claude_tui_structured_spinner(
            "· Thinking through the problem…"
        ));
        for line in ["✳ Done…", "✳ Done… (12s)", "· Nothin'…"] {
            assert!(!tmux_line_is_claude_tui_structured_spinner(line));
        }
        assert!(!tmux_capture_indicates_claude_tui_busy(
            "✳ Done… (12s)\n────────────────────────────────────────\n❯"
        ));
        assert!(!tmux_line_is_claude_tui_structured_spinner(
            "✳ This ordinary prose has far too many words to be compact status chrome…"
        ));
        assert!(!tmux_capture_indicates_claude_tui_structured_spinner(
            "\
Here is the exact status-line format:
```text
✳ Architecting… (12s)
```
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  🤖 Opus(H) │ 7% │ MCP: 2 │ ⏵⏵ bypass permissions on"
        ));
    }

    #[test]
    fn unmatched_fence_does_not_hide_later_spinner_chrome() {
        // The first fence is a closing-only tail after its opener scrolled away;
        // the second fixture leaves a dangling opener. Neither incomplete capture
        // context may suppress later live status chrome.
        for capture in [
            "```\nprior prose after a scrolled-away opener\n✦ Mapping distant galaxies… (12s)",
            "```text\n✳ Architecting…",
        ] {
            assert!(
                tmux_capture_indicates_claude_tui_structured_spinner(capture),
                "an unmatched tail fence must fail safe for later spinner chrome"
            );
        }
    }

    #[test]
    fn actively_streaming_rejects_glyph_verb_with_plain_parenthetical() {
        // Glyph + verb followed by an ordinary parenthetical with no TUI status
        // marker (no duration, no `tokens`, no `·`) must NOT qualify.
        let line = "· Thinking about the design (a fresh idea here)";
        assert!(!tmux_line_is_claude_tui_spinner_progress(line));
    }

    #[test]
    fn actively_streaming_rejects_glyph_verb_past_tense_completion() {
        // Past-tense `<verb> for <duration>` completion summary stays excluded.
        let line = "· Running for 3s";
        assert!(!tmux_line_is_claude_tui_spinner_progress(line));
        let capture = "\
· Running for 3s
some scrolled-back prose line
another scrolled-back prose line";
        assert!(!tmux_capture_indicates_claude_tui_busy(capture));
        assert!(!tmux_capture_indicates_claude_tui_actively_streaming(
            capture
        ));
    }
}
