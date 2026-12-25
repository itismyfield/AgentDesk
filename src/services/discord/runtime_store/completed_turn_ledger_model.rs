use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::services::discord::runtime_store;
use crate::services::provider::ProviderKind;

/// Sidecar subtree name — a sibling of `discord_delivery_records/`.
const COMPLETED_TURN_LEDGER_DIR: &str = "discord_completed_turn_ledger";

/// Episode `turn_nonce` of merged head `primary` absorbed `absorbed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedAlias {
    pub primary: u64,
    pub turn_nonce: String,
    pub absorbed: Vec<u64>,
    pub claimed_at_epoch_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedTurnLedger {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub cancelled_at_ms: HashMap<u64, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_aliases: Vec<MergedAlias>,
}

impl CompletedTurnLedger {
    pub fn settled_ids(&self) -> HashSet<u64> {
        self.cancelled_at_ms.keys().copied().collect()
    }

    /// The ids episode `turn_nonce` of `primary` absorbed, per its durable alias.
    pub fn absorbed_by_episode(&self, primary: u64, turn_nonce: &str) -> Vec<u64> {
        self.merged_aliases
            .iter()
            .filter(|alias| alias.primary == primary && alias.turn_nonce == turn_nonce)
            .flat_map(|alias| alias.absorbed.iter().copied())
            .collect()
    }
}

fn ledger_root() -> Option<PathBuf> {
    runtime_store::runtime_root().map(|root| root.join(COMPLETED_TURN_LEDGER_DIR))
}

/// `<runtime_root>/discord_completed_turn_ledger/<provider>/<channel_id>.json`.
pub fn ledger_path(provider: &ProviderKind, channel_id: u64) -> Option<PathBuf> {
    ledger_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel_id}.json"))
    })
}

pub fn read_ledger_at(path: &Path) -> Option<CompletedTurnLedger> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Read the durable ledger for `(provider, channel_id)`. `None` when the runtime
/// root is unavailable, the file is missing, or the content is malformed.
pub fn read_ledger(provider: &ProviderKind, channel_id: u64) -> Option<CompletedTurnLedger> {
    read_ledger_at(&ledger_path(provider, channel_id)?)
}
