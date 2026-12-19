use crate::services::tui_input::ansi::strip_ansi_escape_sequences;

pub(super) const SCAN_ROWS: usize = 14;

/// Service-tier slot of the status row; current Codex names the default tier `Standard`.
const SERVICE_TIER_SLOTS: [&str; 3] = ["Fast on", "Fast off", "Standard"];

pub(super) fn line_is_codex_fast_context_status(line: &str) -> bool {
    let parts = status_parts(line);
    if parts.len() == 3 && SERVICE_TIER_SLOTS.contains(&parts[0]) {
        return !parts[1].is_empty() && context_percent(parts[2]).is_some();
    }
    model_first_status(&parts)
}

pub(super) fn line_is_codex_model_first_status(line: &str) -> bool {
    model_first_status(&status_parts(line))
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
    let counted = notice
        .first()
        .is_some_and(|count| !count.is_empty() && count.bytes().all(|ch| ch.is_ascii_digit()))
        && ((notice.len() == 2 && matches!(notice[1], "warning" | "warnings"))
            || (notice.len() == 1 && hint == Some("f2")));
    if counted { status } else { line }
}

fn without_agent_shortcut(line: &str) -> Option<&str> {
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
    let model: Vec<&str> = parts[0].split_ascii_whitespace().collect();
    let head = (1..=2).contains(&model.len())
        && model.iter().all(|token| identifier(token))
        && parts[1..fast].iter().all(|part| quota(part));
    let context = |part: &&str| {
        context_percent(part)
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| n <= 100)
    };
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

fn context_percent(value: &str) -> Option<&str> {
    let percent = value.strip_prefix("Context ")?.strip_suffix("% left")?;
    (!percent.is_empty() && percent.bytes().all(|ch| ch.is_ascii_digit())).then_some(percent)
}

