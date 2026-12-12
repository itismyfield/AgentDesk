use super::*;

impl InflightTurnState {
    /// Adopt the current external lease as one unit, including legacy/unkeyed rows.
    pub fn restamp_external_turn_lease(
        &mut self,
        lease: &crate::services::tui_prompt_dedupe::ExternalInputRelayLease,
    ) {
        self.session_key = lease.session_key.clone();
        self.runtime_kind = lease.runtime_kind;
        self.external_turn_id = lease.turn_id.clone();
    }

    pub fn set_relay_owner_kind(&mut self, kind: RelayOwnerKind) {
        self.relay_owner_kind = kind;
        self.watcher_owns_live_relay = matches!(kind, RelayOwnerKind::Watcher);
    }

    pub fn set_restart_mode(&mut self, restart_mode: InflightRestartMode) {
        self.restart_mode = Some(restart_mode);
        self.restart_generation = Some(super::super::super::runtime_store::process_generation());
    }

    pub fn clear_restart_mode(&mut self) {
        self.restart_mode = None;
        self.restart_generation = None;
    }

    pub fn set_worktree_context(
        &mut self,
        worktree_path: Option<String>,
        worktree_branch: Option<String>,
        base_commit: Option<String>,
    ) {
        self.worktree_path = worktree_path;
        self.worktree_branch = worktree_branch;
        self.base_commit = base_commit;
    }

    /// FIX #6 (Codex P2): record the originating `Intervention`'s follow-up
    /// requeue context so a PRE-submit busy-timeout requeue
    /// (`mailbox_requeue_inflight_for_followup_retry`) can faithfully rebuild
    /// the retry Intervention (reply context / attachments)
    /// instead of dropping it. Called at the follow-up turn-start construction
    /// site; non-follow-up paths leave the defaults (empty/None), which is
    /// correct.
    pub fn set_followup_requeue_context(
        &mut self,
        reply_context: Option<String>,
        has_reply_boundary: bool,
        merge_consecutive: bool,
        pending_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
        // #4247 FIX 2: the genuine-human intake's preserve decision, carried
        // forward so a PRE-submit busy-timeout requeue can reconstruct a
        // correctly marked/unmarked `Intervention` (see field doc above).
        preserve_on_cancel: bool,
    ) {
        self.followup_reply_context = reply_context;
        self.followup_has_reply_boundary = has_reply_boundary;
        self.followup_merge_consecutive = merge_consecutive;
        self.followup_pending_uploads = pending_uploads;
        self.followup_preserve_on_cancel = preserve_on_cancel;
    }
}
