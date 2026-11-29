//! The delay notices of a person's original held before any key: not yet claimed or sent.
use super::*;

/// When each stage falls due after the episode's start.
pub(crate) const HOLD_NOTICE_MS: [u64; 2] = [30_000, 120_000];

/// One claimed notice request; its nonce is fixed by the original, its episode and the stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HoldNoticeRequest {
    pub(crate) member: RefusedMember,
    pub(crate) started_at_ms: u64,
    pub(crate) stage: u8,
    /// The message the first stage posted; a later stage edits it.
    pub(crate) edit: Option<u64>,
    /// The Discord message the notice replies to; `None` posts without a reference.
    pub(crate) reply_to: Option<u64>,
    pub(crate) cause: String,
}

impl HoldNoticeRequest {
    pub(crate) fn correlation_id(&self) -> String {
        format!("prekey-hold:{}", self.member.fingerprint)
    }

    pub(crate) fn semantic_id(&self) -> String {
        format!("{}:{}", self.started_at_ms, self.stage)
    }
}

impl Owner {
    /// No notice is due yet.
    pub(crate) fn hold_notice_due(&self) -> Option<u64> {
        None
    }

    /// No notice is claimed yet.
    pub(crate) fn claim_hold_notice(
        &mut self,
        _now: u64,
    ) -> Result<Option<HoldNoticeRequest>, String> {
        Ok(None)
    }

    /// No answer ends a stage yet.
    pub(crate) fn finish_hold_notice(
        &mut self,
        _request: &HoldNoticeRequest,
        _posted: Option<u64>,
    ) -> Result<bool, String> {
        Ok(false)
    }
}

impl SnapshotV2 {
    /// Notices are not pruned yet.
    pub(super) fn prune_hold_notices(&mut self) {}
}
