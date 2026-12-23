use std::path::Path;
use std::time::Duration;

pub(super) const MAX_DISMISSALS: usize = 5;
pub(super) const SETTLE: Duration = Duration::from_millis(500);

/// Footer shared by Claude Code modal dialogs. Selector overlays such as
/// `/effort` render the same footer, so detection always pairs it with a
/// dialog-specific marker line and never fires on the footer alone.
const DIALOG_FOOTER_MARKER: &str = "Enter to confirm";
const RESUME_FROM_SUMMARY_MARKER: &str = "Resume from summary";
const FOLDER: &str = "Trust this folder?";
const REPOSITORY: &str = "Trust this repository?";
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

impl ClaudeStartupDialog {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            ClaudeStartupDialog::ResumeFromSummary => "resume-from-summary",
            ClaudeStartupDialog::RateLimitFallback => "rate-limit-fallback",
            ClaudeStartupDialog::WorkspaceTrust { .. } => "workspace-trust",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupDialogPlan {
    /// Press Enter to accept the pre-highlighted recommended option.
    DismissWithEnter,
    ConfirmWorkspaceTrust,
    /// Refuse to auto-trust the displayed workspace and fail readiness fast
    /// with an operator-actionable error instead of burning the full timeout.
    FailUntrustedWorkspace {
        workspace: String,
    },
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
    if let Some((_, workspace)) = confirmation_at_bottom(pane_tail).and_then(trust_heading) {
        return Some(ClaudeStartupDialog::WorkspaceTrust { workspace });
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
        let workspace = rsplit_once_ascii_icase(pane_tail, WORKSPACE_TRUST_PATH_HEADER)
            .and_then(|(_, rest)| {
                rest.lines()
                    .skip(1)
                    .map(str::trim)
                    .find(|row| !row.is_empty())
            })
            .unwrap_or_default()
            .to_owned();
        return Some(ClaudeStartupDialog::WorkspaceTrust { workspace });
    }
    None
}

pub(crate) fn plan_startup_dialog_response(dialog: &ClaudeStartupDialog) -> StartupDialogPlan {
    plan_startup_dialog_response_with_home(dialog, dirs::home_dir().as_deref())
}

fn plan_startup_dialog_response_with_home(
    dialog: &ClaudeStartupDialog,
    home: Option<&Path>,
) -> StartupDialogPlan {
    match dialog {
        ClaudeStartupDialog::ResumeFromSummary | ClaudeStartupDialog::RateLimitFallback => {
            StartupDialogPlan::DismissWithEnter
        }
        ClaudeStartupDialog::WorkspaceTrust { workspace } => {
            if workspace_trust_auto_accept_allowed(workspace, home) {
                StartupDialogPlan::ConfirmWorkspaceTrust
            } else {
                StartupDialogPlan::FailUntrustedWorkspace {
                    workspace: workspace.clone(),
                }
            }
        }
    }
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
    let body = confirmation_at_bottom(tail)?;
    Some(match detect_claude_startup_dialog(tail)? {
        ClaudeStartupDialog::ResumeFromSummary => RESUME_FROM_SUMMARY_MARKER,
        ClaudeStartupDialog::RateLimitFallback => RATE_LIMIT_FALLBACK_OPTION_MARKER,
        ClaudeStartupDialog::WorkspaceTrust { .. } => {
            trust_heading(body).map_or(WORKSPACE_TRUST_MARKER, |(heading, _)| heading)
        }
    })
}

fn trust_heading(body: &str) -> Option<(&'static str, String)> {
    let mut rows = body
        .lines()
        .rev()
        .map(str::trim_start)
        .filter(|row| !row.is_empty());
    let labels =
        [rows.next()?, rows.next()?].map(|row| choice_label(row.trim_start_matches('❯').trim()));
    if !labels.iter().any(|row| {
        row.eq_ignore_ascii_case("No, exit")
            || row.eq_ignore_ascii_case("Yes, I trust this folder")
            || row.eq_ignore_ascii_case("Yes, I trust this repository")
    }) {
        return None;
    }
    let mut path = Vec::new();
    let mut origin = None;
    let mut boxed = false;
    for row in rows {
        if let Some(title) = [FOLDER, REPOSITORY]
            .into_iter()
            .find(|title| row.trim_end().eq_ignore_ascii_case(title))
        {
            if origin.map_or(boxed && title == REPOSITORY, |valid: bool| {
                !valid || title != REPOSITORY
            }) {
                path.clear();
            }
            path.reverse();
            return Some((title, path.concat()));
        }
        if contains_ascii_icase(row, DIALOG_FOOTER_MARKER)
            || contains_ascii_icase(row, WORKSPACE_TRUST_PATH_HEADER)
            || row.starts_with('❯')
            || choice_label(row) != row
        {
            break;
        }
        boxed |= row.starts_with("│ ");
        let part = row.strip_prefix("│ ").unwrap_or(row.trim_end());
        let lower = part.to_ascii_lowercase();
        let inline = lower.strip_prefix("opened from ");
        if lower == "opened from" || inline.is_some() {
            let start = inline.or_else(|| path.last().copied()).unwrap_or("");
            origin = Some(origin.is_none() && Path::new(start).is_absolute());
        } else if row.starts_with('│') || !lower.starts_with("files here can run code") {
            path.push(part);
            continue;
        }
        path.clear();
    }
    None
}

fn choice_label(choice: &str) -> &str {
    choice
        .split_once(". ")
        .filter(|(number, _)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .map_or(choice, |(_, label)| label)
}

#[derive(PartialEq, Eq)]
pub(super) struct TrustMenu<'a> {
    choices: [&'a str; 2],
    selected: usize,
    yes: usize,
}

impl<'a> TrustMenu<'a> {
    pub(super) fn read(capture: &'a str) -> Option<Self> {
        let body = confirmation_at_bottom(capture)?;
        let mut rows = body.trim_end().lines().rev().map(str::trim);
        let (second, first) = (rows.next()?, rows.next()?);
        if rows
            .next()
            .is_some_and(|row| row.starts_with('❯') || choice_label(row) != row)
        {
            return None;
        }
        let choices = [first, second].map(|row| row.strip_prefix('❯').unwrap_or(row).trim_start());
        let labels = choices.map(choice_label);
        let accept = match trust_heading(body) {
            Some((_, path)) if !Path::new(&path).is_dir() => return None,
            Some((REPOSITORY, _)) => "Yes, I trust this repository",
            Some(_) => "Yes, I trust this folder",
            None if contains_ascii_icase(body, WORKSPACE_TRUST_MARKER) => {
                "Yes, I trust this folder"
            }
            None => return None,
        };
        let yes = labels
            .iter()
            .position(|label| label.eq_ignore_ascii_case(accept))?;
        if !labels[1 - yes].eq_ignore_ascii_case("No, exit") {
            return None;
        }
        let selected = match (first.starts_with('❯'), second.starts_with('❯')) {
            (true, false) => 0,
            (false, true) => 1,
            _ => return None,
        };
        Some(Self {
            choices,
            selected,
            yes,
        })
    }

    pub(super) fn selection_order(&self) -> std::cmp::Ordering {
        self.selected.cmp(&self.yes)
    }

    pub(super) fn confirmed_by(&self, shown: &Self) -> bool {
        self.choices == shown.choices && shown.selected == shown.yes
    }
}

/// Auto-trust is restricted to paths inside the operator's home directory:
/// AgentDesk only spawns Claude TUI sessions in workspaces it manages there,
/// so a trust dialog for such a path is just first-contact friction. Anything
/// else — the observed case being `/` from a missing channel→workspace
/// mapping — is a spawn-config bug that must surface as an error, not get
/// rubber-stamped into a root-trusted Claude.
fn workspace_trust_auto_accept_allowed(workspace: &str, home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let path = Path::new(workspace);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return false;
    }
    match (path.canonicalize(), home.canonicalize()) {
        (Ok(path), Ok(home)) => path != home && path.starts_with(home),
        (Err(error), _) if error.kind() == std::io::ErrorKind::NotFound => {
            path != home && path.starts_with(home)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPITALIZED_FOOTER: &str = "Enter to confirm · Esc to cancel";
    const LOWERCASE_FOOTER: &str = "enter to confirm · esc to cancel";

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
    fn claude_353_trust_uses_the_displayed_folder_or_repository() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("operator");
        let worktree = home.join("worktrees/topic");
        let repo = home.join("workspaces/main");
        for dir in [&worktree, &repo] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (kind, path, expected) in [
            ("folder", &worktree, true),
            ("repository", &repo, true),
            ("repository", &home, false),
            ("repository", &root.path().to_owned(), false),
        ] {
            let origin = if kind == "repository" {
                format!("Opened from {}\n", worktree.display())
            } else {
                String::new()
            };
            let pane = format!(
                "Trust this {kind}?\n {}\n{origin}Files here can run code without asking. Learn more\n❯ No, exit\n  Yes, I trust this {kind}\nenter to confirm · esc to cancel",
                path.display()
            );
            let dialog = detect_claude_startup_dialog(&pane).expect("Claude trust prompt");
            assert_eq!(
                plan_startup_dialog_response_with_home(&dialog, Some(&home)),
                if expected {
                    StartupDialogPlan::ConfirmWorkspaceTrust
                } else {
                    StartupDialogPlan::FailUntrustedWorkspace {
                        workspace: path.display().to_string(),
                    }
                }
            );
            assert!(TrustMenu::read(&pane).is_some());
            assert!(TrustMenu::read(&pane.replace("❯ No", "1. Another option\n❯ No")).is_none());
        }
    }

    #[test]
    fn narrow_trust_captures_use_the_displayed_repository_not_the_worktree() {
        let repository = "/private/tmp/claude-501/s/158628696381/scratchpad/mainrepo01";
        let root = tempfile::tempdir().unwrap();
        let scratchpad = root.path().join("scratchpad");
        let other_home = scratchpad.join("other-home");
        let local_repository = format!("{}/scratchpad/mainrepo01", root.path().display());
        std::fs::create_dir_all(&local_repository).unwrap();
        std::fs::create_dir_all(other_home.join("wt-claude-adk-20260708")).unwrap();
        let expected = ClaudeStartupDialog::WorkspaceTrust {
            workspace: if Path::new(repository).is_absolute() {
                repository
            } else {
                ""
            }
            .to_owned(),
        };
        for pane in [
            "
───────────────────────────────────────────
 Trust this repository?

 │ /private/tmp/claude-501/s/158628696381/
 │ scratchpad/mainrepo01
 │ Opened from
 │ /private/tmp/claude-501/s/158628696381/
 │ scratchpad/wt-claude-adk-20260708

 Files here can run code without asking.
 Learn more

 ❯ No, exit
   Yes, I trust this repository

 enter to confirm · esc to cancel\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n",
            "
────────────────────────────────────────────────────────────
 Trust this repository?

 │ /private/tmp/claude-501/s/158628696381/scratchpad/mainre
 │ po01
 │ Opened from /private/tmp/claude-501/s/158628696381/scrat
 │ chpad/wt-claude-adk-20260708

 Files here can run code without asking. Learn more

 ❯ No, exit
   Yes, I trust this repository

 enter to confirm · esc to cancel\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n",
            "
────────────────────────────────────────────────────────────────────────────
 Trust this repository?

 │ /private/tmp/claude-501/s/158628696381/scratchpad/mainrepo01
 │ Opened from
 │ /private/tmp/claude-501/s/158628696381/scratchpad/wt-claude-adk-20260708

 Files here can run code without asking. Learn more

 ❯ No, exit
   Yes, I trust this repository

 enter to confirm · esc to cancel\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n",
        ] {
            let dialog = detect_claude_startup_dialog(pane).expect("captured trust dialog");
            assert_eq!(dialog, expected);
            let local = pane
                .replace(
                    "/private/tmp/claude-501/s/158628696381",
                    root.path().to_str().unwrap(),
                )
                .replace(
                    "wt-claude-adk-20260708",
                    "other-home/wt-claude-adk-20260708",
                );
            let dialog = detect_claude_startup_dialog(&local).unwrap();
            assert!(TrustMenu::read(&local).is_some());
            assert_eq!(
                plan_startup_dialog_response_with_home(&dialog, Some(&other_home)),
                StartupDialogPlan::FailUntrustedWorkspace {
                    workspace: local_repository.clone(),
                }
            );
            assert_eq!(
                plan_startup_dialog_response_with_home(&dialog, Some(&scratchpad)),
                StartupDialogPlan::ConfirmWorkspaceTrust
            );
            let (workspace, origin) = local.split_once(" │ Opened from").unwrap();
            let (_, footer) = origin.split_once("\n\n").unwrap();
            for ambiguous in [
                format!("{workspace}\n{footer}"),
                format!("{workspace} │ Opened from\n\n{footer}"),
                format!("{workspace} │ Opened from\n │ Opened from{origin}"),
            ] {
                let dialog = detect_claude_startup_dialog(&ambiguous).unwrap();
                assert!(matches!(
                    plan_startup_dialog_response_with_home(&dialog, Some(&scratchpad)),
                    StartupDialogPlan::FailUntrustedWorkspace { .. }
                ));
                assert!(TrustMenu::read(&ambiguous).is_none());
            }
        }
    }

    #[test]
    fn narrow_trust_folder_capture_has_no_origin() {
        let pane = "
───────────────────────────────────────────
 Trust this folder?

 │ /private/tmp/claude-501/s/158628696381/
 │ scratchpad/ws/plain

 Files here can run code without asking.
 Learn more

 ❯ No, exit
   Yes, I trust this folder

 enter to confirm · esc to cancel\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n\n";
        assert_eq!(
            detect_claude_startup_dialog(pane),
            Some(ClaudeStartupDialog::WorkspaceTrust {
                workspace: "/private/tmp/claude-501/s/158628696381/scratchpad/ws/plain".to_owned(),
            })
        );
    }

    #[test]
    fn stale_trust_heading_does_not_override_the_active_picker() {
        for (picker, expected) in [
            (
                RESUME_DIALOG_PANE,
                Some(ClaudeStartupDialog::ResumeFromSummary),
            ),
            (
                RATE_LIMIT_FALLBACK_DIALOG_PANE,
                Some(ClaudeStartupDialog::RateLimitFallback),
            ),
            ("Select effort\n❯ High\n  Medium\nEnter to confirm", None),
        ] {
            let pane = format!("Trust this folder?\n /Users/operator/work\n\n{picker}");
            assert_eq!(detect_claude_startup_dialog(&pane), expected);
        }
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
                let detected = detect_claude_startup_dialog(capture);
                assert_eq!(detected, expected, "{capture}");
                if matches!(detected, Some(ClaudeStartupDialog::ResumeFromSummary)) {
                    assert_eq!(
                        plan_startup_dialog_response_with_home(
                            &ClaudeStartupDialog::ResumeFromSummary,
                            Some(Path::new("/Users/user"))
                        ),
                        StartupDialogPlan::DismissWithEnter
                    );
                }
            }
        }
    }

