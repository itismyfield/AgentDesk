//! Closed set of exclusion reasons whose text can be shared across ledger keys.

use std::borrow::Cow;

/// A tool call left to Legacy's live panel.
pub const TOOL_CALL_PANEL: &str = "tool_call_panel";
pub(crate) const TOOL_CALL_REPL: &str = "tool_call_repl";
pub const TOOL_CALL_CARD: &str = "tool_call_card";
pub(crate) const THINKING_OFF: &str = "thinking_off";
pub(crate) const STALE_BACKLOG: &str = "stale_backlog";
pub(crate) const OUTPUT_EXPIRED: &str = "output_expired";
pub(crate) const IMAGE_ATTEMPTED: &str = "image_attempted";

/// Raw tool output is internal, including a command's nonfatal failure.
pub const TOOL_RESULT_INTERNAL: &str = "tool_result_internal";

pub(crate) const INPUT_NOTICE_CLEAR: &str = "input_notice_clear";
pub(super) static INPUT_NOTICE_LEGACY_IMPORTED: &str = "input_notice_legacy_imported";
pub(crate) const INPUT_NOTICE_MIGRATION_FLOOR: &str = "input_notice_migration_floor";
pub(crate) static INPUT_NOTICE_SOURCE: &str = "input_notice_source";

static SHARED_REASONS: &[&str] = &[
    TOOL_CALL_PANEL,
    TOOL_CALL_CARD,
    TOOL_CALL_REPL,
    THINKING_OFF,
    STALE_BACKLOG,
    OUTPUT_EXPIRED,
    IMAGE_ATTEMPTED,
    TOOL_RESULT_INTERNAL,
    INPUT_NOTICE_CLEAR,
    INPUT_NOTICE_LEGACY_IMPORTED,
    INPUT_NOTICE_MIGRATION_FLOOR,
    INPUT_NOTICE_SOURCE,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExclusionReason(Cow<'static, str>);

impl ExclusionReason {
    pub(super) fn from_owned(reason: String) -> Self {
        match SHARED_REASONS
            .iter()
            .copied()
            .find(|&shared| shared == reason)
        {
            Some(shared) => Self::from_static(shared),
            None => Self(Cow::Owned(reason)),
        }
    }

    pub(super) fn from_static(reason: &'static str) -> Self {
        Self(Cow::Borrowed(reason))
    }

    pub(super) fn as_str(&self) -> &str {
        self.0.as_ref()
    }

    pub(super) fn owned_bytes(&self) -> usize {
        match &self.0 {
            Cow::Owned(reason) => reason.len(),
            Cow::Borrowed(_) => 0,
        }
    }
}