fn quota(value: &str) -> bool {
    let parts: Vec<&str> = value.split_ascii_whitespace().collect();
    parts.len() == 3
        && identifier(parts[0])
        && parts[1]
            .strip_suffix('%')
            .filter(|n| !n.is_empty() && n.bytes().all(|ch| ch.is_ascii_digit()))
            .and_then(|n| n.parse::<u8>().ok())
            .is_some_and(|n| n <= 100)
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
pub(super) fn short_composer_footer(line: &str) -> bool {
    let parts = status_parts(line);
    let Some((cut, head)) = parts.split_last() else {
        return false;
    };
    let Some(cut) = cut.strip_suffix('…') else {
        return false;
    };
    let Some((model, quotas)) = head.split_first() else {
        return false;
    };
    let model: Vec<&str> = model.split_ascii_whitespace().collect();
    if !(1..=2).contains(&model.len())
        || !model.iter().all(|part| identifier(part))
        || !quotas.iter().all(|part| quota(part))
    {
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
    !digits.is_empty()
        && digits.bytes().all(|ch| ch.is_ascii_digit())
        && digits.parse::<u8>().is_ok_and(|value| value <= 100)
        && (fields.len() == 2 || (percent.ends_with('%') && "left".starts_with(fields[2])))
}

pub(super) fn recent(pane: &str, rows: usize, trim: fn(&str) -> &str) -> Vec<&str> {
    let mut shown = pane
        .lines()
        .rev()
        .map(trim)
        .filter(|line| !line.trim().is_empty())
        .peekable();
    if shown
        .peek()
        .is_some_and(|line| without_agent_shortcut(line).is_none())
    {
        shown.next();
    }
    shown.take(rows).collect()
}

pub(super) const CODEX_STARTUP_UPDATE_MODAL_MARKERS: &[&str] = &[
    "update available",
    "update now (runs",
    "skip until next version",
];

const CODEX_INTERACTIVE_MODAL_MARKERS: &[&str] = &[
    "approval required",
    "allow command",
    "allow this action",
    "confirm to continue",
    "do you trust",
    "trust this folder",
    "sign in",
    "log in",
    "authentication required",
    CODEX_STARTUP_UPDATE_MODAL_MARKERS[0],
    CODEX_STARTUP_UPDATE_MODAL_MARKERS[1],
    CODEX_STARTUP_UPDATE_MODAL_MARKERS[2],
];

pub(super) fn pane_has_interactive_modal(pane: &str) -> bool {
    let recent = recent(pane, 6, |line| line.trim());
    if !recent
        .iter()
        .take(3)
        .any(|line| line_is_codex_model_first_status(line) || short_composer_footer(line))
    {
        return false;
    }
    let header = recent
        .iter()
        .position(|line| line.starts_with('›'))
        .and_then(|prompt| recent.get(prompt + 1));
    header.is_some_and(|line| modal_header(line))
}

const BLOCKING_ACTION_HINTS: &[&str] = &[
    "Press a number to choose",
    "Press enter to confirm or esc to cancel",
];

pub(super) fn action_banner_above(lines: &[&str], at: usize) -> bool {
    lines[..at]
        .iter()
        .rev()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .take(2)
        .any(|line| {
            line.contains("esc to dismiss")
                || BLOCKING_ACTION_HINTS
                    .iter()
                    .any(|hint| line.starts_with(hint))
        })
}

pub(super) fn line_is_legacy_codex_prompt(line: &str) -> bool {
    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix('›') else {
        return false;
    };
    rest.trim().is_empty()
}

pub(super) fn line_is_codex_compact_prompt_marker(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed == "›" || trimmed.starts_with("› ")
}

pub(super) fn default_context_footer(line: &str) -> Option<bool> {
    let prefix = line.trim().strip_suffix("% context left")?;
    let (idle, percent) = match prefix.strip_prefix("? for shortcuts  ") {
        Some(percent) => (true, percent.trim_start_matches(' ')),
        None => (false, prefix),
    };
    (!percent.is_empty()
        && percent.bytes().all(|b| b.is_ascii_digit())
        && percent.parse::<u8>().is_ok_and(|value| value <= 100))
    .then_some(idle)
}

pub(super) fn line_is_codex_compact_status_line(line: &str) -> bool {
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

pub(crate) fn pane_shows_codex_interactive_modal(pane: &str) -> bool {
    interactive_rows(pane.lines())
}

fn interactive_rows<'a>(rows: impl DoubleEndedIterator<Item = &'a str>) -> bool {
    rows.rev()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .take(SCAN_ROWS)
        .any(|line| modal_label(line, ModalRow::Anywhere))
}

const DISMISSIBLE_ACTION_BANNER_HINT: &str =
    "Press a number to choose · esc to dismiss · type to continue";

pub(super) fn pane_has_dismissible_action_banner(pane: &str) -> bool {
    pane_has_action_hint(pane, &[DISMISSIBLE_ACTION_BANNER_HINT])
}

fn pane_has_action_hint(pane: &str, hints: &[&str]) -> bool {
    let recent = recent(pane, 4, |line| line.trim());
    let [status, composer, hint, ..] = recent[..] else {
        return false;
    };
    let Some(status) = without_agent_shortcut(status) else {
        return false;
    };
    (line_is_codex_compact_status_line(status) || line_is_codex_fast_context_status(status))
        && line_is_codex_compact_prompt_marker(composer)
        && hints.iter().any(|expected| {
            hint == *expected
                || recent.get(3).is_some_and(|first| {
                    expected
                        .strip_prefix(*first)
                        .and_then(|rest| rest.strip_prefix(' '))
                        == Some(hint)
                })
        })
}

const MODAL_FOOTERS: &[&str] = &[
    "q close",
    "esc browse prompts",
    "enter select · esc back",
    "enter submit · esc back",
];
pub(in crate::services::codex_tui) fn last_prompt(rows: &[impl AsRef<str>]) -> Option<usize> {
    rows.iter().rposition(|row| row.as_ref().starts_with('›'))
}

fn completion_popup(plain: &str) -> bool {
    let rows: Vec<_> = plain.lines().collect();
    let Some(composer) = last_prompt(&rows) else {
        return false;
    };
    rows[..composer]
        .iter()
        .rev()
        .skip_while(|row| row.trim().is_empty())
        .take_while(|row| !row.trim().is_empty())
        .any(|row| {
            row.starts_with("› /") || row.trim_start().starts_with("enter/tab insert · esc close")
        })
}

pub(in crate::services::codex_tui) fn startup_modal(
    pane: &str,
) -> Option<(&'static str, &'static str)> {
    let plain = strip_ansi_escape_sequences(pane);
    let lines: Vec<_> = plain
        .lines()
        .rev()
        .take(40)
        .map(|line| line.trim())
        .collect();
    let selected = lines
        .iter()
        .find_map(|line| line.strip_prefix(['›', '❯', '>']))?;
    option(selected)?;
    let choices: Vec<_> = lines
        .iter()
        .filter_map(|line| option(line))
        .map(|line| line.to_ascii_lowercase())
        .collect();
    if choices.len() < 2 {
        return None;
    }
    let title = |prefix: &str| {
        lines
            .iter()
            .any(|line| line.to_ascii_lowercase().starts_with(prefix))
    };
    let choice = |prefix: &str| choices.iter().any(|line| line.starts_with(prefix));
    if (title("do you trust") || title("trust this folder?"))
        && (choice("yes, proceed") || choice("trust and continue"))
        && (choice("no, exit") || choice("quit"))
    {
        Some((
            "folder trust",
            "Open Codex in this working folder, complete its trust prompt, then retry.",
        ))
    } else if choice("sign in with chatgpt")
        && (choice("use an api key")
            || choice("sign in with an api key")
            || choice("use an openai api key")
            || choice("sign in with api key")
            || choice("provide your own api key")
            || choice("sign in with device code"))
    {
        Some((
            "sign-in",
            "Complete Codex sign-in for this runtime, then retry.",
        ))
    } else if title("update available")
        && choice("update now (runs")
        && (choice("skip until next version") || choice("skip for now"))
    {
        Some((
            "update",
            "Complete or dismiss the Codex update menu, then retry.",
        ))
    } else {
        None
    }
}

fn option(line: &str) -> Option<&str> {
    let line = line
        .strip_prefix(['›', '❯', '>'])
        .unwrap_or(line)
        .trim_start();
    numbered_choice(line, false)
}

pub(super) fn guarded_modal(pane: &str, composer: Option<usize>) -> bool {
    let Some(composer) = composer else {
        return pane_has_interactive_modal(pane)
            || recent(pane, 1, str::trim).first().is_some_and(|line| {
                line.to_ascii_lowercase()
                    .ends_with("press enter to continue")
            });
    };
    let legends = [
        "enter to confirm",
        "esc to cancel",
        "press enter to continue",
        "select an option",
    ];
    let lines: Vec<_> = pane.lines().take(composer).map(str::trim).collect();
    let mut blocks = lines.rsplit(|line| line.is_empty());
    let (controls, padded) = match blocks.next().unwrap_or_default() {
        [] => (blocks.next().unwrap_or_default(), true),
        adjacent => (adjacent, false),
    };
    let last = controls.last().copied().unwrap_or_default();
    let choice = |line: &str| {
        let cursor = line.strip_prefix('›');
        (cursor.is_some() || !padded)
            && numbered_choice(cursor.unwrap_or(line).trim(), true).is_some()
    };
    let has_choice = controls.iter().any(|line| choice(line));
    (if padded {
        has_choice
    } else {
        choice(last) || modal_label(last, ModalRow::Anywhere)
    }) || controls.iter().any(|line| {
        let lower = line.to_ascii_lowercase();
        legends.iter().any(|legend| lower.contains(legend))
            || label_lower(&lower, ModalRow::Control { has_choice })
    })
}

pub(super) fn owned_overlay(plain: &str) -> bool {
    non_completion_overlay(plain) || completion_popup(plain)
}

pub(super) fn non_completion_overlay(plain: &str) -> bool {
    pane_has_action_hint(plain, BLOCKING_ACTION_HINTS) || overlay(plain.lines())
}

fn overlay<'a>(rows: impl DoubleEndedIterator<Item = &'a str>) -> bool {
    composer_footer(rows.rev().enumerate())
        .is_some_and(|(_, line)| MODAL_FOOTERS.iter().any(|hint| line.contains(hint)))
}

pub(in crate::services::codex_tui) fn overlay_or_interactive(rows: &[String]) -> bool {
    overlay(rows.iter().map(String::as_str)) || interactive_rows(rows.iter().map(String::as_str))
}

enum ModalRow {
    Anywhere,
    Header,
    Control { has_choice: bool },
}

fn modal_label(line: &str, kind: ModalRow) -> bool {
    label_lower(&line.to_ascii_lowercase(), kind)
}

fn label_lower(line: &str, kind: ModalRow) -> bool {
    CODEX_INTERACTIVE_MODAL_MARKERS
        .iter()
        .any(|marker| match kind {
            ModalRow::Anywhere => line.contains(marker),
            ModalRow::Header => line.starts_with(marker),
            ModalRow::Control { has_choice } => line.strip_prefix(marker).is_some_and(|suffix| {
                has_choice || suffix.is_empty() || suffix.starts_with(['?', '!'])
            }),
        })
}

fn numbered_choice(line: &str, allow_parenthesis: bool) -> Option<&str> {
    let (number, text) = line.split_once(". ").or_else(|| {
        if allow_parenthesis {
            line.split_once(") ")
        } else {
            None
        }
    })?;
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(text)
}

pub(super) fn modal_header(line: &str) -> bool {
    modal_label(line, ModalRow::Header)
}

// Track raw current-row SGR state so a dim span cannot hide ordinary typed characters.
pub(super) fn compact_body_is_fully_dim(line: &str) -> bool {
    shown_dim(line, DimRead::Single)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DimRead {
    Single,
    Wrapped,
    Append,
}

pub(super) fn shown_dim(mut remaining: &str, read: DimRead) -> bool {
    let (mut dim, mut marker, mut visible) = (false, read == DimRead::Append, false);
    while let Some(character) = remaining.chars().next() {
        remaining = &remaining[character.len_utf8()..];
        if character == '\x1b' {
            let Some(sequence) = remaining.strip_prefix('[') else {
                return false;
            };
            let (parameters, after) = if read == DimRead::Append {
                let Some(end) = sequence.find(|ch: char| ch.is_ascii_alphabetic()) else {
                    break;
                };
                let after = &sequence[end + 1..];
                if sequence.as_bytes()[end] != b'm' {
                    remaining = after;
                    continue;
                }
                (&sequence[..end], after)
            } else {
                let Some(parts) = sequence.split_once('m') else {
                    return false;
                };
                if !parts
                    .0
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b';')
                {
                    return false;
                }
                parts
            };
            if read == DimRead::Single {
                let Some(value) = strict_sgr_dim(parameters, dim) else {
                    return false;
                };
                dim = value;
            } else {
                dim = crate::services::tui_input::ansi::sgr_faint(parameters, dim);
            }
            remaining = after;
        } else if read == DimRead::Single && character.is_control() {
            return false;
        } else if !marker {
            if character == '›' {
                marker = true;
            } else if read == DimRead::Single || !character.is_whitespace() {
                return false;
            }
        } else if !character.is_whitespace() {
            if !dim {
                return false;
            }
            visible = true;
        }
    }
    marker && (visible || read == DimRead::Append)
}

fn strict_sgr_dim(parameters: &str, mut dim: bool) -> Option<bool> {
    let codes = parameters
        .split(';')
        .map(|code| {
            if code.is_empty() {
                Some(0)
            } else {
                code.parse::<u16>().ok()
            }
        })
        .collect::<Option<Vec<_>>>()?;
    let mut at = 0;
    while at < codes.len() {
        match codes[at] {
            0 | 22 => dim = false,
            2 => dim = true,
            38 | 48 | 58 => {
                let channels = match codes.get(at + 1) {
                    Some(2) => 3,
                    Some(5) => 1,
                    _ => return None,
                };
                if !codes
                    .get(at + 2..at + 2 + channels)
                    .is_some_and(|values| values.iter().all(|value| *value <= 255))
                {
                    return None;
                }
                at += channels + 2;
                continue;
            }
            1 | 3..=9 | 23..=37 | 39..=47 | 49 | 53 | 55 | 59 | 90..=97 | 100..=107 => {}
            _ => return None,
        }
        at += 1;
    }
    Some(dim)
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
