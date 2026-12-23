//! Reads the active Claude composer and the status row right above its top border from one
//! `capture-pane -e` capture. Anything outside the recognised layout reads as Unknown.

mod paste_footer;

use unicode_width::UnicodeWidthStr;

use crate::services::claude_tui::prompt_readiness::normalize_prompt_readiness_panel_in_capture;
use crate::services::claude_tui::startup_dialog::detect_claude_startup_dialog;
use crate::services::tmux_common::claude_footer::{self, BYPASS_FOOTER as FOOTER};
use crate::services::tui_input::ansi::{sgr_faint, strip_ansi_escape_sequences};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Ready,
    Blocked,
    Modal {
        branch: &'static str,
        matched_line: &'static str,
    },
    ActiveTurn,
    Gone,
    Unknown,
}

const UNMEASURED_CHIPS: [&str; 3] = [
    "[Image #",
    "[...Truncated text #",
    "\u{2726} Team setup guide #",
];
const MIN_BORDER: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::claude_tui) enum Composer {
    Empty,
    /// Rows as typed: the prompt and the two-column continuation indent removed.
    Text(Vec<String>),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Footer {
    Normal,
    PasteExpand,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PaneSnapshot {
    pub(super) composer: Composer,
    pub(super) footer: Footer,
}

const UNKNOWN: PaneSnapshot = PaneSnapshot {
    composer: Composer::Unknown,
    footer: Footer::Unknown,
};

/// One captured row: all visible text, the part not drawn faint, and the row as captured.
struct Row {
    plain: String,
    solid: String,
    raw: String,
}

fn row(raw: &str) -> Row {
    use crate::services::tui_input::ansi::{Piece, pieces};
    let (mut plain, mut solid, mut faint) = (String::new(), String::new(), false);
    for piece in pieces(raw) {
        match piece {
            Piece::Text(c) => {
                plain.push(c);
                if !faint {
                    solid.push(c);
                }
            }
            Piece::Csi { params, end: 'm' } => faint = sgr_faint(params, faint),
            Piece::Csi { .. } => {}
        }
    }
    let raw = raw.to_string();
    Row { plain, solid, raw }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Submission,
    Typed,
    Measured,
}

impl AsRef<str> for Row {
    fn as_ref(&self) -> &str {
        &self.plain
    }
}

impl Layout {
    fn line(self, text: &str) -> &str {
        if self == Self::Measured {
            text
        } else {
            text.trim_start()
        }
    }

    fn prompt(self, rows: &[impl AsRef<str>]) -> Option<usize> {
        rows.iter()
            .rposition(|row| self.line(row.as_ref()).starts_with('❯'))
    }

    fn bounds(self, rows: &[impl AsRef<str>]) -> Option<(usize, usize)> {
        let prompt = self.prompt(rows)?;
        let min = if self == Self::Submission {
            1
        } else {
            MIN_BORDER
        };
        let bottom = (prompt + 1..rows.len()).find(|&i| {
            let border = self.line(rows[i].as_ref()).trim_end();
            border.chars().count() >= min && border.chars().all(|c| c == '─')
        })?;
        Some((prompt, bottom))
    }

    fn body(self, index: usize, text: &str) -> Option<&str> {
        if index != 0 {
            return text
                .strip_prefix("  ")
                .or_else(|| text.is_empty().then_some(""));
        }
        let rest = text.strip_prefix('❯')?;
        rest.strip_prefix([' ', '\u{00a0}'])
            .or_else(|| (rest.is_empty() || self == Self::Submission).then_some(rest))
    }
}

fn box_bounds(rows: &[impl AsRef<str>]) -> Option<(usize, usize)> {
    let (prompt, bottom) = Layout::Measured.bounds(rows)?;
    let top = rows[prompt.checked_sub(1)?].as_ref().trim_end();
    let base = rows[bottom].as_ref().trim_end();
    (top == base || top.starts_with('─') && top.ends_with(" ─") && top.width() == base.width())
        .then_some((prompt, bottom))
}

pub(super) fn read(capture: &str) -> PaneSnapshot {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let Some((prompt, bottom)) = box_bounds(&rows) else {
        return UNKNOWN;
    };
    // A box that closes at another width, no footer, or a row between that is no status line
    // (another box, a `!` bash-mode prompt, a blank) is stale or unread.
    let Some(foot) = (bottom + 1..rows.len()).find(|&index| {
        let text = rows[index].plain.trim_end();
        text.starts_with(FOOTER) || paste_footer::recognized(text)
    }) else {
        return UNKNOWN;
    };
    let statusline = &rows[bottom + 1..foot];
    let below = &rows[foot + 1..];
    let task_row = |row: &Row| {
        let text = row.plain.trim_end();
        text.is_empty() || (status_line(text) && !paste_footer::recognized(text))
    };
    if !statusline.iter().all(|row| status_line(&row.plain)) || !below.iter().all(task_row) {
        return UNKNOWN;
    }
    let measured = footer(rows[foot].plain.trim_end());
    PaneSnapshot {
        composer: composer(&rows[prompt..bottom]),
        footer: if paste_footer::recognized(rows[foot].plain.trim_end()) {
            Footer::PasteExpand
        } else if measured {
            Footer::Normal
        } else {
            Footer::Unknown
        },
    }
}

/// The composer's text as the owner check reads it, only when no row can be part of a wrapped
/// longer line: only a lossless body can match a recorded frame.
pub(super) fn typed_body(capture: &str) -> Option<String> {
    let screen = read(capture);
    let Composer::Text(lines) = screen.composer else {
        return None;
    };
    if screen.footer != Footer::Normal {
        return None;
    }
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let (_, bottom) = box_bounds(&rows)?;
    let width = rows[bottom].plain.trim_end().width();
    // A row as wide as the box may wrap; trailing blanks never show, so the body drops them.
    let short = |line: &String| line.as_str().width() + 4 < width;
    let body = lines.iter().map(|line| line.trim_end()).collect::<Vec<_>>();
    lines
        .iter()
        .all(short)
        .then(|| body.join("\n").trim_end().to_owned())
}

pub(crate) fn interrupt_footer(capture: &str) -> bool {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    box_bounds(&rows).is_some_and(|(_, bottom)| {
        rows[bottom + 1..]
            .iter()
            .any(|row| claude_footer::bypass_interrupt(&row.plain) == Some(true))
    })
}

pub const CLAUDE_TUI_READINESS_SCAN_LINES: usize = 36;

fn bottom_rows(capture: &str) -> impl Iterator<Item = &str> {
    capture
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(CLAUDE_TUI_READINESS_SCAN_LINES)
}

pub(crate) fn recent(capture: &str) -> Vec<&str> {
    let mut lines: Vec<_> = bottom_rows(capture).collect();
    lines.reverse();
    lines
}

pub(crate) fn has_prompt(lines: &[&str]) -> bool {
    Layout::Submission.prompt(lines).is_some()
}

pub(crate) struct Controls {
    pub(crate) selector: bool,
    pub(crate) modal: bool,
    pub(crate) matched_line: Option<&'static str>,
}

fn overlay(capture: &str) -> Option<&'static str> {
    capture.find('▔')?;
    let plain = strip_ansi_escape_sequences(capture);
    let rows: Vec<_> = plain.lines().collect();
    let bar = rows
        .iter()
        .map(|line| line.trim_end())
        .any(|line| line.len() >= MIN_BORDER * '▔'.len_utf8() && line.chars().all(|c| c == '▔'));
    (bar && box_bounds(&rows).is_none()).then_some("▔")
}

pub(crate) fn controls(capture: &str) -> Controls {
    read_controls(bottom_rows(capture).map(str::trim), overlay(capture))
}

fn read_controls<'a>(
    lines: impl Iterator<Item = &'a str>,
    overlay: Option<&'static str>,
) -> Controls {
    let (mut effort, mut adjust, mut confirm, mut allow, mut deny) =
        (false, false, None, false, false);
    for line in lines {
        let lower = line.to_lowercase();
        effort |= lower.contains("effort");
        adjust |= lower.contains(['←', '→']) && lower.contains("adjust");
        if lower.contains("enter to confirm") {
            confirm = Some("Enter to confirm");
        } else if lower.contains("esc to cancel") {
            confirm = Some("Esc to cancel");
        } else if lower.contains("enter") && lower.contains("select") {
            confirm = Some("Enter to select");
        }
        allow |= lower.contains("allow");
        deny |= lower.contains("deny") || lower.contains("reject");
    }
    let effort_selector = effort && adjust;
    let permission = (allow && deny).then_some("Allow");
    let matched_line = effort_selector
        .then_some("Effort")
        .or(confirm)
        .or(permission)
        .or(overlay);
    Controls {
        selector: effort_selector || overlay.is_some(),
        modal: matched_line.is_some(),
        matched_line,
    }
}

