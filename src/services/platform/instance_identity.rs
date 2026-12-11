/// Process-global self `instance_id` set once during cluster bootstrap so callers
/// see the registered ID even when supplied via `ClusterConfig.instance_id`.
pub static SELF_INSTANCE_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Resolve self `instance_id`, preferring the bootstrap cache, then `AGENTDESK_INSTANCE_ID`,
/// then `{hostname}-{pid}`.
pub fn resolve_self_instance_id_without_config() -> String {
    if let Some(value) = SELF_INSTANCE_ID.get() {
        return value.clone();
    }
    if let Ok(value) = std::env::var("AGENTDESK_INSTANCE_ID")
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    format!("{}-{}", super::hostname_short(), std::process::id())
}
