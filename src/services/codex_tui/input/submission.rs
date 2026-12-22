//! Complete current-composer evidence used by guarded prompt submission.

use super::*;

const MAX_UNFOLDED_SUBMISSION_CHARS: usize = 1000;
const SUBMISSION_RESERVED_ROWS: usize = 10;
const MAX_SUBMISSION_ROWS: usize = 40;

pub fn owned_prompt_frame(prompt: &str) -> Result<String, String> {
    Ok(plan_prompt_submit(prompt)?
        .into_iter()
        .filter_map(|action| match action {
            TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => Some(text),
            TuiInputAction::Enter
            | TuiInputAction::Escape
            | TuiInputAction::CtrlU
            | TuiInputAction::Backspace(_)
            | TuiInputAction::Left
            | TuiInputAction::Right => None,
        })
        .collect())
}

pub fn owned_prompt_plan(prompt: &str) -> Result<Vec<TuiInputAction>, String> {
    Ok(vec![
        TuiInputAction::PasteBuffer(owned_prompt_frame(prompt)?),
        TuiInputAction::Enter,
    ])
}

/// A conservative screen budget; the core checks frame bytes before this payload callback.
pub fn prompt_submission_fits_pane(
    frame: &str,
    uses_paste: bool,
    size: Option<(usize, usize)>,
) -> bool {
    use unicode_width::UnicodeWidthStr;

    if frame.contains('\t')
        || (uses_paste && frame.chars().nth(MAX_UNFOLDED_SUBMISSION_CHARS).is_some())
    {
        return false;
    }
    let Some((width, height)) =
        size.filter(|(width, height)| *width > 4 && *height > SUBMISSION_RESERVED_ROWS)
    else {
        return false;
    };
    let usable = width - 4;
    let mut remaining = (height - SUBMISSION_RESERVED_ROWS).min(MAX_SUBMISSION_ROWS);
    // This read-only line view preserves the original transmitted frame.
    let lines = frame.replace("\r\n", "\n").replace('\r', "\n");
    for line in lines.split('\n') {
        let columns = line.width();
        let rows = if columns <= usable {
            1
        } else {
            2 * columns.div_ceil(usable) + 1
        };
        if rows > remaining {
            return false;
        }
        remaining -= rows;
    }
    true
}

pub(super) enum SnapshotKind {
    Readiness,
    Submission,
    AfterEnter,
}

fn read(raw: &str, judge: impl FnOnce(&Composer<'_>) -> bool) -> (bool, String) {
    let plain = strip_ansi_escape_sequences(raw);
    (
        judge(&Composer::parse(&plain)),
        prompt_ready_debug_tail(&plain),
    )
}

pub(crate) fn prompt_readiness_from_ansi_pane(pane: &str) -> (bool, String) {
    read(pane, |screen| screen.prompt_ready())
}

pub(super) fn snapshot_with_pane(
    session_name: &str,
    kind: SnapshotKind,
) -> (PromptReadinessSnapshot, Option<String>) {
    let observe = match kind {
        SnapshotKind::Readiness => host_input::observe_legacy,
        SnapshotKind::Submission | SnapshotKind::AfterEnter => {
            host_input::observe_prompt_submission
        }
    };
    let (raw, tmux_pane_alive) = observe(session_name, PROMPT_READY_CAPTURE_SCROLLBACK);
    let judge = match kind {
        SnapshotKind::Submission => submission_readiness_from_ansi_pane,
        SnapshotKind::Readiness | SnapshotKind::AfterEnter => prompt_readiness_from_ansi_pane,
    };
    let (composer_marker_detected, pane_tail) = raw
        .as_deref()
        .map(judge)
        .unwrap_or_else(|| (false, "<capture unavailable>".to_string()));
    (
        PromptReadinessSnapshot {
            composer_marker_detected,
            tmux_pane_alive,
            capture_available: raw.is_some(),
            pane_tail,
        },
        raw,
    )
}

pub fn submission_readiness_from_ansi_pane(pane: &str) -> (bool, String) {
    read(pane, |screen| screen.submission_state().ready)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::codex_tui::host_input::spy::{SpyGuard, SpyState};

    const COMPACT_READY: &str = "› \n\n  gpt-5.4 · Fast off · Context 100% left";

    fn compact_rows(rows: &[&str]) -> String {
        let (first, rest) = rows.split_first().expect("a composer has a first row");
        let mut pane = format!("› {first}");
        for row in rest {
            pane.push_str("\n  ");
            pane.push_str(row);
        }
        pane.push_str("\n\n  gpt-5.4 · Fast off · Context 100% left");
        pane
    }

    fn assert_one_enter_without_cleanup(calls: &[String]) {
        assert_eq!(calls.iter().filter(|call| *call == "keys:Enter").count(), 1);
        assert!(
            !calls.iter().any(|call| {
                (call.starts_with("keys:") && call != "keys:Enter")
                    || call.starts_with("kill")
                    || call.starts_with("retire")
            }),
            "successful submission sent cleanup keys: {calls:?}"
        );
    }

    #[test]
    fn idle_entry_withholds_enter_when_geometry_changes_after_payload() {
        for after_send in [None, Some(Some((46, 37))), Some(None)] {
            let spy = SpyGuard::install(SpyState {
                pane_size_after_send: after_send,
                captures: [
                    Some(COMPACT_READY.into()),
                    Some(compact_rows(&["echo"])),
                    Some(COMPACT_READY.into()),
                ]
                .into(),
                ..SpyState::default()
            });
            let outcome = submit_codex_followup_prompt("idle-resized-fixture", "echo", None);
            let calls = spy.calls();
            assert_eq!(
                calls.iter().filter(|call| *call == "literal:echo").count(),
                1,
                "{calls:?}"
            );
            if after_send.is_none() {
                assert!(
                    matches!(outcome, CodexFollowupPromptSubmitOutcome::Submitted),
                    "{outcome:?}"
                );
                assert_one_enter_without_cleanup(&calls);
                continue;
            }
            // A capture from a resized or vanished geometry cannot prove the measured draft.
            assert!(
                matches!(
                    &outcome,
                    CodexFollowupPromptSubmitOutcome::Refused {
                        run: crate::services::claude_tui::host_input::InputRun::Indeterminate {
                            confirmed: 1,
                            ..
                        }
                    }
                ),
                "{after_send:?}: {outcome:?}"
            );
            assert!(
                !calls.iter().any(|call| call.starts_with("keys:")
                    || call.starts_with("load:")
                    || call.starts_with("kill")
                    || call.starts_with("retire")),
                "{calls:?}"
            );
        }
    }
}
