use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

use crate::domain::host_observation::hosts_sessions;

mod extra;
mod key;
pub use extra::Extra;
pub use key::{Expected, Key};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptRange {
    pub start: u64,
    pub end: u64,
    pub run: u64,
    pub discord: Option<(u64, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub target: Value,
    pub provider: String,
    pub session_id: String,
    pub transcript: PathBuf,
    pub file: [u64; 2],
    pub offset: u64,
    pub binding_watermark: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub user_message_id: u64,
    pub turn_nonce: String,
    pub generation: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub key: Key,
    pub channel_id: u64,
    pub source: Option<Source>,
    pub owning_episode: Option<Episode>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Execution<'a> {
    Hosted(&'a str),
    Tmux { owner: &'a str, nonce: &'a str },
}

impl<'a> Execution<'a> {
    pub fn target(host: &str, owner: Option<&'a str>, nonce: &'a str) -> Option<Self> {
        if nonce.trim().is_empty() {
            return None;
        }
        match host {
            "tmux" => Some(Self::Tmux {
                owner: owner.filter(|name| !name.trim().is_empty())?,
                nonce,
            }),
            _ => hosts_sessions(host).then_some(Self::Hosted(nonce)),
        }
    }

    pub fn projection(
        hosted: Option<&'a str>,
        tmux: Option<&'a str>,
        owner: Option<&'a str>,
        has_hosted_record: bool,
    ) -> Option<Self> {
        match (hosted, tmux) {
            (Some(nonce), None) => (!nonce.trim().is_empty()).then_some(Self::Hosted(nonce)),
            (None, Some(nonce)) if !has_hosted_record => Self::target("tmux", owner, nonce),
            _ => None,
        }
    }

    pub fn matches_row(self, row: &Value, source: Option<&Source>) -> bool {
        let hosted = &row["hosted_execution_nonce"];
        let tmux = &row["tmux_execution_nonce"];
        (hosted.is_null() || hosted.is_string())
            && (tmux.is_null() || tmux.is_string())
            && Execution::projection(
                hosted.as_str(),
                tmux.as_str(),
                row["tmux_session_name"].as_str(),
                !row["hosted_record_id"].is_null() || !row["host_locator"].is_null(),
            ) == Some(self)
            && match (self, source) {
                (Self::Tmux { .. }, Some(source)) => {
                    row["session_id"] == source.session_id
                        && row["output_path"].as_str() == source.transcript.to_str()
                }
                _ => true,
            }
    }
}

impl Ticket {
    pub fn matches_owner(&self, root: &str, current: impl FnOnce() -> bool) -> bool {
        self.owning_episode.is_none()
            || self.key.host() != Some("tmux")
            || self.key.root() == Some(root) && current()
    }
}

impl Key {
    pub fn execution(&self) -> Option<Execution<'_>> {
        Execution::target(self.host()?, self.owner(), self.execution_nonce()?)
    }
}

impl Source {
    pub fn execution(&self) -> Option<Execution<'_>> {
        Execution::target(
            self.target["host"].as_str()?,
            self.target["owner"].as_str(),
            self.target["execution_nonce"].as_str()?,
        )
    }
}
