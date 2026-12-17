//! Only one found sessions row with no hosted record and no non-tmux marker is legacy.

use crate::db::dispatched_sessions::hosted_execution::CleanupRow;
use crate::services::session_host::herdr_host::first_non_tmux_marker;

/// Legacy rows also require every locator's marker to be absent or tmux.
pub fn cleanup_row_deletable(row: &CleanupRow) -> bool {
    row.record_deletable() && (!row.is_legacy() || first_non_tmux_marker(row).is_none())
}
