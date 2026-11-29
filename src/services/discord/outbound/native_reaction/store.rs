use crate::services::discord::turn_view_reconciler::{
    TurnViewCapturedPending, TurnViewTerminalMark, TurnViewTerminalOutcome,
};
use crate::services::tui_o::writer::input_facts::native::{Evidence, terminal::RawWitness};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Work {
    pub channel: u64,
    pub primary: u64,
    pub nonce: String,
    pub generation: u64,
    pub captured: Option<TurnViewCapturedPending>,
    pub range: (u64, u64),
    pub closer_range: Option<(u64, u64)>,
    pub raw: Option<RawWitness>,
    pub captured_ms: u64,
    pub recovered: bool,
    pub state: State,
    pub attempts: u32,
    pub next_retry_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub(crate) enum State {
    Owed,
    Proved {
        posted_ms: u64,
        proved_ms: u64,
        mark: TurnViewTerminalMark,
    },
    Done {
        at_ms: u64,
        outcome: TurnViewTerminalOutcome,
    },
    Expired {
        at_ms: u64,
        reason: Expiry,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Expiry {
    Unposted,
    Reaction,
}

impl Work {
    pub(crate) fn from_evidence(
        _evidence: &Evidence,
        _now: u64,
        _captured: Option<TurnViewCapturedPending>,
        _recovered: bool,
    ) -> Option<Self> {
        None
    }
}

pub(crate) fn path(root: &Path, _channel: u64, _primary: u64, _nonce: &str) -> std::path::PathBuf {
    root.to_path_buf()
}

pub(crate) fn load(_path: &Path) -> Result<Option<Work>, String> {
    Ok(None)
}

pub(crate) fn create(_root: &Path, _work: &Work) -> Result<bool, String> {
    Ok(false)
}

pub(crate) fn maintain(_root: &Path, _now: u64) -> Result<Vec<std::path::PathBuf>, String> {
    Ok(Vec::new())
}
