//! Native coordinates preserve the proven source and the store's cursor identity.

use super::ExecutionProofRef;
use crate::services::codex_tui::rollout_index::strict_parent_session;
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::{SourceCapture, same_file};
use crate::services::tui_o::store::spool::Cursor;

#[derive(Clone, Debug)]
pub(crate) struct NativeSubmitFloor {
    execution: ExecutionProofRef,
    canonical_source: SourceId,
    through: u64,
    prefix_hash: String,
}

impl NativeSubmitFloor {
    /// Only a read of the proven native source creates this coordinate; rows cannot retag it.
    pub(crate) fn capture_before_submit(
        execution: &ExecutionProofRef,
        cursor: &Cursor,
    ) -> Result<Self, &'static str> {
        if execution.owner_runtime_root.trim().is_empty()
            || execution.tmux_session.trim().is_empty()
            || execution.execution_nonce.trim().is_empty()
            || execution.proof_seq == 0
            || !same_file(&execution.source, &cursor.source)
        {
            return Err("native_floor_execution_mismatch");
        }
        verify_checkpoint(&cursor.source, cursor.captured_through, &cursor.prefix_hash)?;
        strict_parent_session(&cursor.source.path, &cursor.source.session_id)
            .map_err(|_| "native_identity_session_mismatch")?;
        let mut capture = SourceCapture::reopen_native(&cursor.source)
            .map_err(|_| "native_floor_source_unavailable")?;
        let through = capture
            .file_len()
            .map_err(|_| "native_floor_source_unavailable")?;
        capture.scan_verified_prefix(
            through,
            drop,
            [
                "native_floor_prefix_changed",
                "native_floor_source_unavailable",
                "incomplete_native_floor_record",
            ],
        )?;
        let prefix_hash = capture.prefix_hash();
        verify_checkpoint(&cursor.source, cursor.captured_through, &cursor.prefix_hash)?;
        verify_checkpoint(&cursor.source, through, &prefix_hash)?;
        Ok(Self {
            execution: execution.clone(),
            canonical_source: cursor.source.clone(),
            through,
            prefix_hash,
        })
    }

    #[cfg(test)]
    pub(crate) fn verify_for(&self, execution: &ExecutionProofRef) -> Result<u64, &'static str> {
        if self.execution != *execution {
            return Err("native_floor_execution_mismatch");
        }
        verify_checkpoint(&self.canonical_source, self.through, &self.prefix_hash)?;
        Ok(self.through)
    }

    #[cfg(test)]
    pub(crate) fn canonical_source(&self) -> &SourceId {
        &self.canonical_source
    }

    pub(crate) fn checkpoint(&self) -> (&SourceId, u64, &str) {
        (&self.canonical_source, self.through, &self.prefix_hash)
    }
}

fn verify_checkpoint(
    source: &SourceId,
    through: u64,
    prefix_hash: &str,
) -> Result<(), &'static str> {
    let mut capture = SourceCapture::reopen(source.clone(), through, prefix_hash)
        .map_err(|_| "native_floor_prefix_changed")?;
    capture.check_prefix(
        "native_floor_source_unavailable",
        "native_floor_prefix_changed",
    )
}
