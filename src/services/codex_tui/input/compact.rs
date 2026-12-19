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
            .is_some_and(|screen| controls_clear(&screen, entered))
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

fn controls_clear(screen: &str, entered: bool) -> bool {
    let plain = strip_ansi_escape_sequences(screen);
    let overlay = if entered {
        composer_status::non_completion_overlay(&plain)
    } else {
        composer_status::owned_overlay(&plain)
    };
    !overlay
        && !crate::services::codex_tui::busy_inject::screen::read(screen).queued
        && !composer_status::pane_has_interactive_modal(&plain)
        && !composer_content::submission_modal_in_pane(&plain)
        && !composer_status::pane_has_dismissible_action_banner(&plain)
}