fn adjacent(lines: &[&str]) -> usize {
    lines
        .iter()
        .rposition(|s| s.trim().is_empty())
        .map_or(0, |i| i + 1)
}

pub(crate) struct Submission<'a> {
    lines: Vec<&'a str>,
    bounds: Option<(usize, usize)>,
    pub(crate) modal: bool,
}

pub(crate) fn submission(plain: &str) -> Submission<'_> {
    let lines: Vec<_> = plain.lines().collect();
    let bounds = Layout::Submission.bounds(&lines);
    let (above, below) = match bounds {
        Some((start, end)) => {
            let above = &lines[..start];
            (&above[adjacent(above)..], &lines[end + 1..])
        }
        None => (&lines[..], &[][..]),
    };
    let modal = detect_claude_startup_dialog(plain).is_some()
        || ModalScan::Submit
            .panel_controls(plain, above.iter().chain(below).copied())
            .modal;
    Submission {
        lines,
        bounds,
        modal,
    }
}

impl<'a> Submission<'a> {
    pub(crate) fn rows(&self) -> Option<Vec<&'a str>> {
        let (start, end) = self.bounds?;
        if self.modal || self.lines[end].starts_with(char::is_whitespace) {
            return None;
        }
        self.lines[start..end]
            .iter()
            .copied()
            .enumerate()
            .map(|(index, line)| Layout::Submission.body(index, line))
            .collect()
    }

    pub(crate) fn without_body(&self) -> Option<String> {
        let (start, end) = self.bounds?;
        self.rows()?;
        Some(
            [&self.lines[..start], &["❯"], &self.lines[end..]]
                .concat()
                .join("\n"),
        )
    }
}

