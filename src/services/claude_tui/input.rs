use std::time::Duration;

#[cfg(unix)]
pub mod compact;
mod preparation_hold;
#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "input/isolated_fixture_tests.rs"]
pub mod test_support;
mod user_receipt;
#[cfg(unix)]
pub use preparation_hold::EffectPhase;
pub use preparation_hold::PreparationHold;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use user_receipt::native_read_byte_total;
pub use user_receipt::revalidate_native_pin;
pub use user_receipt::{ReceiptSourceIdentity, UserReceipt};

pub(crate) use crate::services::tui_input::prompt_plan::validate_prompt_text;
pub use crate::services::tui_input::prompt_plan::{
    PromptReadinessSnapshot, TuiInputAction, plan_prompt_submit,
};

pub(crate) const PASTE_STEP: &str = "paste-buffer";

pub(super) const POST_LITERAL_SETTLE: Duration = Duration::from_millis(200);
pub(super) const POST_PASTE_BUFFER_SETTLE: Duration = Duration::from_millis(200);

const PROMPT_READY_DEBUG_TAIL_LINES: usize =
    crate::services::tmux_common::CLAUDE_TUI_READINESS_SCAN_LINES;
pub const FRESH_PROMPT_READY_TIMEOUT: Duration = Duration::from_secs(120);
pub use crate::services::tui_input::prompt_plan::FOLLOWUP_PROMPT_READY_TIMEOUT;
const PROMPT_READY_TIMEOUT_ERROR_PREFIX: &str = "timeout waiting for claude tui";
pub const PROMPT_READY_CANCELLED_ERROR: &str =
    super::host_input::LegacyInput::Claude.cancelled();
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptReadinessKind {
    FreshTurn,
    Followup,
    ProvenWarmFollowup,
    LocalControl,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The follow-up readiness timeout this test thread uses instead of the configured one.
    pub static FOLLOWUP_TIMEOUT_FOR_TESTS: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
    /// The fresh readiness timeout this test thread uses instead of the 120s default.
    pub static FRESH_TIMEOUT_FOR_TESTS: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// Resolve the Follow-up readiness budget from the live config snapshot,
/// falling back to the compiled-in 45s default. `config_live_reload::current()`
/// returns `None` before boot install and in unit tests, so the const stays the
/// safe fallback. A configured `0` is treated as unset to avoid an
/// immediate-timeout footgun. See `RuntimeSettingsConfig::followup_prompt_ready_timeout_secs`.
fn followup_prompt_ready_timeout() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(timeout) = FOLLOWUP_TIMEOUT_FOR_TESTS.with(std::cell::Cell::get) {
        return timeout;
    }
    crate::config_live_reload::followup_prompt_ready_timeout(FOLLOWUP_PROMPT_READY_TIMEOUT)
}
fn fresh_prompt_ready_timeout() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(timeout) = FRESH_TIMEOUT_FOR_TESTS.with(std::cell::Cell::get) {
        return timeout;
    }
    FRESH_PROMPT_READY_TIMEOUT
}

impl PromptReadinessKind {
    fn is_followup(self) -> bool {
        matches!(self, Self::ProvenWarmFollowup | Self::Followup)
    }

    fn timeout(self) -> Duration {
        match self {
            Self::FreshTurn => fresh_prompt_ready_timeout(),
            Self::Followup | Self::ProvenWarmFollowup | Self::LocalControl => {
                followup_prompt_ready_timeout()
            }
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::FreshTurn => "fresh",
            Self::Followup | Self::ProvenWarmFollowup | Self::LocalControl => "follow-up",
        }
    }
}

pub fn is_prompt_ready_timeout_error(error: &str) -> bool {
    error.starts_with(PROMPT_READY_TIMEOUT_ERROR_PREFIX)
}

pub fn is_prompt_ready_cancelled_error(error: &str) -> bool {
    error == PROMPT_READY_CANCELLED_ERROR
}

