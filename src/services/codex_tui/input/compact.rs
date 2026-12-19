use crate::services::claude_tui::host_input::{
    InputRun, PROMPT_INPUT_BEFORE_ENTER_SETTLE, Protocol, StopCause, execute,
};
use crate::services::claude_tui::input::compact::{CurrentPane, Outcome};
use crate::services::session_host::{AuthorizedHostTarget, HerdrTarget};

use super::{TuiInputAction, composer_content, composer_status, strip_ansi_escape_sequences};

const COMMAND: &str = "/compact";
const UNREADY: &str = "현재 Codex 입력창이 비어 있고 안전한지 확인하지 못했습니다";
const CHANGED: &str = "채널의 현재 Codex 실행을 확인하지 못했습니다";
const PARTIAL: &str = "Codex /compact 입력 상태를 확인하지 못해 추가 입력을 중단했습니다";

pub fn send(pane: &HerdrTarget, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
    if !current() {
        return Outcome::Refused(CHANGED.into());
    }
    let shows = |entered| {
        pane.capture_ansi(-80)
            .is_some_and(|screen| composer_matches(&screen, entered))
    };
    super::try_with_composer_mutation_lock(logical, || {
        if !shows(false) {
            return Outcome::Refused(UNREADY.into());
        }
        let staged = |_: &TuiInputAction, next: Option<&TuiInputAction>, confirmed| {
            if next.is_none() {
                return Ok(());
            }
            std::thread::sleep(PROMPT_INPUT_BEFORE_ENTER_SETTLE);
            if shows(true) {
                Ok(())
            } else {
                Err(InputRun::Indeterminate {
                    confirmed,
                    cause: StopCause::Send(PARTIAL.into()),
                })
            }
        };
        let run = execute(
            pane.pane_id(),
            &CurrentPane { pane, current },
            AuthorizedHostTarget::herdr(pane),
            &[
                TuiInputAction::PasteBuffer(COMMAND.into()),
                TuiInputAction::Enter,
            ],
            None,
            Protocol::GuardedCodex,
            staged,
        );
        match run.run {
            InputRun::Applied => Outcome::Sent,
            run if run.unsent() => Outcome::Refused(CHANGED.into()),
            _ => Outcome::Indeterminate(PARTIAL.into()),
        }
    })
    .unwrap_or_else(|| Outcome::Refused(UNREADY.into()))
}

pub(super) fn composer_matches(screen: &str, entered: bool) -> bool {
    let plain = strip_ansi_escape_sequences(screen);
    let modal = if entered {
        composer_content::submission_modal_in_pane(&plain)
            || composer_status::non_completion_overlay(&plain)
    } else {
        composer_content::owned_modal(&plain)
    };
    if modal
        || composer_content::submission_busy_in_pane(&plain)
        || composer_content::pane_has_codex_active_turn_in_pane(&plain)
        || composer_status::pane_shows_codex_interactive_modal(&plain)
    {
        return false;
    }
    let shown = crate::services::codex_tui::busy_inject::screen::read(screen);
    if shown.queued || shown.attachments {
        return false;
    }
    let rows: Vec<_> = plain.lines().map(str::trim_end).collect();
    let Some((footer, status)) =
        composer_status::composer_footer(rows.iter().copied().enumerate().rev())
    else {
        return false;
    };
    let Some(draft) = rows[..footer].iter().rposition(|row| !row.is_empty()) else {
        return false;
    };
    if !rows[draft].starts_with('›') || footer - draft < 2 {
        return false;
    }
    let default_layout = default_footer(status, entered) && footer - draft <= 9;
    let recognized = composer_status::line_is_codex_fast_context_status(status)
        || composer_status::line_is_codex_compact_status_line(status);
    if !(default_layout || recognized)
        || composer_status::guarded_modal(&plain, Some(draft))
        || composer_content::pane_has_codex_active_turn_in_pane(&rows[..draft].join("\n"))
    {
        return false;
    }
    if entered {
        return rows[draft] == "› /compact"
            && screen
                .lines()
                .nth(draft)
                .is_some_and(|raw| !composer_status::compact_body_is_fully_dim(raw))
            && selected_compact(&rows, draft);
    }
    let empty = rows[draft] == "›"
        || (matches!(
            rows[draft],
            "› Ask Codex to do anything" | "› Use /skills to list available skills"
        ) && screen
            .lines()
            .nth(draft)
            .is_some_and(composer_status::compact_body_is_fully_dim));
    empty
        && (draft == 0 || rows[draft - 1].is_empty())
        && !attached_above(&rows[..draft])
        && (default_layout || composer_content::submission(screen, &plain).ready)
}

fn default_footer(status: &str, entered: bool) -> bool {
    let Some(prefix) = status.trim().strip_suffix("% context left") else {
        return false;
    };
    let percent = if entered {
        prefix
    } else {
        let Some(percent) = prefix.strip_prefix("? for shortcuts  ") else {
            return false;
        };
        percent.trim_start_matches(' ')
    };
    !percent.is_empty()
        && percent.bytes().all(|b| b.is_ascii_digit())
        && percent.parse::<u8>().is_ok_and(|value| value <= 100)
}

fn attached_above(rows: &[&str]) -> bool {
    rows.iter()
        .rev()
        .find(|row| !row.is_empty())
        .is_some_and(|row| row.trim_start().starts_with("[Image #"))
}

fn selected_compact(rows: &[&str], draft: usize) -> bool {
    if draft < 2 || !rows[draft - 1].is_empty() {
        return false;
    }
    let popup = &rows[..draft - 1];
    let start = popup
        .iter()
        .rposition(|line| line.is_empty())
        .map_or(0, |at| at + 1);
    let Some((selected, wrapped)) = popup[start..].split_first() else {
        return false;
    };
    let Some(description) = selected
        .strip_prefix("› /compact ")
        .filter(|line| !line.trim().is_empty())
    else {
        return false;
    };
    !attached_above(&popup[..start])
        && wrapped.iter().all(|line| line.starts_with("  "))
        && std::iter::once(description)
            .chain(wrapped.iter().copied())
            .flat_map(str::split_whitespace)
            .eq("summarize conversation to prevent hitting the context limit".split_whitespace())
}
