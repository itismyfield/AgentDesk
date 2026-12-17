//! Reads the active Claude composer and the status row right above its top border from one
//! `capture-pane -e` capture. Anything outside the recognised layout reads as Unknown.

mod paste_footer;

use crate::services::claude_tui::prompt_readiness::normalize_prompt_readiness_panel_in_capture;
use crate::services::claude_tui::startup_dialog::detect_claude_startup_dialog;
use crate::services::tmux_common::claude_footer::{self, BYPASS_FOOTER as FOOTER};
use crate::services::tui_input::ansi::{sgr_faint, strip_ansi_escape_sequences};

/// Draft chips whose payload is not measured to survive a stash round trip.
const UNMEASURED_CHIPS: [&str; 3] = [
    "[Image #",
    "[...Truncated text #",
    "\u{2726} Team setup guide #",
];
const STASHED: &str = "\u{203a} stashed";
const MIN_BORDER: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::services::claude_tui) enum Composer {
    Empty,
    /// Rows as typed: the prompt and the two-column continuation indent removed.
    Text(Vec<String>),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stash {
    Present,
    AbsentInRecognizedLayout,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Footer {
    Normal,
    PasteExpand,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Screen {
    pub(super) composer: Composer,
    pub(super) stash: Stash,
    pub(super) footer: Footer,
}

const UNKNOWN: Screen = Screen {
    composer: Composer::Unknown,
    stash: Stash::Unknown,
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

fn box_bounds(rows: &[Row]) -> Option<(usize, usize)> {
    let (prompt, bottom) = Layout::Measured.bounds(rows)?;
    let top = rows[prompt.checked_sub(1)?].plain.trim_end();
    (top == rows[bottom].plain.trim_end()).then_some((prompt, bottom))
}

/// A typed draft C-s may park: not while `› stashed` above the box shows a stash C-s would replace.
pub(in crate::services::claude_tui) fn parkable(capture: &str) -> bool {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let Some((prompt, bottom)) = box_bounds(&rows) else {
        return false;
    };
    let width = rows[prompt - 1].plain.trim_end().chars().count();
    let unavailable = prompt.checked_sub(2).is_some_and(|status| {
        let row = &rows[status].plain;
        match stash(row, width) {
            Stash::Present => true,
            Stash::Unknown => row.trim_end().ends_with(" · /effort"),
            Stash::AbsentInRecognizedLayout => false,
        }
    });
    !unavailable && matches!(composer(&rows[prompt..bottom]), Composer::Text(_))
}

/// Unknown never triggers C-s: a faint or incomplete field may hide an old stash toggle.
pub(in crate::services::claude_tui) fn input_box(capture: &str) -> Composer {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    box_bounds(&rows).map_or(Composer::Unknown, |(prompt, bottom)| {
        composer(&rows[prompt..bottom])
    })
}

/// The bottom-most `❯` row between two equal full borders; below, only status-line rows, the
/// first footer row, then blanks or two-column task rows such as a running agent list.
pub(super) fn read(capture: &str) -> Screen {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let Some((prompt, bottom)) = box_bounds(&rows) else {
        return UNKNOWN;
    };
    let Some(status) = prompt.checked_sub(2) else {
        return UNKNOWN;
    };
    let width = rows[prompt - 1].plain.trim_end().chars().count();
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
    // A cut or unmeasured footer still proves the live box, but leaves stash and footer unread.
    let measured = footer(rows[foot].plain.trim_end());
    // A stash marker under the box is in no measured layout, so the row above cannot rule it out.
    let marked = |row: &Row| row.plain.contains('\u{203a}') || row.plain.contains("stash");
    Screen {
        composer: composer(&rows[prompt..bottom]),
        stash: if !measured || statusline.iter().chain(below).any(marked) {
            Stash::Unknown
        } else {
            stash(&rows[status].plain, width)
        },
        footer: if paste_footer::recognized(rows[foot].plain.trim_end()) {
            Footer::PasteExpand
        } else if measured {
            Footer::Normal
        } else {
            Footer::Unknown
        },
    }
}

/// A box with nothing typed and no stash shown above it; an unrecognized status line, footer or
/// placeholder leaves it empty, and only a recognized stash row counts as a stash.
pub(super) fn empty_without_stash(capture: &str) -> bool {
    !shows_stash(capture) && typed(capture) == Some(false)
}

/// Whether the stash marker shows beside the box, right above it or under it; scrollback above
/// the box never counts.
pub(super) fn shows_stash(capture: &str) -> bool {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let Some((prompt, bottom)) = box_bounds(&rows) else {
        return false;
    };
    let above = prompt.checked_sub(2).map(|status| &rows[status]);
    (rows[bottom + 1..].iter().chain(above)).any(|row| row.plain.contains(STASHED))
}

/// The composer's text as the owner check reads it, only when no row can be part of a wrapped
/// longer line: only a lossless body can match a recorded frame.
pub(super) fn typed_body(capture: &str) -> Option<String> {
    let screen = read(capture);
    let Composer::Text(lines) = screen.composer else {
        return None;
    };
    if screen.footer != Footer::Normal || shows_stash(capture) {
        return None;
    }
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let (prompt, _) = box_bounds(&rows)?;
    let width = rows[prompt - 1].plain.trim_end().chars().count();
    // A row as wide as the box may wrap; trailing blanks never show, so the body drops them.
    let short = |line: &String| unicode_width::UnicodeWidthStr::width(line.as_str()) + 4 < width;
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

pub(crate) fn last_prompt<'a>(lines: &'a [&'a str]) -> Option<(&'a str, &'a [&'a str])> {
    let at = Layout::Submission.prompt(lines)?;
    Some((lines[at], &lines[at + 1..]))
}

pub(crate) struct Controls {
    pub(crate) selector: bool,
    pub(crate) modal: bool,
    pub(crate) matched_line: Option<&'static str>,
}

pub(crate) fn controls(capture: &str) -> Controls {
    let (mut effort, mut adjust, mut confirm, mut allow, mut deny) =
        (false, false, None, false, false);
    for line in bottom_rows(capture).map(str::trim) {
        let lower = line.to_lowercase();
        effort |= lower.contains("effort");
        adjust |= lower.contains(['←', '→']) && lower.contains("adjust");
        let ascii = line.to_ascii_lowercase();
        if ascii.contains("enter to confirm") {
            confirm = Some("Enter to confirm");
        } else if ascii.contains("esc to cancel") {
            confirm = Some("Esc to cancel");
        } else if ascii.contains("enter") && ascii.contains("select") {
            confirm = Some("Enter to select");
        }
        allow |= ascii.contains("allow");
        deny |= ascii.contains("deny") || ascii.contains("reject");
    }
    let selector = effort && adjust;
    let matched_line = if selector {
        Some("Effort")
    } else {
        confirm.or((allow && deny).then_some("Allow"))
    };
    Controls {
        selector,
        modal: matched_line.is_some(),
        matched_line,
    }
}

#[cfg(unix)]
pub(crate) fn first_key_controls(capture: &str) -> Controls {
    static TURN_END: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^✻ \S+ for [0-9]+[hms](?: [0-9]+[hms])*(?: · done [0-9]{1,2}:[0-9]{2}(?: [AP]M)?(?: · .+)?)?$").unwrap()
    });
    static PANEL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)(?:^|·)\s*(?:❯\s*)?(?:press )?(?:esc to cancel|enter to (?:confirm|select))\s*(?:·|$)",
            r"|^(?:❯\s*(?:\d+[.)]\s*)?|\d+[.)]\s*)(?:allow|deny|reject)\b",
            r"|^(?:allow(?:\s*(?:or|[/·])\s*(?:deny|reject))?|deny|reject)(?: (?:once|always|this time))?[.?]?$",
            r"|^effort(?:$|\s{2,}|:|\s+.*[─\[])|^[←→/ ]+\s*(?:to )?adjust(?:$|\s*·)",
            r"|^❯\s*.*(?:esc to cancel|enter to (?:confirm|select))"
        )).unwrap()
    });
    let rows = capture.lines().map(row).collect::<Vec<_>>();
    let (prompt, below) = box_bounds(&rows).map_or((rows.len(), rows.len()), |(prompt, bottom)| {
        let below = if composer(&rows[prompt..bottom]) == Composer::Unknown {
            prompt
        } else {
            bottom
        };
        (prompt, below)
    });
    let panel = rows[..prompt]
        .iter()
        .chain(&rows[below..])
        .rev()
        .map(|row| row.plain.trim())
        .filter(|line| !line.is_empty())
        .take(CLAUDE_TUI_READINESS_SCAN_LINES)
        .take_while(|line| !TURN_END.is_match(line))
        .filter(|line| PANEL.is_match(line))
        .collect::<Vec<_>>();
    controls(&panel.join("\n"))
}

