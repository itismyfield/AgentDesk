use super::composer_status::{
    Footer, SCAN_ROWS, action_status, composer_footer, last_prompt,
    line_is_codex_compact_prompt_marker, modal_header_status, recent, without_agent_shortcut,
};
use crate::services::tui_input::ansi::strip_ansi_escape_sequences;

pub(in crate::services::codex_tui) struct ModalJudge<'rows, 'text> {
    rows: &'rows [&'text str],
}

impl<'rows, 'text> ModalJudge<'rows, 'text> {
    pub(in crate::services::codex_tui) fn new(rows: &'rows [&'text str]) -> Self {
        Self { rows }
    }

    pub(in crate::services::codex_tui) fn ready_header(&self) -> bool {
        let recent: Vec<_> = recent(self.rows).take(6).collect();
        if !recent.iter().take(3).any(|line| modal_header_status(line)) {
            return false;
        }
        recent
            .iter()
            .position(|line| line.starts_with('›'))
            .and_then(|prompt| recent.get(prompt + 1))
            .is_some_and(|line| modal_label(line, ModalRow::Header))
    }

    pub(in crate::services::codex_tui) fn action_banner_above(&self, at: usize) -> bool {
        self.rows[..at]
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

    fn action_hint(&self, hints: &[&str]) -> bool {
        let recent: Vec<_> = recent(self.rows).take(4).collect();
        let [status, composer, hint, ..] = recent[..] else {
            return false;
        };
        let Some(status) = without_agent_shortcut(status) else {
            return false;
        };
        action_status(status)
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

    pub(in crate::services::codex_tui) fn dismissible_banner(&self) -> bool {
        self.action_hint(&[DISMISSIBLE_ACTION_BANNER_HINT])
    }

    fn footer_overlay(&self) -> bool {
        composer_footer(self.rows.iter().rev().copied().enumerate())
            .is_some_and(|(_, line)| MODAL_FOOTERS.iter().any(|hint| line.contains(hint)))
    }

    fn completion_popup(&self) -> bool {
        let Some(composer) = last_prompt(self.rows) else {
            return false;
        };
        self.rows[..composer]
            .iter()
            .rev()
            .skip_while(|row| row.trim().is_empty())
            .take_while(|row| !row.trim().is_empty())
            .any(|row| {
                row.starts_with("› /")
                    || row.trim_start().starts_with("enter/tab insert · esc close")
            })
    }

    pub(in crate::services::codex_tui) fn display(&self) -> bool {
        self.footer_overlay() || legacy_anywhere(self.rows.iter().copied())
    }

    pub(in crate::services::codex_tui) fn owned_overlay(&self, include_completion: bool) -> bool {
        self.action_hint(BLOCKING_ACTION_HINTS)
            || self.footer_overlay()
            || (include_completion && self.completion_popup())
    }

    pub(in crate::services::codex_tui) fn guarded(&self, composer: Option<usize>) -> bool {
        let lines: Vec<_> = self.rows.iter().map(|line| line.trim()).collect();
        let boundary = match composer {
            Some(start) if selected_choice(lines[start]) => {
                let first = lines[..start]
                    .iter()
                    .rposition(|line| line.is_empty())
                    .map_or(0, |at| at + 1);
                if lines[start + 1..]
                    .iter()
                    .any(|line| modal_legend(&line.to_ascii_lowercase()))
                    || startup_menu(&lines[first..]).is_some()
                {
                    return true;
                }
                start
            }
            Some(start) => start,
            None if self.ready_header() => return true,
            None => match composer_footer(lines.iter().copied().enumerate().rev()) {
                Some((_, line)) if line.to_ascii_lowercase().ends_with(CONTINUE_HINT) => {
                    return true;
                }
                Some((at, status)) if Footer::read(status).is_some() => at,
                _ => return false,
            },
        };
        let before = &lines[..boundary];
        let padded = before.last().is_some_and(|line| line.is_empty());
        let mut blocks = before.rsplit(|line| line.is_empty());
        let controls = if composer.is_none() {
            blocks.find(|block| !block.is_empty())
        } else {
            blocks.nth(usize::from(padded))
        }
        .unwrap_or_default();
        let last = controls.last().copied().unwrap_or_default();
        let choice = |line: &str| {
            selected_choice(line) || (!padded && numbered_choice(line, true).is_some())
        };
        let has_choice = controls.iter().any(|line| choice(line));
        (if padded {
            has_choice
        } else {
            choice(last) || modal_label(last, ModalRow::Anywhere)
        }) || controls.iter().any(|line| {
            let lower = line.to_ascii_lowercase();
            modal_legend(&lower)
                || lower.contains("select an option")
                || label_lower(&lower, ModalRow::Control { has_choice })
        })
    }
}

const CODEX_STARTUP_UPDATE_MODAL_MARKERS: &[&str] = &[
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

const BLOCKING_ACTION_HINTS: &[&str] = &[
    "Press a number to choose",
    "Press enter to confirm or esc to cancel",
];

pub(crate) fn pane_shows_codex_interactive_modal(pane: &str) -> bool {
    legacy_anywhere(pane.lines())
}

fn bottom<'a>(rows: impl DoubleEndedIterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    rows.rev().map(str::trim).filter(|line| !line.is_empty())
}

fn legacy_anywhere<'a>(rows: impl DoubleEndedIterator<Item = &'a str>) -> bool {
    bottom(rows)
        .take(SCAN_ROWS)
        .any(|line| modal_label(line, ModalRow::Anywhere))
}

#[cfg(test)]
pub(super) fn startup_update_marker_anywhere(pane: &str) -> bool {
    let lower = pane.to_ascii_lowercase();
    CODEX_STARTUP_UPDATE_MODAL_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

const DISMISSIBLE_ACTION_BANNER_HINT: &str =
    "Press a number to choose · esc to dismiss · type to continue";

const MODAL_FOOTERS: &[&str] = &[
    "q close",
    "esc browse prompts",
    "enter select · esc back",
    "enter submit · esc back",
];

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
    startup_menu(&lines)
}

fn startup_menu(lines: &[&str]) -> Option<(&'static str, &'static str)> {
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
    } else if title(CODEX_STARTUP_UPDATE_MODAL_MARKERS[0])
        && choice(CODEX_STARTUP_UPDATE_MODAL_MARKERS[1])
        && (choice(CODEX_STARTUP_UPDATE_MODAL_MARKERS[2]) || choice("skip for now"))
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

const CONTINUE_HINT: &str = "press enter to continue";

fn modal_legend(lower: &str) -> bool {
    [
        "enter to confirm",
        "esc to cancel",
        CONTINUE_HINT,
        "enter continue",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

fn selected_choice(line: &str) -> bool {
    line.strip_prefix('›')
        .is_some_and(|entry| numbered_choice(entry.trim_start(), true).is_some())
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
    let (marker, text) = line.split_once(' ')?;
    let number = if allow_parenthesis {
        marker.strip_suffix(['.', ')'])
    } else {
        marker.strip_suffix('.')
    }?;
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(text)
}

#[cfg(test)]
#[path = "modal_tests.rs"]
mod tests;
