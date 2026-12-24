use std::path::Path;

use super::TuiInputAction;
use crate::services::claude_tui::host_input::{CurrentPane, InputRun, Protocol, writer};
use crate::services::claude_tui::input::compact::Outcome;
use crate::services::codex_tui::busy_inject::{NativeEnd, read_native_end};
use crate::services::codex_tui::signal::CodexPane;
use crate::services::session_host::{AuthorizedHostTarget, HerdrTarget};
use crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session;

const COMMAND: &str = "/compact";
const UNREADY: &str = "현재 Codex에 /compact를 전달할 수 없습니다";
const CHANGED: &str = "채널의 현재 Codex 실행을 확인하지 못했습니다";
const PARTIAL: &str = "Codex /compact 입력 상태를 확인하지 못해 추가 입력을 중단했습니다";

pub fn send(pane: &HerdrTarget, logical: &str, current: &dyn Fn() -> bool) -> Outcome {
    if !current() {
        return Outcome::Refused(CHANGED.into());
    }
    super::try_with_composer_mutation_lock(logical, || {
        if !between_turns(pane, logical) {
            return Outcome::Refused(UNREADY.into());
        }
        let run = writer(
            pane.pane_id(),
            &CurrentPane { pane, current },
            AuthorizedHostTarget::herdr(pane),
            None,
            Protocol::Codex,
        )
        .run(
            &[
                TuiInputAction::PasteBuffer(COMMAND.into()),
                TuiInputAction::Enter,
            ],
            |_, _, _| Ok(()),
        );
        match run.run {
            InputRun::Applied => Outcome::Sent,
            run if run.unsent() => Outcome::Refused(CHANGED.into()),
            _ => Outcome::Indeterminate(PARTIAL.into()),
        }
    })
    .unwrap_or_else(|| Outcome::Refused(UNREADY.into()))
}

fn between_turns(pane: &HerdrTarget, logical: &str) -> bool {
    runtime_binding_for_tmux_session(logical).is_some_and(|source| {
        let rollout = Path::new(&source.output_path);
        pane.admit(rollout).is_ok() && read_native_end(rollout) != NativeEnd::Open
    })
}
