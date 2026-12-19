//! The owner’s retry-wait state.
use super::RefusedMember;
pub use crate::domain::retry_wait::RetryCause;

/// One front's wait, kept across restarts; callbacks name it by front and `wait_seq` alone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetryWait {
    pub(crate) ticket: Option<String>,
    pub(crate) front: RefusedMember,
    pub(crate) wait_seq: u64,
    pub(crate) cause: RetryCause,
    pub(crate) due_at_ms: u64,
    /// The dues this front consumed for the same execution.
    pub(crate) attempts: u32,
    pub(crate) armed: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct HostRetryBudget {
    pub(crate) ticket: Option<String>,
    pub(crate) front: RefusedMember,
    pub(crate) issued: u32,
}

/// The current wait and the last wait number issued; a number is never issued twice.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Waits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<RetryWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) host_retries: Option<HostRetryBudget>,
    #[serde(default)]
    pub(crate) seq: u64,
}

impl Waits {
    pub(crate) fn is_unused(&self) -> bool {
        self.wait.is_none() && self.host_retries.is_none() && self.seq == 0
    }
}
