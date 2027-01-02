use super::RefusedMember;
pub use crate::domain::retry_wait::RetryCause;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct SetupNotice {
    pub original: u64,
    pub watching: u64,
    pub enqueued: bool,
    pub delivered: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetryWait {
    pub(crate) ticket: Option<String>,
    pub(crate) front: RefusedMember,
    pub(crate) wait_seq: u64,
    pub(crate) cause: RetryCause,
    pub(crate) due_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) project_notice_at_ms: Option<u64>,
    pub(crate) attempts: u32,
    pub(crate) armed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) waits_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) owed_notice: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct HostRetryBudget {
    pub(crate) ticket: Option<String>,
    pub(crate) front: RefusedMember,
    pub(crate) issued: u32,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Waits {
    #[serde(flatten)]
    pub(crate) front: FrontRetry,
    #[serde(default)]
    pub(crate) seq: u64,
}

pub(crate) use super::FrontRetry;
impl Waits {
    pub(crate) fn is_unused(&self) -> bool {
        self.front.wait.is_none() && self.front.host_retries.is_none() && self.seq == 0
    }
}
