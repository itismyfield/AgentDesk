use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::agent_channels::default_true;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct PoliciesConfig {
    #[serde(default = "default_policies_dir")]
    pub dir: PathBuf,
    #[serde(default = "default_true")]
    pub hot_reload: bool,
    /// QuickJS heap limit for policy runtimes. `0` disables the limit for
    /// local diagnostics; release deployments should keep the default.
    #[serde(default = "default_policy_memory_limit_bytes")]
    pub memory_limit_bytes: usize,
    /// Per-policy hook wall-clock deadline. `0` disables hook deadlines for
    /// emergency diagnostics; hot-reload evals still use their own loader budget.
    #[serde(default = "default_policy_hook_timeout_ms")]
    pub hook_timeout_ms: u64,
}

impl Default for PoliciesConfig {
    fn default() -> Self {
        Self {
            dir: default_policies_dir(),
            hot_reload: true,
            memory_limit_bytes: default_policy_memory_limit_bytes(),
            hook_timeout_ms: default_policy_hook_timeout_ms(),
        }
    }
}

fn default_policies_dir() -> PathBuf {
    PathBuf::from("./policies")
}

fn default_policy_memory_limit_bytes() -> usize {
    128 * 1024 * 1024
}

fn default_policy_hook_timeout_ms() -> u64 {
    5_000
}
