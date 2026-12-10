//! Generation staleness predicate shared by the bridge and tmux watcher
//! status-panel completion guards.

/// #3805 P2 generation guard (pure): is a status edit/completion tagged with
/// `this_turn_generation` superseded by a newer panel epoch on disk?
///
/// Ownership-scoped: only the panel THIS turn actually owns on disk
/// (`panel_owned_on_disk`) can supersede it, so an unrelated turn's epoch never
/// suppresses this completion. Inert on the default-OFF path where every
/// generation is `0` (`0 > 0 == false`) — the completion edit fires exactly as
/// today. The later re-anchor/recovery stages (PR-D/E) bump the epoch mid-turn
/// so a stale in-flight edit for the OLD generation is skipped here.
///
/// #3805 P2 (PR-C): visible to the whole `discord` module so the tmux WATCHER
/// completion guard reuses this exact predicate — the sink and watcher must
/// share ONE generation staleness rule (parity), not two divergent copies.
pub(in crate::services::discord) fn two_message_status_edit_generation_is_stale(
    this_turn_generation: u64,
    panel_owned_on_disk: bool,
    on_disk_generation: u64,
) -> bool {
    panel_owned_on_disk && on_disk_generation > this_turn_generation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_guard_is_ownership_scoped_and_off_inert() {
        // Default-OFF / single-turn PR-B: this-turn generation equals the on-disk
        // epoch, so nothing is stale (0 == 0 and 1 == 1).
        assert!(!two_message_status_edit_generation_is_stale(0, true, 0));
        assert!(!two_message_status_edit_generation_is_stale(1, true, 1));
        // A newer on-disk epoch for the SAME (owned) panel supersedes the stale
        // edit — the re-anchor guard PR-D/E rely on.
        assert!(two_message_status_edit_generation_is_stale(1, true, 2));
        // Not owned on disk → never suppress, even if the epoch is higher (an
        // unrelated turn's epoch must not gate this completion).
        assert!(!two_message_status_edit_generation_is_stale(1, false, 9));
    }
}
