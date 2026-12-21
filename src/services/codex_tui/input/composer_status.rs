pub(super) const SCAN_ROWS: usize = 14;

/// Service-tier slot of the status row; current Codex names the default tier `Standard`.
const SERVICE_TIER_SLOTS: [&str; 3] = ["Fast on", "Fast off", "Standard"];

fn tier_first(parts: &[&str]) -> Option<bool> {
    match parts {
        [tier, model, context] if SERVICE_TIER_SLOTS.contains(tier) => {
            Some(!model.is_empty() && context_percent(context).is_some())
        }
        _ => None,
    }
}

pub(super) fn action_status(line: &str) -> bool {
    if line_is_codex_compact_status_line(line) {
        return true;
    }
    let parts = status_parts(line);
    tier_first(&parts).unwrap_or_else(|| model_first_status(&parts))
}

pub(super) fn modal_header_status(line: &str) -> bool {
    let parts = status_parts(line);
    model_first_status(&parts) || short_footer(&parts)
}

fn status_parts(line: &str) -> Vec<&str> {
    let Some(line) = without_agent_shortcut(line) else {
        return Vec::new();
    };
    let status = strip_warning_notice(line);
    // An invalid right-aligned notice cannot stand in for an opaque clipped slot.
    if status == line && line.contains("  ⚠ ") {
        return Vec::new();
    }
    status.split('·').map(|line| line.trim()).collect()
}

/// Codex right-aligns `⚠ N warning(s) · f2 to view` on the status row and cuts the row to fit.
fn strip_warning_notice(line: &str) -> &str {
    let Some((status, notice)) = line.trim_end().rsplit_once('⚠') else {
        return line;
    };
    let (notice, hint) = match notice.rsplit_once('·') {
        Some((notice, hint)) if matches!(hint.trim(), "f2 to view" | "f2 to…" | "f2 t…" | "f2") => {
            (notice, Some(hint.trim()))
        }
        Some(_) => return line,
        None => (notice, None),
    };
    let notice: Vec<&str> = notice.split_ascii_whitespace().collect();
    let counted = notice.first().is_some_and(|count| digits(count))
        && ((notice.len() == 2 && matches!(notice[1], "warning" | "warnings"))
            || (notice.len() == 1 && hint == Some("f2")));
    if counted { status } else { line }
}

pub(super) fn without_agent_shortcut(line: &str) -> Option<&str> {
    let without_warning = strip_warning_notice(line);
    let status = without_warning.trim();
    let status = if without_warning != line {
        status.strip_suffix('·').map_or(status, str::trim_end)
    } else {
        status
    };
    if matches!(status, "← for agents" | "← for agents · ? for shortcuts") {
        return None;
    }
    let Some((footer, suffix)) = status.rsplit_once(" · ← for agents") else {
        return Some(line);
    };
    if !footer.is_empty() && matches!(suffix.trim(), "" | "· ? for shortcuts") {
        Some(footer.trim_end())
    } else {
        Some(line)
    }
}

pub(super) fn composer_footer<'a>(
    rows: impl Iterator<Item = (usize, &'a str)>,
) -> Option<(usize, &'a str)> {
    let mut shown = rows.filter(|(_, line)| !line.trim().is_empty());
    let (at, line) = shown.next()?;
    if let Some(footer) = without_agent_shortcut(line) {
        return Some((at, footer));
    }
    let (at, line) = shown.next()?;
    without_agent_shortcut(line).map(|footer| (at, footer))
}

fn model_first_status(parts: &[&str]) -> bool {
    // A row cut with `…` keeps the intact head; the cut part must still be a prefix of its slot.
    let (parts, cut) = match parts.split_last() {
        Some((last, head)) if last.ends_with('…') => (head, last.strip_suffix('…')),
        _ => (parts, None),
    };
    let Some(fast) = parts
        .iter()
        .skip(1)
        .position(|part| SERVICE_TIER_SLOTS.contains(part))
        .map(|index| index + 1)
    else {
        return false;
    };
    // Model and optional effort are opaque identifiers; the footer structure is the evidence.
    let head = model_label(parts[0]) && parts[1..fast].iter().all(|part| quota(part));
    let context = |part: &&str| context_percent(part).is_some_and(percentage);
    let Some(cut) = cut else {
        return head
            && parts.get(fast + 1).is_some_and(context)
            && parts.len() <= fast + 3
            && parts[fast + 2..].iter().all(|part| context_window(part));
    };
    head && match parts.len() - fast {
        1 => context_prefix(cut),
        2 => parts.get(fast + 1).is_some_and(context) && context_window_prefix(cut),
        3 => parts.get(fast + 1).is_some_and(context) && context_window(parts[fast + 2]),
        _ => false,
    }
}