pub fn prompt_readiness_snapshot_from_capture(
    pane: Option<&str>,
    tmux_pane_alive: bool,
) -> PromptReadinessSnapshot {
    PromptReadinessSnapshot::from_capture(pane, tmux_pane_alive, |pane| {
        let pane = super::prompt_readiness::normalize_prompt_readiness_panel_in_capture(pane);
        (
            crate::services::tmux_common::tmux_capture_indicates_claude_tui_ready_for_input(&pane),
            crate::services::tui_input::prompt_plan::debug_tail(
                &pane,
                PROMPT_READY_DEBUG_TAIL_LINES,
            ),
        )
    })
}

pub(super) fn literal_action_needs_post_settle(
    current: &TuiInputAction,
    next: Option<&TuiInputAction>,
) -> bool {
    matches!(
        (current, next),
        (TuiInputAction::Literal(_), Some(TuiInputAction::Enter))
    )
}

pub(super) fn prompt_marker_confirms_prompt_ready(
    _readiness: PromptReadinessKind,
    snapshot: &PromptReadinessSnapshot,
) -> bool {
    snapshot.prompt_marker_detected
        && (!snapshot.capture_available
            || !crate::services::tmux_common::tmux_capture_indicates_claude_tui_busy(
                &snapshot.pane_tail,
            ))
}