pub(crate) enum ModalScan {
    Focus,
    Submit,
    Clear,
}

pub fn modal(capture: &str) -> bool {
    ModalScan::Submit.blocked(capture)
}

pub fn focus_modal(capture: &str) -> bool {
    ModalScan::Focus.blocked(capture)
}

impl ModalScan {
    pub(crate) fn blocked(&self, capture: &str) -> bool {
        let plain = strip_ansi_escape_sequences(capture);
        let normalized = normalize_prompt_readiness_panel_in_capture(&plain);
        detect_claude_startup_dialog(&normalized).is_some() || self.measured_controls(capture).modal
    }

    pub(crate) fn measured_controls(&self, capture: &str) -> Controls {
        let rows = capture.lines().map(row).collect::<Vec<_>>();
        let (prompt, below) =
            box_bounds(&rows).map_or((rows.len(), rows.len()), |(prompt, bottom)| {
                let below = if composer(&rows[prompt..bottom]) == Composer::Unknown {
                    prompt
                } else {
                    bottom
                };
                (prompt, below)
            });
        self.panel_controls(
            capture,
            rows[..prompt]
                .iter()
                .chain(&rows[below..])
                .map(|r| r.plain.as_str()),
        )
    }

    fn panel_controls<'a>(
        &self,
        capture: &str,
        lines: impl DoubleEndedIterator<Item = &'a str>,
    ) -> Controls {
        static TURN_END: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^✻ \S+ for [0-9]+[hms](?: [0-9]+[hms])*(?: · done [0-9]{1,2}:[0-9]{2}(?: [AP]M)?(?: · .+)?)?$").unwrap()
        });
        static PANEL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"(?i)(?:^|·)\s*(?:❯\s*)?(?:press )?(?:esc to cancel|enter to (?:confirm|select))\s*(?:·|$)",
                r"|^(?:❯\s*(?:\d+[.)]\s*)?|\d+[.)]\s*)(?:allow|deny|reject)\b",
                r"|(?:(?:^|\?\s+)allow\s*(?:or|[/·])\s*(?:deny|reject)|^(?:allow|deny|reject))(?: (?:once|always|this time))?[.?]?$",
                r"|^effort(?:$|\s{2,}|:|\s+.*[─\[])|^[←→/ ]+\s*(?:to )?adjust(?:$|\s*·|\s+enter to confirm)",
                r"|^❯\s*.*(?:esc to cancel|enter to (?:confirm|select))"
            )).unwrap()
        });
        let mut visible = lines
            .rev()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(CLAUDE_TUI_READINESS_SCAN_LINES)
            .peekable();
        let mut history = false;
        let mut panel = Vec::new();
        while let Some(line) = visible.next() {
            if TURN_END.is_match(line) {
                if !matches!(self, Self::Clear) {
                    break;
                }
                history = true;
            }
            if history
                && line.eq_ignore_ascii_case("Esc to cancel")
                && !visible.peek().is_some_and(|above| {
                    above.starts_with('❯')
                        || above.starts_with(|ch: char| ch.is_ascii_digit())
                        || above.ends_with('?')
                })
            {
                continue;
            }
            if PANEL.is_match(line) {
                panel.push(line);
            }
        }
        read_controls(panel.into_iter().rev(), overlay(capture))
    }
}

