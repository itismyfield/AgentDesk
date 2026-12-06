/// Process-global cache of the resolved self `instance_id`. Set once
/// during `bootstrap()` from `ClusterRuntime.instance_id()` so callers
/// (e.g. the intake-routing leader hook in `services::cluster::intake_router_hook`)
/// see the SAME id the cluster bootstrap registered with `worker_nodes`,
/// even when the id was supplied via `ClusterConfig.instance_id` rather
/// than env or hostname.
pub static SELF_INSTANCE_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Resolve the self instance_id, preferring the value the cluster
/// bootstrap registered (config-driven if present), falling back to
/// the env-var/hostname pair only when the OnceLock has not yet been
/// initialised (e.g. unit tests, early startup before bootstrap).
///
/// Phase 4 codex blocker fix #1: a config-driven id must be reachable
/// from the intake hook so `pick_intake_target` can correctly
/// classify the leader as self. Otherwise the hook can route a
/// message to leader's own `instance_id` and the gate then skips
/// local execution, leaving the row unconsumed.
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
