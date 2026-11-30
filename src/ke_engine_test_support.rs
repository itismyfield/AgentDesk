use crate::config::Config;
use crate::engine::PolicyEngine;
use crate::services::discord::health::slot_row_host_refusal;

pub(crate) fn policy_engine_for_test(config: &Config) -> anyhow::Result<PolicyEngine> {
    PolicyEngine::new_with_pg(config, None, slot_row_host_refusal)
}
