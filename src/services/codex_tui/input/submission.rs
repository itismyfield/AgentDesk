//! Complete current-composer evidence used by guarded prompt submission.

use super::*;

const MAX_UNFOLDED_SUBMISSION_CHARS: usize = 1000;
const SUBMISSION_RESERVED_ROWS: usize = 10;
const MAX_SUBMISSION_ROWS: usize = 40;

/// One bracketed paste avoids digit actions and preserves the plan's normalized payload bytes.
pub fn owned_prompt_plan(prompt: &str) -> Result<Vec<TuiInputAction>, String> {
    one_paste(plan_prompt_submit(prompt)?)
}

/// The owner's plan for an approved Decision opinion, from the planner that keeps its bytes.
pub fn owned_preserved_plan(
    frame: &crate::services::tui_input::human_frame::PreservedFrame,
) -> Result<Vec<TuiInputAction>, String> {
    one_paste(plan_preserved_submit(frame)?)
}

fn one_paste(plan: Vec<TuiInputAction>) -> Result<Vec<TuiInputAction>, String> {
    let text = plan
        .into_iter()
        .filter_map(|action| match action {
            TuiInputAction::Literal(text) | TuiInputAction::PasteBuffer(text) => Some(text),
            _ => None,
        })
        .collect::<String>();
    Ok(vec![
        TuiInputAction::PasteBuffer(text),
        TuiInputAction::Enter,
    ])
}

const DRAFT_NOTICE_KIND: &str = "codex.draft_preservation_unconfirmed";

pub fn draft_notice_event(channel: u64, original: Option<(u64, u64)>) -> Option<String> {
    let (primary, generation) = original?;
    Some(format!(
        "{DRAFT_NOTICE_KIND}:{channel}:{primary}:{generation}"
    ))
}

/// Without an owner identity there is no stable notice key; no draft text leaves this path.
pub fn notify_owned_draft(channel: u64) {
    let Some(event) = draft_notice_event(
        channel,
        crate::services::claude_tui::owner_input::original_identity(),
    ) else {
        return;
    };
    let Some(pool) = crate::db::cancel_tombstones::global_pool() else {
        return;
    };
    let result = crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |pool| async move { enqueue_draft_notice(&pool, channel, &event).await },
        |error| error,
    );
    if let Err(error) = result {
        tracing::warn!(channel, %error, "Codex draft notice enqueue failed after submission");
    }
}

pub async fn enqueue_draft_notice(
    pool: &sqlx::PgPool,
    channel: u64,
    event: &str,
) -> Result<i64, String> {
    use crate::services::message_outbox::{
        OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
    };
    use sha2::{Digest, Sha256};
    let key = format!("codex-draft:{:x}", Sha256::digest(event.as_bytes()));
    let text = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
        "Codex에 입력을 전달했습니다. 기존 초안의 보존 여부는 확인하지 못했습니다.",
    );
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &format!("channel:{channel}"),
            content: &text,
            bot: "codex",
            source: "lifecycle_notifier",
            reason_code: Some(DRAFT_NOTICE_KIND),
            session_key: Some(&key),
        },
    )
    .await
    .map_err(|error| error.to_string())
}

