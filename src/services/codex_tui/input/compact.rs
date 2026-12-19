use crate::services::claude_tui::host_input::{
    InputRun, PROMPT_INPUT_BEFORE_ENTER_SETTLE, Protocol, StopCause, execute,
};
use crate::services::claude_tui::input::compact::{CurrentPane, Outcome};
use crate::services::session_host::{AuthorizedHostTarget, HerdrTarget};

use super::composer_content::ComposerContent;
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
    let shown = crate::services::codex_tui::busy_inject::screen::read(screen);
    let Some(composer) = composer_content::compact_composer(screen, &plain) else {
        return false;
    };
    let rows: Vec<_> = plain.lines().map(str::trim_end).collect();
    let overlay = if entered {
        composer_status::non_completion_overlay(&plain)
    } else {
        composer_status::owned_overlay(&plain)
    };
    if overlay
        || shown.queued
        || shown.attachments
        || composer_content::pane_has_codex_active_turn_in_pane(&plain)
        || composer_status::pane_has_interactive_modal(&plain)
        || composer_status::guarded_modal(&plain, Some(composer.top))
        || composer_status::action_banner_above(&rows, composer.top)
        || attached_above(&rows[..composer.top])
    {
        return false;
    }
    if entered {
        composer.content == ComposerContent::Draft
            && rows[composer.prompt_at] == "› /compact"
            && selected_compact(&rows, composer.top)
    } else {
        composer.content == ComposerContent::Empty
    }
}

fn attached_above(rows: &[&str]) -> bool {
    rows.iter()
        .rev()
        .find(|row| !row.is_empty())
        .is_some_and(|row| row.trim_start().starts_with("[Image #"))
}

fn selected_compact(rows: &[&str], top: usize) -> bool {
    let end = if top > 0 && rows[top - 1].is_empty() {
        top - 1
    } else {
        top
    };
    let popup = &rows[..end];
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
