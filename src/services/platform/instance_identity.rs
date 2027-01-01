pub static SELF_INSTANCE_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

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

pub fn lasting_node_name(id: &str) -> String {
    let host = super::hostname_short();
    let fleeting = format!("{host}-{}", std::process::id());
    if id == fleeting { host } else { id.to_owned() }
}
