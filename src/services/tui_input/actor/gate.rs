//! Pane gate: the existing readiness predicates plus a raw modal veto, failing closed.

use crate::services::claude_tui::busy_inject::screen;
use crate::services::claude_tui::prompt_readiness::normalize_prompt_readiness_panel_in_capture;
use crate::services::codex_tui::input::composer_content as codex;
use crate::services::tmux_common::{
    tmux_capture_indicates_claude_tui_busy, tmux_capture_indicates_claude_tui_ready_for_input,
};
use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
use crate::services::tui_o::shadow::ShadowProvider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneVerdict {
    Ready,
    Modal,
    NotReady,
}

pub fn judge_pane(provider: ShadowProvider, capture: &str) -> PaneVerdict {
    match provider {
        ShadowProvider::Claude => judge_claude(capture),
        ShadowProvider::Codex => judge_codex(capture),
        ShadowProvider::Antigravity => PaneVerdict::NotReady,
    }
}

fn judge_claude(capture: &str) -> PaneVerdict {
    let plain = strip_ansi_escape_sequences(capture);
    let pane = normalize_prompt_readiness_panel_in_capture(&plain);
    // An MCP auth banner is chrome, not a modal; the same submit's receipt decides it.
    let adjacent = screen::submission(&pane);
    if adjacent.modal {
        return PaneVerdict::Modal;
    }
    let ready = tmux_capture_indicates_claude_tui_ready_for_input(&pane)
        && !tmux_capture_indicates_claude_tui_busy(&pane);
    if ready {
        PaneVerdict::Ready
    } else {
        PaneVerdict::NotReady
    }
}

fn judge_codex(capture: &str) -> PaneVerdict {
    let state = codex::submission(&strip_ansi_escape_sequences(capture));
    if state.modal {
        PaneVerdict::Modal
    } else if state.ready {
        PaneVerdict::Ready
    } else {
        PaneVerdict::NotReady
    }
}

// Clear a proven composer body while preserving its borders for footer evidence.
pub fn submission_busy(provider: ShadowProvider, plain: &str) -> bool {
    if provider == ShadowProvider::Codex {
        return codex::submission_busy_in_pane(plain);
    }
    let outside = screen::submission(plain).without_body();
    tmux_capture_indicates_claude_tui_busy(outside.as_deref().unwrap_or(plain))
}
