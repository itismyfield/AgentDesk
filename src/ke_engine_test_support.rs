use crate::config::Config;
use crate::engine::PolicyEngine;
use crate::services::discord::health::slot_row_host_refusal;

macro_rules! __adk_probe_item_5_1 {
    ($__vis0:vis) => {
$__vis0 fn policy_engine(config: &Config) -> anyhow::Result<PolicyEngine> {
    PolicyEngine::new_with_pg(config, None, slot_row_host_refusal)
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_5_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_5_1!(pub);
