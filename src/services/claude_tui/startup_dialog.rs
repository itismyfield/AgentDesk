/// Footer shared by Claude Code modal dialogs. Selector overlays such as
/// `/effort` render the same footer, so detection always pairs it with a
/// dialog-specific marker line and never fires on the footer alone.
const DIALOG_FOOTER_MARKER: &str = "Enter to confirm";
const RESUME_FROM_SUMMARY_MARKER: &str = "Resume from summary";
const WORKSPACE_TRUST_MARKER: &str = "Quick safety check";
const WORKSPACE_TRUST_PATH_HEADER: &str = "Accessing workspace:";
const RATE_LIMIT_FALLBACK_LIMIT_MARKER: &str = "You've hit your usage limit for the current model";
const RATE_LIMIT_FALLBACK_OPTION_MARKER: &str = "Continue with the fallback model";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaudeStartupDialog {
    /// Large/old-session resume picker. Option 1 ("Resume from summary",
    /// recommended) is pre-highlighted, so a bare Enter accepts it.
    ResumeFromSummary,
    /// Claude Code's explicit rate-limit fallback picker. Option 1 continues
    /// in the CLI-selected fallback model; it does not change AgentDesk's
    /// agent, authentication profile, channel lease, or recovery policy.
    RateLimitFallback,
    /// Workspace trust confirmation. `workspace` is the path the dialog displays; empty
    /// when the path line could not be located in the capture.
    WorkspaceTrust { workspace: String },
}

fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    rsplit_once_ascii_icase(haystack, needle).is_some()
}

fn rsplit_once_ascii_icase<'a>(haystack: &'a str, needle: &str) -> Option<(&'a str, &'a str)> {
    let start = haystack
        .to_ascii_lowercase()
        .rfind(&needle.to_ascii_lowercase())?;
    // Lowercasing only ASCII preserves the original UTF-8 byte offsets.
    Some((&haystack[..start], &haystack[start + needle.len()..]))
}

pub(crate) fn detect_claude_startup_dialog(pane_tail: &str) -> Option<ClaudeStartupDialog> {
    if !contains_ascii_icase(pane_tail, DIALOG_FOOTER_MARKER) {
        return None;
    }
    if contains_ascii_icase(pane_tail, RESUME_FROM_SUMMARY_MARKER) {
        return Some(ClaudeStartupDialog::ResumeFromSummary);
    }
    if contains_ascii_icase(pane_tail, RATE_LIMIT_FALLBACK_LIMIT_MARKER)
        && contains_ascii_icase(pane_tail, RATE_LIMIT_FALLBACK_OPTION_MARKER)
        && pane_tail.lines().any(|line| {
            line.trim_start()
                .strip_prefix("❯ 1.")
                .is_some_and(|option| {
                    option
                        .trim()
                        .eq_ignore_ascii_case(RATE_LIMIT_FALLBACK_OPTION_MARKER)
                })
        })
    {
        return Some(ClaudeStartupDialog::RateLimitFallback);
    }
    if contains_ascii_icase(pane_tail, WORKSPACE_TRUST_MARKER) {
        let workspace = workspace_trust_dialog_path(pane_tail).unwrap_or_default();
        return Some(ClaudeStartupDialog::WorkspaceTrust { workspace });
    }
    None
}

fn confirmation_at_bottom(capture: &str) -> Option<&str> {
    let (body, footer) = rsplit_once_ascii_icase(capture, DIALOG_FOOTER_MARKER)?;
    footer
        .lines()
        .skip(1)
        .all(|row| row.trim().is_empty())
        .then_some(body)
}

#[cfg(unix)]
pub(crate) fn startup_dialog_at_bottom(capture: &str, scan_lines: usize) -> Option<&'static str> {
    let capture = capture.trim_end();
    let start = capture
        .rmatch_indices('\n')
        .nth(scan_lines - 1)
        .map_or(0, |(index, _)| index + 1);
    let tail = &capture[start..];
    confirmation_at_bottom(tail)?;
    Some(match detect_claude_startup_dialog(tail)? {
        ClaudeStartupDialog::ResumeFromSummary => RESUME_FROM_SUMMARY_MARKER,
        ClaudeStartupDialog::RateLimitFallback => RATE_LIMIT_FALLBACK_OPTION_MARKER,
        ClaudeStartupDialog::WorkspaceTrust { .. } => WORKSPACE_TRUST_MARKER,
    })
}

