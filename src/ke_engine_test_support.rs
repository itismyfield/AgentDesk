use crate::config::Config;
use crate::engine::PolicyEngine;
use crate::services::discord::health::slot_row_host_refusal;

impl PolicyEngine {
    pub fn new(config: &Config) -> anyhow::Result<Self> {
        Self::new_with_pg(config, None, slot_row_host_refusal)
    }
}
