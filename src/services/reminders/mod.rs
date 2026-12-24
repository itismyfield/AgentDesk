use crate::config::{Config, RemindersConfig};

mod worker;

pub(crate) use worker::run;

pub(crate) fn worker_config(config: &Config, instance_id: &str) -> Option<RemindersConfig> {
    let reminders = config.integrations.reminders.as_ref()?;
    if cfg!(target_os = "macos")
        && config.cluster.enabled
        && config
            .discord
            .owner_id
            .map(|owner| owner.to_string())
            .as_deref()
            == Some(reminders.owner_id.as_str())
        && !instance_id.is_empty()
        && reminders.worker_instance_id == instance_id
        && reminders.bridge_path.is_absolute()
        && config
            .cluster
            .capabilities
            .get("reminders")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
    {
        Some(reminders.clone())
    } else {
        None
    }
}