fn context_prefix(cut: &str) -> bool {
    let Some(rest) = cut.strip_prefix("Context ") else {
        return "Context ".starts_with(cut);
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    rest.is_empty() || (digits > 0 && "% left".starts_with(&rest[digits..]))
}

fn context_window_prefix(cut: &str) -> bool {
    let digits = cut
        .bytes()
        .take_while(|ch| ch.is_ascii_digit() || *ch == b'.')
        .count();
    let rest = &cut[digits..];
    let rest = rest.strip_prefix(['K', 'M']).unwrap_or(rest);
    cut.is_empty() || (digits > 0 && " window".starts_with(rest))
}

fn identifier(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"-_.:/".contains(&ch))
}

fn model_label(label: &str) -> bool {
    let mut words = label.split_ascii_whitespace();
    words.next().is_some_and(identifier)
        && words.next().is_none_or(identifier)
        && words.next().is_none()
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|ch| ch.is_ascii_digit())
}

fn percentage(value: &str) -> bool {
    digits(value) && value.parse::<u8>().is_ok_and(|n| n <= 100)
}

fn context_percent(value: &str) -> Option<&str> {
    let percent = value.strip_prefix("Context ")?.strip_suffix("% left")?;
    digits(percent).then_some(percent)
}

fn quota(value: &str) -> bool {
    let parts: Vec<&str> = value.split_ascii_whitespace().collect();
    parts.len() == 3
        && identifier(parts[0])
        && parts[1].strip_suffix('%').is_some_and(percentage)
        && parts[2] == "left"
}

fn context_window(value: &str) -> bool {
    let Some(size) = value.strip_suffix(" window") else {
        return false;
    };
    let number = size
        .strip_suffix('K')
        .or_else(|| size.strip_suffix('M'))
        .unwrap_or(size);
    !number.is_empty()
        && number.bytes().all(|ch| ch.is_ascii_digit() || ch == b'.')
        && number
            .parse::<f64>()
            .is_ok_and(|n| n.is_finite() && n > 0.0)
}

// A truncated footer corroborates a complete composer without classifying arbitrary prose as status.
fn short_footer(parts: &[&str]) -> bool {
    let Some((cut, head)) = parts.split_last() else {
        return false;
    };
    let Some(cut) = cut.strip_suffix('…') else {
        return false;
    };
    let Some((model, quotas)) = head.split_first() else {
        return false;
    };
    if !model_label(model) || !quotas.iter().all(|part| quota(part)) {
        return false;
    }
    if !quotas.is_empty() && SERVICE_TIER_SLOTS.iter().any(|slot| slot.starts_with(cut)) {
        return true;
    }
    let fields: Vec<&str> = cut.split_ascii_whitespace().collect();
    let Some(label) = fields.first() else {
        return !quotas.is_empty();
    };
    if !identifier(label) || fields.len() > 3 {
        return false;
    }
    let Some(percent) = fields.get(1) else {
        return true;
    };
    let digits = percent.strip_suffix('%').unwrap_or(percent);
    percentage(digits)
        && (fields.len() == 2 || (percent.ends_with('%') && "left".starts_with(fields[2])))
}

pub(super) fn recent<'a>(rows: &[&'a str]) -> impl Iterator<Item = &'a str> {
    let mut shown = rows
        .iter()
        .rev()
        .copied()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .peekable();
    if shown
        .peek()
        .is_some_and(|line| without_agent_shortcut(line).is_none())
    {
        shown.next();
    }
    shown
}

pub(super) fn line_is_codex_compact_prompt_marker(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed == "›" || trimmed.starts_with("› ")
}

#[derive(PartialEq, Eq)]
pub(super) enum Footer {
    Complete,
    Short,
}

impl Footer {
    pub(super) fn read(line: &str) -> Option<Self> {
        let parts = status_parts(line);
        if short_footer(&parts) {
            return Some(Self::Short);
        }
        let default = line
            .trim()
            .strip_suffix("% context left")
            .is_some_and(|digits| {
                percentage(
                    digits
                        .strip_prefix("? for shortcuts  ")
                        .map_or(digits, |n| n.trim_start_matches(' ')),
                )
            });
        let full = default
            || line_is_codex_compact_status_line(line)
            || model_first_status(&parts)
            || tier_first(&parts) == Some(true);
        full.then_some(Self::Complete)
    }
}

