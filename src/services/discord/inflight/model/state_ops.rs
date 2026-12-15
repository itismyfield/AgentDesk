use super::*;

impl InflightTurnState {
    pub(in crate::services::discord) fn is_current_generation(
        &self,
        current_generation: u64,
    ) -> bool {
        self.born_generation != 0 && self.born_generation == current_generation
    }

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
        if self.restart_attempt.is_some() {
            return;
        }
        self.restart_mode = Some(restart_mode);
        self.restart_generation = Some(super::super::super::runtime_store::process_generation());
    }

    pub fn clear_restart_mode(&mut self) {
        self.restart_mode = None;
        self.restart_generation = None;
        self.restart_attempt = None;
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

    pub fn set_followup_requeue_context(
        &mut self,
        reply_context: Option<String>,
        has_reply_boundary: bool,
        merge_consecutive: bool,
        pending_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
        preserve_on_cancel: bool,
    ) {
        self.followup_reply_context = reply_context;
        self.followup_has_reply_boundary = has_reply_boundary;
        self.followup_merge_consecutive = merge_consecutive;
        self.followup_pending_uploads = pending_uploads;
        self.followup_preserve_on_cancel = preserve_on_cancel;
    }
}
