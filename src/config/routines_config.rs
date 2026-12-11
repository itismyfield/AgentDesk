use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use super::agent_channels::default_true;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct RoutinesConfig {
    /// Master on/off switch. Defaults to false; requires the PostgreSQL control plane.
    #[serde(default)]
    pub enabled: bool,
    /// Release-managed bundled *.js routine directory. Defaults to `./routines`.
    #[serde(default = "default_routines_dir")]
    pub dir: PathBuf,
    /// Operator-managed directories loaded after `dir`; matching relative paths
    /// override bundled scripts without copying them into the release directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_dirs: Vec<PathBuf>,
    /// How often the due-scan tick runs, in seconds. Defaults to 30.
    #[serde(default = "default_routines_tick_interval_secs")]
    pub tick_interval_secs: u64,
    /// Maximum routines to claim per tick. Defaults to 10.
    #[serde(default = "default_routines_max_due_per_tick")]
    pub max_due_per_tick: u32,
    /// Maximum running agent-backed routine runs to poll per tick. Defaults to 10.
    #[serde(default = "default_routines_max_agent_polls_per_tick")]
    pub max_agent_polls_per_tick: u32,
    /// IANA timezone name used when no per-routine timezone is set.
    #[serde(default = "default_routines_timezone")]
    pub default_timezone: String,
    /// Default maximum wait for agent-backed routine completion, in seconds.
    #[serde(default = "default_routines_agent_timeout_secs")]
    pub agent_timeout_secs: u64,
    /// Opt in to headless fresh agent runs. Defaults to false; requires restart.
    #[serde(default)]
    pub headless_fresh_agents: bool,
    /// Maximum serialized checkpoint payload accepted from a routine run.
    #[serde(default = "default_routines_max_checkpoint_bytes")]
    pub max_checkpoint_bytes: usize,
    /// Watch `dir` for script changes and reload without restart.
    #[serde(default = "default_true")]
    pub hot_reload: bool,
    /// Alert the operator (Discord) when a routine has been `paused` for at
    /// least this many seconds. A routine that fails/times out can become stuck
    /// in `paused` indefinitely (it is excluded from claims), so this surfaces
    /// the stall instead of letting it silently never run again (#3564).
    /// Defaults to 0, which disables the alert and preserves prior behavior.
    #[serde(default)]
    pub stale_paused_alert_secs: u64,
    /// Dedupe window for the stale-paused alert, in seconds. The tick fires
    /// every `tick_interval_secs`, so without a long dedupe TTL the alert would
    /// re-fire every tick for every stuck routine. Defaults to 86400 (once per
    /// day per routine).
    #[serde(default = "default_routines_stale_paused_alert_ttl_secs")]
    pub stale_paused_alert_ttl_secs: u64,
    /// Opt-in auto-resume: automatically re-enable routines whose
    /// `pause_reason = 'failure'` and that have been paused for at least this
    /// many seconds (backoff window). Routines with `pause_reason = 'manual'`,
    /// `'migration_invalid'`, or `NULL` (pre-existing rows) are NEVER touched.
    /// The `ResumeRequiresNextDueAt` guard also applies: schedule-less routines
    /// with no `next_due_at` are skipped.
    /// Defaults to 0 (disabled). Set to e.g. 3600 (1 hour) to enable.
    #[serde(default)]
    pub failure_pause_auto_resume_secs: u64,
    /// Seconds after routine-runtime boot during which due routines are not claimed, so
    /// provider runtimes can register first; slots missed meanwhile run once afterwards.
    #[serde(default = "default_routines_startup_grace_secs")]
    pub startup_grace_secs: u64,
    /// Alert once when a routine's consecutive failed runs reach this count. Independent of
    /// the pause and stale-paused knobs; 0 disables the alert.
    #[serde(default = "default_routines_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
}

impl Default for RoutinesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dir: default_routines_dir(),
            additional_dirs: Vec::new(),
            tick_interval_secs: default_routines_tick_interval_secs(),
            max_due_per_tick: default_routines_max_due_per_tick(),
            max_agent_polls_per_tick: default_routines_max_agent_polls_per_tick(),
            default_timezone: default_routines_timezone(),
            agent_timeout_secs: default_routines_agent_timeout_secs(),
            headless_fresh_agents: false,
            max_checkpoint_bytes: default_routines_max_checkpoint_bytes(),
            hot_reload: true,
            stale_paused_alert_secs: 0,
            stale_paused_alert_ttl_secs: default_routines_stale_paused_alert_ttl_secs(),
            failure_pause_auto_resume_secs: 0,
            startup_grace_secs: default_routines_startup_grace_secs(),
            max_consecutive_failures: default_routines_max_consecutive_failures(),
        }
    }
}

impl RoutinesConfig {
    pub fn is_default(&self) -> bool {
        *self == RoutinesConfig::default()
    }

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

fn default_routines_dir() -> PathBuf {
    PathBuf::from("./routines")
}

fn default_routines_tick_interval_secs() -> u64 {
    30
}

fn default_routines_max_due_per_tick() -> u32 {
    10
}

fn default_routines_max_agent_polls_per_tick() -> u32 {
    10
}

fn default_routines_timezone() -> String {
    "Asia/Seoul".to_string()
}

fn default_routines_agent_timeout_secs() -> u64 {
    30 * 60
}

fn default_routines_max_checkpoint_bytes() -> usize {
    256 * 1024
}

fn default_routines_stale_paused_alert_ttl_secs() -> u64 {
    24 * 60 * 60
}

fn default_routines_startup_grace_secs() -> u64 {
    120
}

fn default_routines_max_consecutive_failures() -> u32 {
    3
}