/// A live, captured pane whose marker passes the follow-up send's draft and busy vetoes.
pub fn final_prompt_ready(snapshot: &PromptReadinessSnapshot) -> bool {
    snapshot.live_capture()
        && prompt_marker_confirms_prompt_ready(PromptReadinessKind::Followup, snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_literal_settles_before_enter() {
        // #3880 (A1): a single-line prompt plans as Literal…(Enter). The final
        // Literal must carry POST_LITERAL_SETTLE before the Enter so the submit
        // does not race a re-mounting `/clear` composer. Assert the settle wiring
        // and that the plan still terminates in Enter.
        let actions = plan_prompt_submit("abc").unwrap();
        assert_eq!(actions.last(), Some(&TuiInputAction::Enter));
        assert!(literal_action_needs_post_settle(
            &actions[actions.len() - 2],
            actions.last(),
        ));
        assert!(POST_LITERAL_SETTLE > Duration::ZERO);
    }

    #[test]
    fn empty_prompt_is_rejected() {
        let error = plan_prompt_submit("").unwrap_err();

        assert_eq!(error, "prompt must contain non-whitespace text");
    }

    #[test]
    fn prompt_marker_confirms_readiness_with_text() {
        for (pane, alive, live, tail) in [
            (None, true, false, "<capture unavailable>"),
            (Some(""), true, true, ""),
            (Some(""), false, false, ""),
        ] {
            let snapshot = prompt_readiness_snapshot_from_capture(pane, alive);
            assert_eq!(snapshot.capture_available, pane.is_some());
            assert_eq!(snapshot.live_capture(), live);
            assert!(!snapshot.live_marker());
            assert_eq!(snapshot.pane_tail, tail);
        }
        let snapshot = PromptReadinessSnapshot {
            prompt_marker_detected: true,
            tmux_pane_alive: true,
            capture_available: true,
            pane_tail: "\u{276f} stale draft".to_string(),
        };

        assert!(prompt_marker_confirms_prompt_ready(
            PromptReadinessKind::Followup,
            &snapshot,
        ));
    }

    // An MCP auth banner above an empty composer, at full or wrapped narrow width, no longer
    // holds the first key; the same submit's receipt window settles a dropped prompt unconfirmed.
    #[test]
    fn mcp_banner_does_not_block_prompt_submission() {
        use crate::services::tui_input::actor::gate::{PaneVerdict, judge_pane};
        use crate::services::tui_o::shadow::ShadowProvider;
        let rule = "─".repeat(52);
        let wide = format!(
            "╭─── Claude Code v2.1.195 ───╮\n╰────────────────────────────\n\n \
             ⚠ 1 MCP server needs authentication · run /mcp\n\n{rule}\n❯\u{a0}\n{rule}\n  \
             🤖 Opus(H) │ 0% │ MCP: 2 │ ⏵⏵ bypass permissions on"
        );
        let narrow_rule = "─".repeat(30);
        let narrow = format!(
            " ⚠ 1 MCP server needs\n authentication · run /mcp\n\n{narrow_rule}\n❯\u{a0}\n\
             {narrow_rule}\n  🤖 Opus(H) │ 0% │ MCP: 2\n  ⏵⏵ bypass permissions on\n  \
             (shift+tab to cycle)"
        );
        for (width, pane) in [("wide", &wide), ("narrow", &narrow)] {
            let snapshot = prompt_readiness_snapshot_from_capture(Some(pane), true);
            for readiness in [
                PromptReadinessKind::FreshTurn,
                PromptReadinessKind::Followup,
                PromptReadinessKind::ProvenWarmFollowup,
            ] {
                assert!(
                    prompt_marker_confirms_prompt_ready(readiness, &snapshot),
                    "{width} banner must not hold {readiness:?}: {snapshot:?}"
                );
            }
            assert_eq!(
                judge_pane(ShadowProvider::Claude, pane),
                PaneVerdict::Ready,
                "{width} banner is chrome, not a modal"
            );
        }
        use crate::services::claude_tui::busy_inject::{ReceiptError, await_receipt, frame};
        let _runtime = crate::config::TestRuntimeRootGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let nonce = "a8081b01";
        let text = frame("discord", "8081", "ann", nonce, "question");
        let session = format!("mcp-banner-{}", uuid::Uuid::new_v4());
        crate::services::tui_input::human_frame::history::register(
            ("claude", &session, nonce, "8081"),
            &transcript,
            0,
            &text,
        )
        .unwrap();
        let window = || std::time::Instant::now() + Duration::from_millis(50);
        let poll = Duration::from_millis(10);
        assert_eq!(
            await_receipt((&transcript, 0, nonce, &text), window(), poll),
            Err(ReceiptError::NotObserved)
        );
        let record = serde_json::json!({"type": "user", "message": {"content": text}});
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{record}\n").as_bytes()).unwrap();
        let settled = std::time::Instant::now() + crate::test_support::wait::WAIT_CAP;
        assert_eq!(
            await_receipt((&transcript, 0, nonce, &text), settled, poll),
            Ok(())
        );
    }

    #[test]
    fn suffix_free_spinner_at_depth_31_vetoes_prompt_readiness_4888() {
        let mut lines = vec![
            "✳ Compacting conversation…".to_string(),
            "────────────────────────────────────────────────────".to_string(),
            "❯".to_string(),
        ];
        lines.extend((0..29).map(|index| {
            format!(
                "  footer/status row {index:02} {}",
                "wide-pane-padding".repeat(9)
            )
        }));
        let pane = lines.join("\n");
        let snapshot = prompt_readiness_snapshot_from_capture(Some(&pane), true);

        assert!(
            pane.len() > 4096,
            "fixture must exceed the removed byte suffix so restoring it loses the spinner"
        );
        assert_eq!(
            pane.lines()
                .rev()
                .position(|line| line.starts_with('✳'))
                .expect("spinner depth"),
            31,
            "fixture must place the suffix-free spinner beyond the former 24-line tail"
        );
        assert!(snapshot.prompt_marker_detected);
        assert!(snapshot.pane_tail.contains("✳ Compacting conversation…"));
        assert!(!prompt_marker_confirms_prompt_ready(
            PromptReadinessKind::Followup,
            &snapshot,
        ));
    }

    #[test]
    fn prompt_rejects_terminal_control_characters() {
        for prompt in [
            "hello\u{1b}[201~", // ESC bracketed-paste end marker
            "ring\u{07}bell",
            "form\u{0c}feed",
            "hello\u{1b}stop",
            "hello\u{7f}",
            "hello\u{85}",
        ] {
            let error = plan_prompt_submit(prompt).unwrap_err();

            assert_eq!(
                error,
                "prompt contains unsupported terminal control characters"
            );
        }
    }

    // U-2+ Emoji + Korean (multi-byte UTF-8) without a newline must stay in
    // the Literal path and not be UTF-8-split. A single chunk is expected
    // because the input fits inside DEFAULT_LITERAL_CHUNK_CHARS.
    #[test]
    fn prompt_submit_preserves_emoji_and_korean_in_literal_chunk() {
        let prompt = "안녕👋 코드 분석";

        let actions = plan_prompt_submit(prompt).unwrap();

        assert_eq!(
            actions,
            vec![
                TuiInputAction::Literal(prompt.to_string()),
                TuiInputAction::Enter,
            ]
        );
    }
}