/// A status-line or task-list row, drawn two columns in like the footer; never a box edge, a
/// prompt or a second footer.
fn status_line(row: &str) -> bool {
    let first = row
        .strip_prefix("  ")
        .and_then(|rest| rest.trim_start().chars().next());
    !row.starts_with(FOOTER)
        && first.is_some_and(|c| c != '❯' && !('\u{2500}'..='\u{257f}').contains(&c))
}

/// The bypass-mode footer with a measured suffix, or the folded-paste hint; a footer cut at
/// the edge or carrying an unmeasured suffix is not.
fn footer(row: &str) -> bool {
    claude_footer::bypass_interrupt(row).is_some() || paste_footer::recognized(row)
}

fn composer(rows: &[Row]) -> Composer {
    let mut lines = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let (Some(plain), Some(solid)) = (
            Layout::Measured.body(index, &row.plain),
            Layout::Measured.body(index, &row.solid),
        ) else {
            return Composer::Unknown;
        };
        // Only the measured placeholder shape proves an empty composer; other faint rows stay unread.
        if plain != solid {
            let blank = rows.len() == 1 && solid.trim().is_empty();
            return if blank && measured_placeholder(&row.raw) {
                Composer::Empty
            } else {
                Composer::Unknown
            };
        }
        // An attachment chip stands for a payload the rows do not show.
        if UNMEASURED_CHIPS.iter().any(|chip| plain.contains(chip)) {
            return Composer::Unknown;
        }
        lines.push(plain.to_owned());
    }
    match (lines.len(), lines.iter().all(|line| line.trim().is_empty())) {
        (1, true) => Composer::Empty,
        (_, true) => Composer::Unknown,
        _ => Composer::Text(lines),
    }
}

/// The idle placeholder as Claude Code 2.1.292 draws it: the prompt and a no-break space, then one
/// faint run of plain text closed by a full reset at the row's end. The words are never checked.
fn measured_placeholder(raw: &str) -> bool {
    let Some((_, rest)) = raw.split_once("\u{276f}\u{00a0}") else {
        return false;
    };
    let run = rest.trim_end().strip_prefix("\x1b[2m");
    let text = run.and_then(|run| run.strip_suffix("\x1b[0m"));
    text.is_some_and(|text| !text.trim().is_empty() && !text.contains('\x1b'))
}

pub(crate) fn typed(capture: &str) -> Option<bool> {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let (prompt, end) = Layout::Typed.bounds(&rows)?;
    Some(has_text(&rows[prompt..end]))
}

fn has_text(rows: &[Row]) -> bool {
    let solid = rows.iter().map(|row| row.solid.as_str());
    let text = solid.collect::<String>().replacen('❯', "", 1);
    text.chars().any(|c| !c.is_whitespace())
}

