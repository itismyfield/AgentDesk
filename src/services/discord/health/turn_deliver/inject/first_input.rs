//! The owner's cold effect boundary; the owner retains settlement and observer custody.
use crate::services::discord::queue_io::input_owner::cold::v2_cold_observed;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[path = "first_input/pg_tests.rs"]
pub(in crate::services) mod pg_tests;

pub(crate) async fn v2_cold_bootstrap<O: Send + 'static>(
    mailbox: &ChannelMailboxHandle,
    now: u64,
    clock: std::sync::Arc<dyn Fn() -> u64 + Send + Sync>,
    effect: impl FnOnce(String) -> Result<O, String> + Send + 'static,
) -> Result<(serde_json::Value, Result<O, String>), String> {
    v2_cold_observed(mailbox, now, clock, effect)
        .await
        .map(|(key, outcome)| (key, outcome.result))
}
