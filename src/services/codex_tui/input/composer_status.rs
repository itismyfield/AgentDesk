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
    let status = strip_warning_notice(line);
    // An invalid right-aligned notice cannot stand in for an opaque clipped slot.
    if status == line && line.contains("  ⚠ ") {
        return Vec::new();
    }
    status.split('·').map(str::trim).collect()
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
fn short_composer_footer(line: &str) -> bool {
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

pub(super) fn pane_has_dim_composer(pane: &str) -> bool {
    let Some((at, body)) = composer_draft_with_start_in_pane(pane) else {
        return false;
    };
    let plain = super::strip_ansi_escape_sequences(pane);
    plain
        .lines()
        .nth(at)
        .is_some_and(|line| line.starts_with('›'))
        && (body.is_empty()
            || (!body.contains('\n')
                && pane.lines().nth(at).is_some_and(compact_body_is_fully_dim)))
}

pub(super) fn compact_composer_prompt(recent: &[&str]) -> Option<usize> {
    let status = usize::from(
        recent
            .first()
            .is_some_and(|line| line.trim_start().starts_with("← for agents")),
    );
    let prompt = recent.get(status + 1)?;
    let footer = recent[status];
    (super::line_is_codex_compact_prompt_marker(prompt)
        && (super::line_is_codex_compact_status_line(footer)
            || line_is_codex_fast_context_status(footer)
            || (short_composer_footer(footer) && !super::line_is_legacy_codex_prompt(prompt))))
    .then_some(status + 1)
}

pub(super) fn pane_has_interactive_modal(pane: &str) -> bool {
    let recent: Vec<&str> = pane
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(6)
        .collect();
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
    header.is_some_and(|line| {
        let lower = line.to_ascii_lowercase();
        super::CODEX_INTERACTIVE_MODAL_MARKERS
            .iter()
            .any(|marker| lower.starts_with(marker))
    })
}

fn action_banner_above(lines: &[&str], at: usize) -> bool {
    lines[..at]
        .iter()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(2)
        .any(|line| {
            line.contains("esc to dismiss")
                || line.trim_start().starts_with("Press a number to choose")
        })
}

pub(super) fn composer_draft_with_start_in_pane(pane: &str) -> Option<(usize, String)> {
    let raw: Vec<&str> = pane.lines().collect();
    let plain = super::strip_ansi_escape_sequences(pane);
    let lines: Vec<&str> = plain.lines().collect();
    if lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .is_some_and(|at| lines[at].starts_with('›') && compact_body_is_fully_dim(raw[at]))
    {
        let at = lines.iter().rposition(|line| !line.trim().is_empty())?;
        let body = lines[at].strip_prefix('›')?.trim();
        let header = lines[..at]
            .iter()
            .rev()
            .find(|line| !line.trim().is_empty());
        let modal = header.is_some_and(|line| {
            let lower = line.trim().to_ascii_lowercase();
            super::CODEX_INTERACTIVE_MODAL_MARKERS
                .iter()
                .any(|marker| lower.starts_with(marker))
        });
        return (matches!(
            body,
            "Ask Codex to do anything" | "Use /skills to list available skills"
        ) && compact_body_is_fully_dim(raw.get(at)?)
            && !modal
            && !action_banner_above(&lines, at)
            && !super::pane_has_codex_active_turn_in_pane(&plain))
        .then(|| (at, body.to_string()));
    }
    let footer = lines.iter().rposition(|line| {
        super::line_is_codex_footer_hint(line)
            || line_is_codex_model_first_status(line)
            || line_is_codex_fast_context_status(line)
            || super::line_is_codex_compact_status_line(line)
            || short_composer_footer(line)
    })?;
    if lines[footer + 1..]
        .iter()
        .any(|line| !line.trim().is_empty())
    {
        return None;
    }
    let end = (0..footer).rfind(|&at| !lines[at].trim().is_empty())?;
    let border = |line: &str, left: char, right: char| {
        line.trim()
            .strip_prefix(left)
            .and_then(|body| body.strip_suffix(right))
            .is_some_and(|body| {
                body.chars().count() + 2 >= super::COMPOSER_EDGE_MIN_GLYPHS
                    && body.chars().all(|ch| ch == '─')
            })
    };
    if border(lines[end], '╰', '╯') {
        let start = (0..end).rfind(|&at| border(lines[at], '╭', '╮'))?;
        let mut rows = Vec::new();
        let mut cursors = 0;
        for line in &lines[start + 1..end] {
            let body = line
                .trim_start()
                .strip_prefix("│ ")?
                .strip_suffix('│')?
                .trim_end();
            let body = if let Some(body) = body.strip_suffix('▌') {
                cursors += 1;
                body.strip_suffix(' ').unwrap_or(body)
            } else {
                body
            };
            if body.contains('▌') {
                return None;
            }
            rows.push(body);
        }
        return (cursors == 1).then(|| (start, rows.join("\n")));
    }
    let start = (0..=end).rfind(|&at| lines[at].starts_with('›'))?;
    let first = lines[start].strip_prefix('›')?;
    let mut rows = vec![first.strip_prefix(' ').unwrap_or(first)];
    for line in &lines[start + 1..=end] {
        rows.push(line.strip_prefix("  ").or(line.is_empty().then_some(""))?);
    }
    if short_composer_footer(lines[footer])
        && (action_banner_above(&lines, start) || rows.iter().all(|row| row.trim().is_empty()))
    {
        return None;
    }
    Some((start, rows.join("\n")))
}

// Track raw current-row SGR state so a dim span cannot hide ordinary typed characters.
pub(super) fn compact_body_is_fully_dim(line: &str) -> bool {
    let mut remaining = line;
    let (mut dim, mut marker, mut body) = (false, false, false);
    while !remaining.is_empty() {
        if let Some(sequence) = remaining.strip_prefix("\x1b[") {
            let Some((parameters, after)) = sequence.split_once('m') else {
                return false;
            };
            if !parameters
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b';')
            {
                return false;
            }
            let Some(codes) = parameters
                .split(';')
                .map(|code| {
                    if code.is_empty() {
                        Some(0)
                    } else {
                        code.parse::<u16>().ok()
                    }
                })
                .collect::<Option<Vec<_>>>()
            else {
                return false;
            };
            let mut at = 0;
            while at < codes.len() {
                match codes[at] {
                    0 | 22 => dim = false,
                    2 => dim = true,
                    38 | 48 | 58 => {
                        let channels = match codes.get(at + 1) {
                            Some(2) => 3,
                            Some(5) => 1,
                            _ => return false,
                        };
                        if !codes
                            .get(at + 2..at + 2 + channels)
                            .is_some_and(|values| values.iter().all(|value| *value <= 255))
                        {
                            return false;
                        }
                        at += channels + 2;
                        continue;
                    }
                    1 | 3..=9 | 23..=37 | 39..=47 | 49 | 53 | 55 | 59 | 90..=97 | 100..=107 => {}
                    _ => return false,
                }
                at += 1;
            }
            remaining = after;
            continue;
        }
        let mut characters = remaining.chars();
        let Some(character) = characters.next() else {
            return false;
        };
        remaining = characters.as_str();
        if character.is_control() {
            return false;
        }
        if !marker {
            if character != '›' {
                return false;
            }
            marker = true;
        } else if !character.is_whitespace() {
            if !dim {
                return false;
            }
            body = true;
        }
    }
    marker && body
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
