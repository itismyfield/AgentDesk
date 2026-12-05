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
    /// Advisory connection headroom for foreground turn ingestion. `0` disables backpressure.
    /// Startup clamps the reserve to leave at least one connection for background work.
    #[serde(default = "default_database_foreground_reserve")]
    pub foreground_reserve: u32,
}

impl Default for DatabaseConfig {
    /// Uses the same field defaults as deserialization when no config file is present.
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
    // Two nodes booting together use up to 90 of 97 available Postgres connections.
    // Each node runs its 18-connection runtime pool alongside a 27-connection warmup pool.
    18
}
pub(super) fn default_database_foreground_reserve() -> u32 {
    // Leaves 12 connections for background work at the default pool size.
    6
}
