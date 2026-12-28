use std::sync::{Arc, Mutex, Weak};

use super::HealthRegistry;

#[derive(Default)]
pub(crate) struct RuntimeRegistrySlot(Mutex<Option<Weak<HealthRegistry>>>);

impl RuntimeRegistrySlot {
    pub(crate) fn publish(&self, registry: &Arc<HealthRegistry>) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = Some(Arc::downgrade(registry));
        }
    }

    pub(crate) fn get(&self) -> Option<Arc<HealthRegistry>> {
        self.0.lock().ok()?.as_ref().and_then(Weak::upgrade)
    }
}

static REGISTRY: RuntimeRegistrySlot = RuntimeRegistrySlot(Mutex::new(None));

pub(crate) fn publish_runtime_registry(registry: &Arc<HealthRegistry>) {
    if let Some(config) = crate::config::snapshot()
        && (!config.remote_agents.is_empty() || crate::config::remote_agents::has_work())
    {
        super::reply_bots::init_reply_bots(&registry.bots, &config);
    }
    REGISTRY.publish(registry);
}

pub(crate) fn runtime_registry() -> Option<Arc<HealthRegistry>> {
    REGISTRY.get()
}