fn adjacent(lines: &[&str]) -> usize {
    lines
        .iter()
        .rposition(|s| s.trim().is_empty())
        .map_or(0, |i| i + 1)
}

fn chrome_controls(above: &[&str], below: &[&str]) -> Controls {
    controls(&[above, below].concat().join("\n"))
}

pub(crate) struct Submission<'a> {
    lines: Vec<&'a str>,
    bounds: Option<(usize, usize)>,
    pub(crate) modal: bool,
}

pub(crate) fn submission(plain: &str) -> Submission<'_> {
    let lines: Vec<_> = plain.lines().collect();
    let bounds = Layout::Submission.bounds(&lines);
    let modal = detect_claude_startup_dialog(plain).is_some()
        || match bounds {
            Some((start, end)) => {
                let above = &lines[..start];
                chrome_controls(&above[adjacent(above)..], &lines[end + 1..]).modal
            }
            None => controls(plain).modal,
        };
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

    pub(crate) fn empty_when_present(&self, measured: impl FnOnce() -> bool) -> bool {
        Layout::Submission.prompt(&self.lines).is_none()
            || self
                .rows()
                .is_some_and(|rows| rows.len() == 1 && (rows[0].is_empty() || measured()))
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
        let blocked = match self {
            Self::Focus => detect_claude_startup_dialog(&normalized).is_some(),
            Self::Submit | Self::Clear => submission(&normalized).modal,
        };
        blocked || self.measured_controls(capture, &plain).modal
    }

    pub(crate) fn measured_controls(&self, capture: &str, plain: &str) -> Controls {
        let rows = capture.lines().map(row).collect::<Vec<_>>();
        let Some((prompt, bottom)) = box_bounds(&rows) else {
            return controls(plain);
        };
        static TURN_END: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^✻ \S+ for [0-9]+[hms](?: [0-9]+[hms])*$").unwrap()
        });
        static PANEL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(concat!(
                r"(?i)(?:^|·)\s*(?:esc to cancel|enter to (?:confirm|select))\s*(?:·|$)",
                r"|\b(?:allow|deny|reject|effort)\b|[←→❯]"
            ))
            .unwrap()
        });
        let mut lines = rows.iter().map(AsRef::as_ref).collect::<Vec<&str>>();
        let above = &mut lines[..prompt - 1];
        let gap = adjacent(above);
        let start = match self {
            Self::Clear => 0,
            Self::Focus | Self::Submit => above
                .iter()
                .rposition(|line| TURN_END.is_match(line.trim()))
                .map_or(0, |i| i + 1),
        };
        for line in above[..gap].iter_mut().skip(start) {
            if !line.trim().is_empty() && !PANEL.is_match(line) {
                *line = "…";
            }
        }
        let below = match composer(&rows[prompt..bottom]) {
            Composer::Unknown => prompt,
            _ => bottom,
        };
        chrome_controls(&lines[start..prompt], &lines[below..])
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

