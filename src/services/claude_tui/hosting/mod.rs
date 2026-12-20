mod followup_support;
mod warm_followup;

pub(crate) use followup_support::emit_claude_tui_zero_harvest;
pub use warm_followup::FollowupHost;
pub use warm_followup::{ClaudeTuiWarmFollowupOutcome, try_claude_tui_warm_followup};
#[cfg(unix)]
pub use warm_followup::{busy_owner_observer, owner_observer};
