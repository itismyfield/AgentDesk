use crate::config::Config;
use crate::engine::PolicyEngine;
use crate::services::discord::health::slot_row_host_refusal;

crate::router_upper_measure_visibility! { [], pub(crate), fn policy_engine(config: &Config) -> anyhow::Result<PolicyEngine> {
    PolicyEngine::new_with_pg(config, None, slot_row_host_refusal)
}
}
