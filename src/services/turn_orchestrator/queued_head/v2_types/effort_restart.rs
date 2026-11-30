//! One restart's continuation identity survives admission retries and daemon generations.
use serde::{Deserialize, Serialize};

pub const SOURCE: &str = "agentdesk_effort_continue";
pub const PROMPT: &str =
    "effort 변경 처리를 위해 세션을 다시 시작했으니 중단된 작업을 이어서 진행하라";

#[derive(Clone, Deserialize)]
pub struct Request {
    pub(crate) operation: String,
    pub(crate) native_session: String,
    pub(crate) interrupted_episode: Option<String>,
    #[serde(default)]
    pub(crate) desired_revision: u64,
    #[serde(default)]
    pub(crate) ready: bool,
    #[serde(default)]
    pub(crate) cut: Option<Cut>,
}

/// The process a restart is about to end, so a restarted server can tell whether it did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cut {
    pub tmux: String,
    #[serde(default)]
    pub bind_nonce: Option<String>,
    /// The Herdr execution ended in place of a tmux pane; its retired row is the one the next
    /// launch resumes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub herdr: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EffortRestart<Original> {
    pub operation: String,
    pub native_session: String,
    pub interrupted_episode: Option<String>,
    pub desired_revision: u64,
    pub ready: bool,
    pub continuation: Option<Continuation<Original>>,
    /// Closed without its continuation: the user dropped it, the end failed, or its start failed
    /// before any key was sent. Kept so a late ready cannot reopen the same operation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<Cut>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Continuation<Original> {
    pub ticket: String,
    pub original: Original,
    #[serde(default)]
    pub(crate) submitted: bool,
}

impl<Original> EffortRestart<Original> {
    pub fn pending(&self) -> Option<&Continuation<Original>> {
        let open = !self.cancelled;
        self.continuation.as_ref().filter(|c| open && !c.submitted)
    }

    pub fn context(&self) -> serde_json::Value {
        serde_json::json!({"origin":"headless","source":SOURCE,"metadata":{
            "effort_restart":{"operation":self.operation,"native_session":self.native_session,
                "interrupted_episode":self.interrupted_episode}}})
    }
}
