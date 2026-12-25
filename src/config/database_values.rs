use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct DatabaseConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub pool_max: u32,
    pub foreground_reserve: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: "127.0.0.1".into(),
            port: 5432,
            dbname: "agentdesk".into(),
            user: "agentdesk".into(),
            password: None,
            pool_max: default_database_pool_max(),
            foreground_reserve: default_database_foreground_reserve(),
        }
    }
}

fn default_database_pool_max() -> u32 {
    18
}
pub(super) fn default_database_foreground_reserve() -> u32 {
    6
}
