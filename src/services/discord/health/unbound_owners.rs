//! Complete runtime membership evidence for read-only Unbound judgments.
use std::sync::Arc;

use super::{HealthRegistry, UnboundRuntimeSnapshot};
use crate::services::discord::SharedData;

macro_rules! __upper_host_vis_18 {
    ($v18_0:vis) => {
$v18_0 async fn unbound_runtime_snapshot(
        &self,
    ) -> UnboundRuntimeSnapshot {
        let providers = self.providers.lock().await;
        UnboundRuntimeSnapshot {
            generation: self.registration_generation(),
            entries: providers
                .iter()
                .map(|entry| (entry.name.clone(), Arc::clone(&entry.shared)))
                .collect(),
        }
    }
    };
}

macro_rules! __upper_host_vis_32 {
    ($v32_0:vis) => {
$v32_0 fn with_unbound_membership<R>(
        &self,
        expected_generation: u64,
        publish: impl FnOnce() -> R,
    ) -> Result<R, &'static str> {
        let _providers = self.providers.try_lock().map_err(|_| "providers_busy")?;
        if self.registration_generation() != expected_generation {
            return Err("membership");
        }
        Ok(publish())
    }
    };
}

impl HealthRegistry {
    /// Every registered runtime, including multiple instances of the same provider.
    pub(in crate::services::discord) async fn all_registered_shared(&self) -> Vec<Arc<SharedData>> {
        self.providers
            .lock()
            .await
            .iter()
            .map(|entry| entry.shared.clone())
            .collect()
    }

    #[cfg(feature = "test-support")]
    __upper_host_vis_18!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_18!(pub(in crate::services::discord));

    /// Keep registration and its generation update outside the synchronous publication.
    #[cfg(feature = "test-support")]
    __upper_host_vis_32!(pub);
    #[cfg(not(feature = "test-support"))]
    __upper_host_vis_32!(pub(in crate::services::discord));
}

#[cfg(test)]
mod tests;
