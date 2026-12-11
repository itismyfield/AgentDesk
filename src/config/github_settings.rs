use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct GitHubConfig {
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub repo_dirs: std::collections::BTreeMap<String, String>,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: u64,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            repos: Vec::new(),
            repo_dirs: std::collections::BTreeMap::new(),
            sync_interval_minutes: default_sync_interval(),
        }
    }
}

fn default_sync_interval() -> u64 {
    5
}