/// Only the row right above the top border counts; scrollback never does.
fn stash(status: &str, width: usize) -> Stash {
    let text = status.trim();
    if text == STASHED || text.ends_with(&format!(" \u{b7} {STASHED}")) {
        return Stash::Present;
    }
    if text.contains('\u{203a}') || text.contains("stash") {
        return Stash::Unknown;
    }
    if text.is_empty() {
        return Stash::AbsentInRecognizedLayout;
    }
    // A right-aligned row drawn whole: padding on the left, its last cell two columns from the edge.
    let drawn = status.trim_end();
    // Measured on Claude Code 2.1.309: this effort row uses a one-cell `◉`.
    let measured_effort = drawn.trim() == "◉ xhigh · /effort";
    let whole = drawn.starts_with(' ')
        && (measured_effort || drawn.chars().all(|c| c.is_ascii() || c == '\u{b7}'))
        && drawn.chars().count() + 2 == width;
    if whole {
        Stash::AbsentInRecognizedLayout
    } else {
        Stash::Unknown
    }
}

pub(super) fn typed(capture: &str) -> Option<bool> {
    let rows: Vec<Row> = capture.lines().map(row).collect();
    let (prompt, end) = Layout::Typed.bounds(&rows)?;
    Some(has_text(&rows[prompt..end]))
}

fn has_text(rows: &[Row]) -> bool {
    let solid = rows.iter().map(|row| row.solid.as_str());
    let text = solid.collect::<String>().replacen('❯', "", 1);
    text.chars().any(|c| !c.is_whitespace())
}
