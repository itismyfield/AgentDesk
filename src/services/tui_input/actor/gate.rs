//! Pane gate: the existing readiness predicates plus a raw modal veto, failing closed.

use crate::services::claude_tui::busy_inject::screen;
use crate::services::claude_tui::prompt_readiness::normalize_prompt_readiness_panel_in_capture;
use crate::services::claude_tui::{busy_inject, composer_lock::DraftSighting};
use crate::services::codex_tui::input::composer_content as codex;
use crate::services::tmux_common::{
    tmux_capture_indicates_claude_tui_busy, tmux_capture_indicates_claude_tui_exact_empty_composer,
    tmux_capture_indicates_claude_tui_prompt_draft,
    tmux_capture_indicates_claude_tui_ready_for_input,
};
use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
use crate::services::tui_o::shadow::ShadowProvider;

#[cfg(test)]
mod own_draft_tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneVerdict {
    Ready,
    Modal,
    /// Busy, a draft, or any screen not positively recognized as an empty composer.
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
    let field = if pane == plain {
        adjacent
    } else {
        screen::submission(&plain)
    };
    let measured =
        std::cell::LazyCell::new(|| busy_inject::draft_sighting(capture) == DraftSighting::Settled);
    let ready = !tmux_capture_indicates_claude_tui_prompt_draft(&pane)
        && (tmux_capture_indicates_claude_tui_exact_empty_composer(&pane) || *measured)
        && field.empty_when_present(|| *measured)
        && tmux_capture_indicates_claude_tui_ready_for_input(&pane)
        && !tmux_capture_indicates_claude_tui_busy(&pane);
    if ready {
        PaneVerdict::Ready
    } else {
        PaneVerdict::NotReady
    }
}

fn judge_codex(capture: &str) -> PaneVerdict {
    let state = codex::submission(capture, &strip_ansi_escape_sequences(capture));
    if state.modal {
        PaneVerdict::Modal
    } else if state.ready {
        PaneVerdict::Ready
    } else {
        PaneVerdict::NotReady
    }
}

// Only the bottom composer body can prove our paste; scrollback and chrome cannot.
pub(crate) fn own_draft(
    provider: ShadowProvider,
    capture: &str,
    frame: &str,
    pre_empty: bool,
) -> bool {
    if !pre_empty {
        return false;
    }
    let plain = strip_ansi_escape_sequences(capture);
    if provider == ShadowProvider::Codex {
        let state = codex::submission(capture, &plain);
        if state.ready || state.modal {
            return false;
        }
        let Some(draft) = state.body else {
            return false;
        };
        let folded = draft
            .strip_prefix("[Pasted Content ")
            .and_then(|count| count.strip_suffix(" chars]"))
            .is_some_and(|count| !count.is_empty() && count.chars().all(|c| c.is_ascii_digit()));
        return !folded
            && (draft == frame
                || draft.split_whitespace().collect::<String>()
                    == frame.split_whitespace().collect::<String>());
    }
    if busy_inject::composer_owner(capture) == busy_inject::ComposerOwner::Empty {
        return false;
    }
    let Some(rows) = screen::submission(&plain).rows() else {
        return false;
    };
    let body = rows.join("\n");
    if body == frame
        || body.split_whitespace().collect::<String>()
            == frame.split_whitespace().collect::<String>()
    {
        return true;
    }
    let Some(rest) = body.strip_prefix("[Pasted text #") else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let suffix = &rest[digits..];
    let newlines = frame.bytes().filter(|b| *b == b'\n').count();
    if newlines == 0 {
        return frame.chars().count() > 800 && suffix == "]";
    }
    suffix == format!(" +{newlines} lines]")
}

// Clear a proven composer body while preserving its borders for footer evidence.
pub fn submission_busy(provider: ShadowProvider, plain: &str) -> bool {
    if provider == ShadowProvider::Codex {
        return codex::submission_busy_in_pane(plain);
    }
    let outside = screen::submission(plain).without_body();
    tmux_capture_indicates_claude_tui_busy(outside.as_deref().unwrap_or(plain))
}
