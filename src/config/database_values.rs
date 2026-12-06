use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct DatabaseConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_database_host")]
    pub host: String,
    #[serde(default = "default_database_port")]
    pub port: u16,
    #[serde(default = "default_database_name")]
    pub dbname: String,
    #[serde(default = "default_database_user")]
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default = "default_database_pool_max")]
    pub pool_max: u32,
    /// #3651: best-effort advisory headroom (in connections) for foreground
    /// turn ingestion. Selected high-frequency background chore loops (cluster
    /// stale-GC, outbox claiming, observability retention/snapshot,
    /// session-discovery) voluntarily yield their tick whenever doing so would
    /// push the live in-flight connection count into this band, making
    /// foreground acquire() much less likely to wait under background bursts.
    /// This is an advisory momentary snapshot, NOT a semaphore-backed exclusive
    /// reservation: under churn a few background loops may transiently dip into
    /// the band (self-healing next tick), and not every DB consumer participates
    /// — so it reduces, but does not guarantee elimination of, foreground
    /// starvation. Clamped at startup to keep `pool_max - reserve >= 1`. `0`
    /// disables the backpressure entirely (behavior identical to pre-#3651).
    /// Default `6` leaves `pool_max - 6 = 12` connections for background work,
    /// matching the historical saturation threshold.
    #[serde(default = "default_database_foreground_reserve")]
    pub foreground_reserve: u32,
}

impl Default for DatabaseConfig {
    /// Manual impl so that `DatabaseConfig::default()` (the `Config::default()`
    /// path used when no config file is present) agrees with the per-field
    /// `#[serde(default = ...)]` values used when deserializing a config file.
    /// In particular `foreground_reserve` must be `6` in both paths — a derived
    /// `Default` would give `0`, silently disabling #3651 backpressure in the
    /// no-config-file path.
    fn default() -> Self {
        Self {
            enabled: false,
            host: default_database_host(),
            port: default_database_port(),
            dbname: default_database_name(),
            user: default_database_user(),
            password: None,
            pool_max: default_database_pool_max(),
            foreground_reserve: default_database_foreground_reserve(),
        }
    }
}

fn default_database_host() -> String {
    "127.0.0.1".into()
}
fn default_database_port() -> u16 {
    5432
}
fn default_database_name() -> String {
    "agentdesk".into()
}
fn default_database_user() -> String {
    "agentdesk".into()
}
fn default_database_pool_max() -> u32 {
    // Sized for the always-on background DB consumers (cluster heartbeat,
    // dispatch/message outbox claiming, observability flush, session-discovery,
    // policy-tick, routine recovery) plus foreground turn ingestion. At 12 the
    // steady-state pool was already near-saturated and any burst (e.g. a
    // post-restart catch-up sweep coinciding with a turn) pushed it into
    // sustained `acquire_timeout` errors, delaying message ingestion.
    //
    // Upper bound is the shared Postgres `max_connections` (100, minus 3
    // superuser-reserved = 97 usable). During boot a node runs BOTH the runtime
    // pool (this value) AND the startup warmup pool (1.5x, see
    // `startup_pool_settings`) concurrently until boot reconcile drops the
    // warmup pool — a per-node peak of `2.5 * pool_max`. With two cluster nodes
    // potentially booting at once (coordinated deploy), the worst case is
    // `2 * 2.5 * pool_max`, which must stay under 97. 18 → 2*(18+27)=90, leaving
    // headroom for psql/admin. Going higher requires raising Postgres
    // `max_connections` or capping the warmup multiplier first.
    18
}
pub(super) fn default_database_foreground_reserve() -> u32 {
    // #3651: best-effort advisory headroom held back from selected background
    // chore loops so foreground turn ingestion is much less likely to wait for
    // a connection (not a hard guarantee — see DatabaseConfig::foreground_reserve).
    // With pool_max=18 this leaves 12 connections for background work — the same
    // level at which the pool was historically near-saturated, so steady-state
    // background behaviour is unchanged. `0` disables the backpressure
    // (behaviour-preserving).
    6
}
