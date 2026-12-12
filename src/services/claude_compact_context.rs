//! Claude's explicit launch window and the conservative AgentDesk TUI trigger bound.

use std::collections::HashSet;
use std::process::Command;
use std::sync::{LazyLock, Mutex};

pub(crate) const DEFAULT_CONTEXT_COMPACT_LOWER_BOUND_TOKENS: u64 = 300_000;
const COMPACT_SAFETY_RESERVE_TOKENS: u64 = 64_000;
const CLAUDE_AUTO_COMPACT_MIN_TOKENS: u64 = 100_000;
pub(crate) const CLAUDE_AUTO_COMPACT_MAX_TOKENS: u64 = 1_000_000;
pub(crate) const CLAUDE_AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// Managed TUI launches, cleared with their runtime binding.
static LAUNCH_PROVENANCE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

mod threshold {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CompactThreshold {
        pub actual_window_tokens: u64,
        pub effective_tokens: u64,
        pub rearm_floor_tokens: u64,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use threshold::CompactThreshold;
#[cfg(any(test, feature = "test-support"))]
pub use threshold::CompactThreshold;

pub(crate) fn register_launch_provenance(tmux_session_name: &str) {
    let name = tmux_session_name.trim();
    if !name.is_empty() {
        LAUNCH_PROVENANCE
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(name.to_owned());
    }
}

pub(crate) fn clear_launch_provenance_for_tmux(tmux_session_name: &str) {
    LAUNCH_PROVENANCE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(tmux_session_name.trim());
}

/// Resolve the trigger window for a live interactive TUI turn.
///
/// A TUI pane can change model mid-session (`/model`), so its *current* model
/// is never authoritative evidence for an exact window: a completion may have
/// canonicalized away an explicit `[1m]` selector, and compacting a 1M session
/// against a 200K threshold would fire far too early. Known launch provenance
/// plus a non-empty model therefore permits only the conservative
/// maximum-window trigger bound. `None` remains reserved for panes without
/// managed launch provenance or usable model evidence.
pub fn context_window_for_turn(
    tmux_session_name: &str,
    current_model: Option<&str>,
) -> Option<u64> {
    has_launch_provenance(tmux_session_name).then_some(())?;
    current_model.filter(|model| !model.trim().is_empty())?;
    Some(CLAUDE_AUTO_COMPACT_MAX_TOKENS)
}

/// Calculate AgentDesk's authoritative absolute trigger. The multiplication is
/// deliberately widened: a malformed large context window or percentage must
/// still clamp safely rather than overflowing before the safety ceiling applies.
pub(crate) fn compact_threshold(
    actual_window_tokens: u64,
    compact_percent: u64,
    lower_bound_tokens: u64,
) -> Option<CompactThreshold> {
    // Zero is the explicit per-provider disable setting. Check it before the
    // lower-bound max so a configured floor cannot accidentally re-enable
    // automatic compaction.
    if compact_percent == 0 {
        return None;
    }
    let ceiling = actual_window_tokens.saturating_sub(COMPACT_SAFETY_RESERVE_TOKENS);
    if ceiling == 0 {
        return None;
    }
    let ratio_tokens = ((u128::from(actual_window_tokens) * u128::from(compact_percent)) / 100)
        .min(u128::from(u64::MAX)) as u64;
    let effective_tokens = ratio_tokens.max(lower_bound_tokens).min(ceiling);
    if effective_tokens == 0 {
        return None;
    }
    let five_percent_tokens =
        ((u128::from(actual_window_tokens) * 5) / 100).min(u128::from(u64::MAX)) as u64;
    Some(CompactThreshold {
        actual_window_tokens,
        effective_tokens,
        rearm_floor_tokens: effective_tokens.saturating_sub(five_percent_tokens),
    })
}

/// Resolve the operator's absolute window, leaving an unset value to Claude Code.
pub(crate) fn configured_launch_auto_compact_window() -> Option<u64> {
    let configured = crate::config::runtime_config()
        .runtime
        .context_compact_window_claude;
    configured.map(|window| {
        window.clamp(
            CLAUDE_AUTO_COMPACT_MIN_TOKENS,
            CLAUDE_AUTO_COMPACT_MAX_TOKENS,
        )
    })
}

/// Render an isolation fence for shell-based launches. An inherited absolute
/// Claude window is never valid unless this launch resolved a fresh value.
pub(crate) fn append_auto_compact_window_shell_env(output: &mut String, window: Option<u64>) {
    output.push_str("unset ");
    output.push_str(CLAUDE_AUTO_COMPACT_WINDOW_ENV);
    output.push('\n');
    if let Some(window) = window {
        output.push_str("export ");
        output.push_str(CLAUDE_AUTO_COMPACT_WINDOW_ENV);
        output.push('=');
        output.push_str(&window.to_string());
        output.push('\n');
    }
}

/// Apply the same isolation fence to direct process launches.
pub(crate) fn apply_auto_compact_window_to_command(command: &mut Command, window: Option<u64>) {
    command.env_remove(CLAUDE_AUTO_COMPACT_WINDOW_ENV);
    if let Some(window) = window {
        command.env(CLAUDE_AUTO_COMPACT_WINDOW_ENV, window.to_string());
    }
}

fn has_launch_provenance(tmux_session_name: &str) -> bool {
    LAUNCH_PROVENANCE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(tmux_session_name.trim())
}

#[cfg(test)]
fn reset_for_test() {
    LAUNCH_PROVENANCE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

/// Launch-provenance fixtures are process-global. Keep every test that touches
/// that map behind this single guard under normal parallel test execution.
#[cfg(test)]
pub(crate) static STATE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn state_test_guard() -> std::sync::MutexGuard<'static, ()> {
    let guard = STATE_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    reset_for_test();
    guard
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_table_preserves_safety_ceiling_and_token_hysteresis() {
        let cases = [
            (100_000, 60, 300_000, 36_000),
            (200_000, 60, 300_000, 136_000),
            (372_000, 50, 300_000, 300_000),
            (1_000_000, 50, 300_000, 500_000),
            (200_000, 200, 1, 136_000),
        ];
        for (window, percent, lower, expected) in cases {
            let threshold = compact_threshold(window, percent, lower).unwrap();
            assert_eq!(threshold.effective_tokens, expected);
            assert_eq!(
                threshold.rearm_floor_tokens,
                expected.saturating_sub(window * 5 / 100)
            );
        }
    }

    /// Mutation guard: replacing the unproven trigger bound with any sampled
    /// smaller window breaks at least one comparison below. The maximum-window
    /// threshold must never be earlier than the threshold for a supported window.
    #[test]
    fn compact_threshold_is_monotonic_through_the_maximum_supported_window() {
        for percent in [1, 5, 25, 50, 60, 80, 100, 200] {
            for lower in [1, 100_000, 300_000, 900_000, u64::MAX] {
                let max = compact_threshold(CLAUDE_AUTO_COMPACT_MAX_TOKENS, percent, lower)
                    .expect("maximum-window threshold");
                for window in [64_001, 100_000, 128_000, 200_000, 372_000, 500_000, 999_999] {
                    let current = compact_threshold(window, percent, lower)
                        .expect("sampled supported-window threshold");
                    assert!(
                        current.effective_tokens <= max.effective_tokens,
                        "window={window}, percent={percent}, lower={lower}"
                    );
                }
            }
        }
    }

    #[test]
    fn zero_compact_percent_disables_before_the_lower_bound_can_reenable_it() {
        assert_eq!(compact_threshold(1_000_000, 0, 300_000), None);
        assert_eq!(compact_threshold(100_000, 0, u64::MAX), None);
    }

    #[test]
    fn live_scrub_tui_uses_launch_bound_fallback_only_with_a_model() {
        let _guard = state_test_guard();
        register_launch_provenance("tmux-native");
        assert_eq!(context_window_for_turn("tmux-native", None), None);
        assert_eq!(
            context_window_for_turn("tmux-native", Some("sonnet")),
            Some(CLAUDE_AUTO_COMPACT_MAX_TOKENS),
            "a canonicalized base selector must not be falsely proven as a 200K window"
        );
        assert_eq!(
            context_window_for_turn("tmux-native", Some("claude-sonnet-4-6")),
            Some(CLAUDE_AUTO_COMPACT_MAX_TOKENS),
            "launch provenance plus a model permits only the maximum-window trigger bound"
        );
    }

    #[test]
    fn active_launch_provenance_survives_pane_churn_until_binding_cleanup() {
        let _guard = state_test_guard();
        let name = "long-lived-claude";
        register_launch_provenance(name);
        for i in 0..513 {
            register_launch_provenance(&format!("other-claude-{i}"));
        }
        assert_eq!(
            context_window_for_turn(name, Some("sonnet")),
            Some(CLAUDE_AUTO_COMPACT_MAX_TOKENS)
        );
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(name);
        assert_eq!(context_window_for_turn(name, Some("sonnet")), None);
    }

    #[test]
    fn auto_compact_environment_helpers_always_scrub_before_optionally_exporting() {
        use std::ffi::OsStr;

        let mut disabled_shell = String::new();
        append_auto_compact_window_shell_env(&mut disabled_shell, None);
        assert_eq!(disabled_shell, "unset CLAUDE_CODE_AUTO_COMPACT_WINDOW\n");

        let mut enabled_shell = String::new();
        append_auto_compact_window_shell_env(&mut enabled_shell, Some(700_000));
        assert_eq!(
            enabled_shell,
            "unset CLAUDE_CODE_AUTO_COMPACT_WINDOW\nexport CLAUDE_CODE_AUTO_COMPACT_WINDOW=700000\n"
        );

        let mut disabled_command = Command::new("claude");
        disabled_command.env(CLAUDE_AUTO_COMPACT_WINDOW_ENV, "stale");
        apply_auto_compact_window_to_command(&mut disabled_command, None);
        assert!(disabled_command.get_envs().any(|(key, value)| {
            key == OsStr::new(CLAUDE_AUTO_COMPACT_WINDOW_ENV) && value.is_none()
        }));

        let mut enabled_command = Command::new("claude");
        enabled_command.env(CLAUDE_AUTO_COMPACT_WINDOW_ENV, "stale");
        apply_auto_compact_window_to_command(&mut enabled_command, Some(700_000));
        assert!(enabled_command.get_envs().any(|(key, value)| {
            key == OsStr::new(CLAUDE_AUTO_COMPACT_WINDOW_ENV) && value == Some(OsStr::new("700000"))
        }));
    }
}
