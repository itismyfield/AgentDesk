#[path = "replay_evidence/recovery.rs"]
pub mod recovery;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowProvider {
    Claude,
    Codex,
}

impl ShadowProvider {
    pub fn parse(provider: &str) -> Option<Self> {
        match provider {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    Body,
    Tool,
    ToolResult,
    InputNotice,
    Recap,
    ToolImage,
}

#[derive(Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(not(test), derive(Clone))]
pub struct UnitKey {
    pub channel_id: u64,
    pub provider: ShadowProvider,
    pub native_key: String,
    pub kind: UnitKind,
}