#[cfg(test)]
mod drift_023 {
    use super::*;
    use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
    use crate::services::tui_o::shadow::ShadowProvider;

    #[test]
    fn real_narrow_slash_overlay_captures_block_input_without_footer_hints() {
        for capture in [
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mHelp \x1b[38;5;16m\x1b[48;5;153m General \x1b[0m  Commands\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mHooks\x1b[0m\n",
            "\x1b[39m▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mMCP servers\x1b[0m\n",
            "\x1b[39m\x1b[49m▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mMemory\x1b[0m\n",
            "\x1b[39m▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mPermissions  \x1b[0mRecently blocked  \x1b[1m\x1b[38;5;16m\x1b[48;5;153m Allow \x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mPlugins \x1b[7m Discover \x1b[0m  Installed\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mResume session\x1b[0m\n\n  \x1b[38;5;248m⌕ type to search\x1b[39m\n\x1b[38;5;248m    nogit\x1b[39m\n\n  \x1b[38;5;248mNo sessions in this project yet\x1b[39m\n\n  \x1b[38;5;248mctrl+a to show all projects · ctrl+b to\x1b[39m\n\x1b[38;5;248m  only show current branch · esc to\x1b[39m\n\x1b[38;5;248m  close\x1b[39m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mRewind\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSkills\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSettings \x1b[38;5;16m\x1b[48;5;153m Status \x1b[0m  Config   Usage\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mBackground\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSettings  \x1b[0mStatus   Config  \x1b[1m\x1b[38;5;16m\x1b[48;5;153m Usage \x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mHelp \x1b[38;5;16m\x1b[48;5;153m General \x1b[0m  Commands   Custom commands\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mHooks\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mMCP servers\x1b[0m\n",
            "\x1b[39m\x1b[49m▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mMemory\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mPermissions  \x1b[0mRecently blocked  \x1b[1m\x1b[38;5;16m\x1b[48;5;153m Allow \x1b[0m  Ask   Deny\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mPlugins \x1b[7m Discover \x1b[0m  Installed   Built-in   Marketplaces\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mResume session\x1b[0m\n\n\x1b[1m  \x1b[0m\x1b[38;5;248m⌕ type to search\x1b[39m\n    \x1b[38;5;248mnogit\x1b[39m\n\n  \x1b[38;5;248mNo sessions in this project yet\x1b[39m\n\n  \x1b[38;5;248mctrl+a to show all projects · ctrl+b to only show\x1b[39m\n\x1b[38;5;248m  current branch · esc to close\x1b[39m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mRewind\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSkills\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSettings \x1b[38;5;16m\x1b[48;5;153m Status \x1b[0m  Config   Usage   Stats\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mBackground\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSettings  \x1b[0mStatus   Config  \x1b[1m\x1b[38;5;16m\x1b[48;5;153m Usage \x1b[0m  Stats\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mHelp \x1b[38;5;16m\x1b[48;5;153m General \x1b[0m  Commands   Custom commands\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mHooks\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mMCP servers\x1b[0m\n",
            "\x1b[39m\x1b[49m▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mMemory\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mPermissions  \x1b[0mRecently blocked  \x1b[1m\x1b[38;5;16m\x1b[48;5;153m Allow \x1b[0m  Ask   Deny   Auto mode\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mPlugins \x1b[7m Discover \x1b[0m  Installed   Built-in   Marketplaces   Errors\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mResume session\x1b[0m\n\n\x1b[1m  \x1b[0m\x1b[38;5;248m⌕ type to search\x1b[39m\n    \x1b[38;5;248mnogit\x1b[39m\n\n  \x1b[38;5;248mNo sessions in this project yet\x1b[39m\n\n  \x1b[38;5;248mctrl+a to show all projects · ctrl+b to only show current branch · esc\x1b[39m\n\x1b[38;5;248m  to close\x1b[39m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mRewind\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSkills\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSettings \x1b[38;5;16m\x1b[48;5;153m Status \x1b[0m  Config   Usage   Stats\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mBackground\x1b[0m\n",
            "▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔\n  \x1b[1mSettings  \x1b[0mStatus   Config  \x1b[1m\x1b[38;5;16m\x1b[48;5;153m Usage \x1b[0m  Stats\n",
        ] {
            assert!(modal(capture) && focus_modal(capture) && ModalScan::Clear.blocked(capture));
            assert!(controls(capture).modal);
            assert!(ModalScan::Submit.measured_controls(capture).selector);
            assert_eq!(
                judge_pane(ShadowProvider::Claude, capture),
                PaneVerdict::Modal
            );
        }
    }

    #[test]
    fn real_live_and_stopped_composer_captures_keep_their_text() {
        const WIDE: &str = "\x1b[38;5;244m  \x1b[38;5;211m⏵⏵ bypass permissions on \x1b[38;5;248m(shift+tab to cycle)\x1b[39m\n";
        const NARROW: &str = "\x1b[38;5;244m  \x1b[38;5;211m⏵⏵ bypass permissions on\x1b[39m\n";
        for (capture, text, footer) in [
            (
                "\x1b[38;5;244m─────────────────────────────────────────────────────────── 판독 시험 이름 ─\n\x1b[39m❯\u{a0}\n\x1b[38;5;244m────────────────────────────────────────────────────────────────────────────\n",
                "",
                WIDE,
            ),
            (
                "\x1b[38;5;244m─────────────────────────────────────────────────────────── 판독 시험 이름 ─\n\x1b[39m❯\u{a0}붙여 둔 글입니다\n\x1b[38;5;244m────────────────────────────────────────────────────────────────────────────\n",
                "붙여 둔 글입니다",
                WIDE,
            ),
            (
                "\x1b[38;5;244m────────────────────────── 판독 시험 이름 ─\n\x1b[39m❯\u{a0}\n\x1b[38;5;244m───────────────────────────────────────────\n",
                "",
                NARROW,
            ),
            (
                "\x1b[38;5;244m────────────────────────── 판독 시험 이름 ─\n\x1b[39m❯\u{a0}붙여 둔 글입니다\n\x1b[38;5;244m───────────────────────────────────────────\n",
                "붙여 둔 글입니다",
                NARROW,
            ),
            (
                "\x1b[38;5;244m─────────────────────────────────────────────────────────── 판독 시험 이름 ─\n\x1b[39m❯\u{a0}하나부터 스물까지 한 줄에 하나씩 세어 줘\n\x1b[38;5;244m────────────────────────────────────────────────────────────────────────────\n",
                "하나부터 스물까지 한 줄에 하나씩 세어 줘",
                WIDE,
            ),
            (
                "\x1b[38;5;244m───────────────────────────────────────────\n\x1b[39m❯\u{a0}\n\x1b[38;5;244m───────────────────────────────────────────\n",
                "",
                NARROW,
            ),
            (
                "\x1b[38;5;244m────────────────────────────────────────────────────────────\n\x1b[39m❯\u{a0}\n\x1b[38;5;244m────────────────────────────────────────────────────────────\n",
                "",
                WIDE,
            ),
            (
                "\x1b[38;5;244m────────────────────────────────────────────────────────────────────────────\n\x1b[39m❯\u{a0}\n\x1b[38;5;244m────────────────────────────────────────────────────────────────────────────\n",
                "",
                WIDE,
            ),
        ] {
            let rows: Vec<_> = capture.lines().map(row).collect();
            let (prompt, bottom) = box_bounds(&rows).expect("captured composer");
            let expected = if text.is_empty() {
                Composer::Empty
            } else {
                Composer::Text(vec![text.into()])
            };
            assert_eq!(composer(&rows[prompt..bottom]), expected);
            let pane = [capture, footer].concat();
            assert_eq!(
                typed_body(&pane).as_deref(),
                (!text.is_empty()).then_some(text)
            );
            assert!(!modal(capture) && !focus_modal(capture) && !ModalScan::Clear.blocked(capture));
            assert!(!controls(capture).modal);
            assert_ne!(
                judge_pane(ShadowProvider::Claude, capture),
                PaneVerdict::Modal
            );
        }
    }
}