fn line_is_codex_compact_status_line(line: &str) -> bool {
    let Some(line) = without_agent_shortcut(line) else {
        return false;
    };
    let trimmed = line.trim();
    let parts: Vec<&str> = trimmed.split('·').map(|line| line.trim()).collect();
    if parts.len() < 2 || !parts[0].starts_with("gpt-") {
        return false;
    }
    let has_effort = parts.iter().any(|part| {
        part.split_whitespace().any(|word| {
            matches!(
                word,
                "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        })
    });
    let has_path = parts
        .iter()
        .skip(1)
        .any(|part| part.starts_with("~/") || part.starts_with('/'));
    has_effort && has_path
}

pub(super) fn last_prompt(rows: &[&str]) -> Option<usize> {
    rows.iter().rposition(|row| row.starts_with('›'))
}

#[cfg(test)]
mod tests {
    use super::super::*;

    const CUT_IDLE: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-status-astra-113-idle.ansi");
    const IDLE_46: &str =
        include_str!("../../../../tests/fixtures/tui_input/codex-status-sol-46-idle.ansi");

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn canonical_cut_composer_submits_followup_without_kill() {
        use super::super::super::host_input::spy::{SpyGuard, SpyState};
        for (width, pane) in [(46, IDLE_46), (113, CUT_IDLE)] {
            let draft = own_draft(pane);
            let guard = SpyGuard::install(SpyState {
                captures: [pane, &draft, pane, pane]
                    .into_iter()
                    .map(|capture| Some(capture.to_string()))
                    .collect(),
                ..SpyState::default()
            });
            let outcome =
                submit_codex_followup_prompt("cut-composer-fixture", "fixture follow-up", None);
            assert!(
                matches!(outcome, CodexFollowupPromptSubmitOutcome::Submitted),
                "width={width}: {outcome:?}"
            );
            let calls = guard.calls();
            assert_eq!(
                calls
                    .iter()
                    .filter(|call| call.as_str() == "keys:Enter")
                    .count(),
                1
            );
            assert!(!calls.iter().any(|call| call.starts_with("kill")));
        }
    }

    fn own_draft(pane: &str) -> String {
        pane.replace(
            "\x1b[2mAsk Codex to do anything\x1b[0m",
            "fixture follow-up",
        )
        .replace(
            "\x1b[2mUse /skills to list available skills\x1b[0m",
            "fixture follow-up",
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn generalized_codex_footer_submits_followup_for_model_and_effort_variants() {
        use super::super::super::host_input::spy::{SpyGuard, SpyState};
        let idle = include_str!("../../../../tests/fixtures/tui_input/codex-0.160.0-idle.ansi");
        for model in [
            "o3 none",
            "codex-next balanced",
            "local/model",
            "custom:tag auto",
            "approval required",
            "Fast off",
            "legacy-fast-first",
        ] {
            let pane = if model == "legacy-fast-first" {
                include_str!("../../../../tests/fixtures/tui_input/codex-idle-dim.ansi").replace(
                    "\x1b[0;1m›",
                    "Approval required: this is answer prose.\n\n\x1b[0;1m›",
                )
            } else {
                idle.replace("GPT-6.1-Sol xhigh", model).replace(
                    "FIXTURE_READY",
                    "Fixture answer\nApproval required: this is answer prose.",
                )
            };
            let plain = strip_ansi_escape_sequences(&pane);
            let separator = if model == "legacy-fast-first" {
                "Approval required: this is answer prose.\n\n›"
            } else {
                "Approval required: this is answer prose.\n\n  Worked for"
            };
            assert!(
                plain.contains(separator),
                "historical prose lost its separator: {model}"
            );
            let draft = own_draft(&pane);
            let guard = SpyGuard::install(SpyState {
                captures: vec![
                    Some(pane.clone()),
                    Some(draft),
                    Some(pane.clone()),
                    Some(pane),
                ]
                .into(),
                ..SpyState::default()
            });
            let session = "composer-generalized-fixture";
            assert!(
                matches!(
                    submit_codex_followup_prompt(session, "fixture follow-up", None),
                    CodexFollowupPromptSubmitOutcome::Submitted
                ),
                "warm follow-up must submit for {model}"
            );
            assert_eq!(
                guard
                    .calls()
                    .iter()
                    .filter(|c| c.as_str() == "keys:Enter")
                    .count(),
                1
            );
            assert_eq!(
                guard
                    .calls()
                    .iter()
                    .filter(|c| c.starts_with("kill"))
                    .count(),
                0
            );
            assert!(
                wait_until_codex_tui_input_ready(
                    session,
                    PromptReadinessKind::PostTurnHandoff,
                    None
                )
                .is_ok()
            );
        }
    }
}

#[cfg(test)]
#[path = "composer_status_tier_tests.rs"]
mod tier_tests;
