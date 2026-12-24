use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct RoutinesConfig {
    /// Master on/off switch. Defaults to false; requires the PostgreSQL control plane.
    pub enabled: bool,
    /// Release-managed bundled *.js routine directory. Defaults to `./routines`.
    pub dir: PathBuf,
    /// Operator-managed directories loaded after `dir`; matching relative paths
    /// override bundled scripts without copying them into the release directory.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional_dirs: Vec<PathBuf>,
    /// How often the due-scan tick runs, in seconds. Defaults to 30.
    pub tick_interval_secs: u64,
    /// Maximum routines to claim per tick. Defaults to 10.
    pub max_due_per_tick: u32,
    /// IANA timezone name used when no per-routine timezone is set.
    pub default_timezone: String,
    /// Maximum serialized checkpoint payload accepted from a routine run.
    pub max_checkpoint_bytes: usize,
    /// Watch `dir` for script changes and reload without restart.
    pub hot_reload: bool,
    /// Alert the operator (Discord) when a routine has been `paused` for at
    /// least this many seconds. A routine that fails/times out can become stuck
    /// in `paused` indefinitely (it is excluded from claims), so this surfaces
    /// the stall instead of letting it silently never run again (#3564).
    /// Defaults to 0, which disables the alert and preserves prior behavior.
    pub stale_paused_alert_secs: u64,
    /// Dedupe window for the stale-paused alert, in seconds. The tick fires
    /// every `tick_interval_secs`, so without a long dedupe TTL the alert would
    /// re-fire every tick for every stuck routine. Defaults to 86400 (once per
    /// day per routine).
    pub stale_paused_alert_ttl_secs: u64,
    /// Opt-in auto-resume: automatically re-enable routines whose
    /// `pause_reason = 'failure'` and that have been paused for at least this
    /// many seconds (backoff window). Routines with `pause_reason = 'manual'`,
    /// `'migration_invalid'`, or `NULL` (pre-existing rows) are NEVER touched.
    /// The `ResumeRequiresNextDueAt` guard also applies: schedule-less routines
    /// with no `next_due_at` are skipped.
    /// Defaults to 0 (disabled). Set to e.g. 3600 (1 hour) to enable.
    pub failure_pause_auto_resume_secs: u64,
    /// Seconds after routine-runtime boot during which due routines are not claimed, so
    /// provider runtimes can register first; slots missed meanwhile run once afterwards.
    pub startup_grace_secs: u64,
    /// Alert once when a routine's consecutive failed runs reach this count. Independent of
    /// the pause and stale-paused knobs; 0 disables the alert.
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
