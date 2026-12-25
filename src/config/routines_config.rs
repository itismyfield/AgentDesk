use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct RoutinesConfig {
    pub enabled: bool,
    pub dir: PathBuf,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional_dirs: Vec<PathBuf>,
    pub tick_interval_secs: u64,
    pub max_due_per_tick: u32,
    pub default_timezone: String,
    pub max_checkpoint_bytes: usize,
    pub hot_reload: bool,
    pub stale_paused_alert_secs: u64,
    pub stale_paused_alert_ttl_secs: u64,
    pub failure_pause_auto_resume_secs: u64,
    pub startup_grace_secs: u64,
    pub max_consecutive_failures: u32,
}

impl Default for RoutinesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: PathBuf::from("./routines"),
            additional_dirs: Vec::new(),
            tick_interval_secs: 30,
            max_due_per_tick: 10,
            default_timezone: "Asia/Seoul".to_string(),
            max_checkpoint_bytes: 256 * 1024,
            hot_reload: true,
            stale_paused_alert_secs: 0,
            stale_paused_alert_ttl_secs: 24 * 60 * 60,
            failure_pause_auto_resume_secs: 0,
            startup_grace_secs: 120,
            max_consecutive_failures: 3,
        }
    }
}

impl RoutinesConfig {
    pub fn script_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::with_capacity(1 + self.additional_dirs.len());
        for dir in std::iter::once(&self.dir).chain(self.additional_dirs.iter()) {
            if !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        dirs
    }
}