    #[test]
    fn startup_dialog_case_variants_read_trust_menu() {
        let lowercase_footer_pane = TRUST_DIALOG_ROOT_PANE
            .replace(CAPITALIZED_FOOTER, LOWERCASE_FOOTER)
            .replace("Yes, I trust this folder", "YES, I trust this folder")
            .replace("No, exit", "no, exit");
        for (pane, first_choice) in [
            (TRUST_DIALOG_ROOT_PANE, "1. Yes, I trust this folder"),
            (&lowercase_footer_pane, "1. YES, I trust this folder"),
        ] {
            let capture = format!("{CAPITALIZED_FOOTER}\n{pane}");
            let menu = TrustMenu::read(&capture).unwrap_or_else(|| panic!("{capture}"));
            assert_eq!(menu.choices[0], first_choice);
            assert_eq!(menu.selection_order(), std::cmp::Ordering::Equal);
        }
    }

    #[test]
    fn rate_limit_fallback_dialog_is_detected_and_accepts_only_the_selected_default() {
        let dialog = detect_claude_startup_dialog(RATE_LIMIT_FALLBACK_DIALOG_PANE)
            .expect("rate-limit fallback dialog must be detected");
        assert_eq!(dialog, ClaudeStartupDialog::RateLimitFallback);
        assert_eq!(
            plan_startup_dialog_response_with_home(&dialog, Some(Path::new("/Users/user"))),
            StartupDialogPlan::DismissWithEnter
        );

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

    #[test]
    fn trust_dialog_for_root_workspace_fails_fast_instead_of_auto_trusting() {
        let root = tempfile::tempdir().expect("absolute test root");
        let home = root.path().join("operator");
        let similar_prefix = root.path().join("operator2/workspace");
        for (path, home) in [
            (Path::new("/"), Path::new("/Users/user")),
            (similar_prefix.as_path(), home.as_path()),
        ] {
            let workspace = path.display().to_string();
            let dialog = detect_claude_startup_dialog(&trust_dialog_pane_for(&workspace))
                .expect("trust dialog must be detected");
            assert_eq!(
                dialog,
                ClaudeStartupDialog::WorkspaceTrust {
                    workspace: workspace.clone()
                }
            );
            assert_eq!(
                plan_startup_dialog_response_with_home(&dialog, Some(home)),
                StartupDialogPlan::FailUntrustedWorkspace { workspace }
            );
        }
    }
}