/// The trust dialog renders the workspace path on its own line below the
/// `Accessing workspace:` header (blank line in between). A long path may
/// wrap, in which case the first line is a prefix of the real path — still
/// sufficient for the under-home policy check, since a path prefix inside the
/// home directory implies the full path is too.
fn workspace_trust_dialog_path(pane_tail: &str) -> Option<String> {
    let mut after_header = false;
    for line in pane_tail.lines() {
        let trimmed = line.trim();
        if after_header && !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        if contains_ascii_icase(trimmed, WORKSPACE_TRUST_PATH_HEADER) {
            after_header = true;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured verbatim from ~/.adk/release/debug/claude_tui.log on
    // 2026-06-11 (AgentDesk-claude----agentdesk-claude, readiness=fresh).
    const RESUME_DIALOG_PANE: &str = "\
────────────────────────────────────────────────────────────────────────────────
  This session is 10h 50m old and 367.3k tokens.

  Resuming the full session will consume a substantial portion of your usage
  limits. We recommend resuming from a summary.

  ❯ 1. Resume from summary (recommended)
    2. Resume full session as-is
    3. Don't ask me again

  Enter to confirm · Esc to cancel";

    // Captured verbatim from ~/.adk/release/debug/claude_tui.log on
    // 2026-06-10 (AgentDesk-claude---agent-game-play spawned with cwd `/`).
    const TRUST_DIALOG_ROOT_PANE: &str = "\
────────────────────────────────────────────────────────────────────────────────
 Accessing workspace:

 /

 Quick safety check: Is this a project you created or one you trust? (Like your
 own code, a well-known open source project, or work from your team). If not,
 take a moment to review what's in this folder first.

 Claude Code'll be able to read, edit, and execute files here.

 Security guide

 ❯ 1. Yes, I trust this folder
   2. No, exit

 Enter to confirm · Esc to cancel";

    // Captured from Claude Code's rate-limit picker.  Require both the exact
    // limit explanation and the selected fallback option: other pickers can
    // use the same shared footer and must never receive an automatic Enter.
    const RATE_LIMIT_FALLBACK_DIALOG_PANE: &str = "\
────────────────────────────────────────────────────────────────────────────────
  You've hit your usage limit for the current model.
  You can continue with the fallback model until the limit resets.

  ❯ 1. Continue with the fallback model
    2. Wait until reset

  Enter to confirm · Esc to cancel";

    fn trust_dialog_pane_for(path: &str) -> String {
        TRUST_DIALOG_ROOT_PANE.replace("\n /\n", &format!("\n {path}\n"))
    }

    #[test]
    fn startup_dialog_case_variants_detect_all_dialogs() {
        let workspace = "/work/프로젝트";
        let trust_pane = trust_dialog_pane_for(workspace);
        for (pane, dialog) in [
            (RESUME_DIALOG_PANE, ClaudeStartupDialog::ResumeFromSummary),
            (
                trust_pane.as_str(),
                ClaudeStartupDialog::WorkspaceTrust {
                    workspace: workspace.to_string(),
                },
            ),
            (
                RATE_LIMIT_FALLBACK_DIALOG_PANE,
                ClaudeStartupDialog::RateLimitFallback,
            ),
        ] {
            let expected = Some(dialog);
            let lowercase_pane = pane.to_ascii_lowercase();
            for capture in [pane, &lowercase_pane] {
                assert_eq!(detect_claude_startup_dialog(capture), expected, "{capture}");
            }
        }
    }

    #[test]
    fn rate_limit_fallback_dialog_is_detected_and_accepts_only_the_selected_default() {
        let dialog = detect_claude_startup_dialog(RATE_LIMIT_FALLBACK_DIALOG_PANE)
            .expect("rate-limit fallback dialog must be detected");
        assert_eq!(dialog, ClaudeStartupDialog::RateLimitFallback);

        let non_default = RATE_LIMIT_FALLBACK_DIALOG_PANE.replace("❯ 1.", "  1.");
        assert_eq!(detect_claude_startup_dialog(&non_default), None);

        let selected_wait = RATE_LIMIT_FALLBACK_DIALOG_PANE
            .replace(
                "❯ 1. Continue with the fallback model",
                "❯ 1. Wait until reset",
            )
            .replace("2. Wait until reset", "2. Continue with the fallback model");
        assert_eq!(detect_claude_startup_dialog(&selected_wait), None);

        for marker in [DIALOG_FOOTER_MARKER, RATE_LIMIT_FALLBACK_LIMIT_MARKER] {
            let incomplete = RATE_LIMIT_FALLBACK_DIALOG_PANE.replace(marker, "");
            assert_eq!(detect_claude_startup_dialog(&incomplete), None);
        }
    }
}