// Test seams for the draft-notice test mounted in the discord-layer test host.
#[cfg(any(test, feature = "test-support"))]
pub fn draft_notice_event_for_test(channel: u64, original: Option<(u64, u64)>) -> Option<String> {
    draft_notice_event(channel, original)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn enqueue_draft_notice_for_test(
    pool: &sqlx::PgPool,
    channel: u64,
    event: &str,
) -> Result<i64, String> {
    enqueue_draft_notice(pool, channel, event).await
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

pub(super) fn prompt_readiness_snapshot_with_pane(
    session_name: &str,
    bounded: bool,
) -> (PromptReadinessSnapshot, Option<String>) {
    // One ANSI revision preserves the dim suggestion signal and its plain-text classification.
    let (pane_with_escapes, tmux_pane_alive) = if bounded {
        host_input::observe_prompt_submission(session_name, PROMPT_READY_CAPTURE_SCROLLBACK)
    } else {
        host_input::observe_legacy(session_name, PROMPT_READY_CAPTURE_SCROLLBACK)
    };
    let (composer_marker_detected, prompt_draft_detected, pane_tail) = pane_with_escapes
        .as_deref()
        .map(prompt_readiness_from_ansi_pane)
        .unwrap_or_else(|| (false, false, "<capture unavailable>".to_string()));
    (
        PromptReadinessSnapshot {
            composer_marker_detected,
            prompt_draft_detected,
            tmux_pane_alive,
            capture_available: pane_with_escapes.is_some(),
            pane_tail,
        },
        pane_with_escapes,
    )
}

/// Preflight alone uses submission semantics; post-Enter observations retain legacy evidence.
pub(super) fn submission_snapshot_with_pane(
    session_name: &str,
) -> (PromptReadinessSnapshot, Option<String>) {
    let (mut snapshot, pane) = prompt_readiness_snapshot_with_pane(session_name, true);
    if let Some(raw) = pane.as_deref() {
        let (marker, draft, tail) = submission_readiness_from_ansi_pane(raw);
        snapshot.composer_marker_detected = marker;
        snapshot.prompt_draft_detected = draft;
        snapshot.pane_tail = tail;
    }
    (snapshot, pane)
}

/// The whole visible composer body; a partial row or unknown layout proves no ownership.
pub fn submission_draft_in_pane(pane: &str) -> Option<String> {
    submission_draft_with_start_in_pane(pane).map(|(_, body)| body)
}

fn submission_draft_with_start_in_pane(pane: &str) -> Option<(usize, String)> {
    super::composer_status::composer_draft_with_start_in_pane(pane)
}

/// Submission requires a complete empty body or one raw dim compact suggestion row.
pub fn submission_readiness_from_ansi_pane(pane_with_escapes: &str) -> (bool, bool, String) {
    let plain = strip_ansi_escape_sequences(pane_with_escapes);
    let draft = submission_draft_with_start_in_pane(pane_with_escapes).map(|(_, body)| body);
    let dim_hint = draft
        .as_deref()
        .is_some_and(|body| !body.is_empty() && !body.contains('\n'))
        && submission_composer_start_in_pane(pane_with_escapes)
            .and_then(|at| pane_with_escapes.lines().nth(at))
            .is_some_and(submission_compact_body_is_fully_dim);
    let empty = draft.as_deref().is_some_and(str::is_empty) || dim_hint;
    (
        empty && !submission_modal_in_pane(&plain) && !submission_busy_in_pane(&plain),
        draft.as_deref().is_some_and(|body| !body.is_empty()) && !dim_hint,
        prompt_ready_debug_tail(&plain),
    )
}

fn submission_compact_body_is_fully_dim(line: &str) -> bool {
    super::composer_status::compact_body_is_fully_dim(line)
}

// The same complete body proof supplies the current composer boundary.
fn submission_composer_start_in_pane(pane: &str) -> Option<usize> {
    submission_draft_with_start_in_pane(pane).map(|(at, _)| at)
}

// Only the contiguous control block directly above the composer can establish a modal.
fn submission_control_rows(pane: &str) -> Option<Vec<&str>> {
    let composer = submission_composer_start_in_pane(pane)?;
    let lines: Vec<&str> = pane.lines().collect();
    let start = lines[..composer]
        .iter()
        .rposition(|line| line.trim().is_empty())
        .map_or(0, |at| at + 1);
    Some(lines[start..composer].to_vec())
}

/// Modal controls are outside the complete current composer, not inside its prompt body.
pub fn submission_modal_in_pane(pane: &str) -> bool {
    let Some(controls) = submission_control_rows(pane) else {
        return pane_has_codex_interactive_modal_in_pane(pane)
            || pane
                .trim_end()
                .to_ascii_lowercase()
                .ends_with("press enter to continue");
    };
    let header = controls.iter().rev().find(|line| !line.trim().is_empty());
    let choice = |line: &str| {
        let line = line.trim().strip_prefix('›').unwrap_or(line.trim()).trim();
        line.split_once(". ")
            .or_else(|| line.split_once(") "))
            .is_some_and(|(number, _)| {
                !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit())
            })
    };
    let has_choice = controls.iter().any(|line| choice(line));
    header.is_some_and(|line| choice(line) || pane_shows_codex_interactive_modal(line))
        || controls.iter().any(|line| {
            let lower = line.trim().to_ascii_lowercase();
            [
                "enter to confirm",
                "esc to cancel",
                "press enter to continue",
                "select an option",
            ]
            .iter()
            .any(|legend| lower.contains(legend))
                || CODEX_INTERACTIVE_MODAL_MARKERS.iter().any(|marker| {
                    lower.strip_prefix(marker).is_some_and(|suffix| {
                        has_choice
                            || suffix.is_empty()
                            || suffix.starts_with('?')
                            || suffix.starts_with('!')
                    })
                })
        })
}

/// Only active-turn control rows outside the current composer veto a guarded submission.
pub fn submission_busy_in_pane(pane: &str) -> bool {
    let Some(composer) = submission_composer_start_in_pane(pane) else {
        return false;
    };
    pane_has_codex_active_turn_in_pane(&pane.lines().take(composer).collect::<Vec<_>>().join("\n"))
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
