use crate::domain::provider::ProviderKind;
use crate::services::chat::{SharedData, status};
use std::sync::Arc;

pub mod commit_latch;
pub mod deferred_restart;
pub mod instance;
pub mod orphans;
pub mod owner_cleanup;
pub mod owner_execution;
pub mod queued;
pub mod queued_held;
pub mod restored_state;
pub mod session_gc;
pub mod shared_data;
pub mod sigterm;
pub mod startup_doctor;

pub async fn register_standby_and_settle_reconcile(
    health_registry: &Arc<status::HealthRegistry>,
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    start_runtime: impl FnOnce(),
) {
    health_registry
        .register_standby(provider.as_str().to_string(), shared.clone())
        .await;
    start_runtime();
    queued::restore_standby_queues(shared, provider).await;
    crate::services::chat::bot_runtime::mark_reconcile_complete(shared);
}

pub async fn periodic_recovery_pass(
    is_utility_bot: bool,
    catch_up: impl AsyncFnOnce(),
    agy: impl AsyncFnOnce(),
) {
    if !is_utility_bot {
        catch_up().await;
    }
    agy().await;
}
