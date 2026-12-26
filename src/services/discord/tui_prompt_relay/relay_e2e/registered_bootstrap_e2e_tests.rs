use super::{CHANNEL_ID, RelayE2eHarness};
use crate::services::discord::{ProviderKind, queue_io};

pub(super) const FALLBACK: &str = "p4c1f-registered";

pub(super) fn recent_message_id() -> u64 {
    super::stop_command_catch_up_e2e::recent_snowflake_base() | 1
}

pub(super) fn register_channel(harness: &RelayE2eHarness) {
    let config = harness.root.path().join("config").join("agentdesk.yaml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let workspace = harness.root.path().display();
    let name = format!("        name: \"{FALLBACK}\"\n");
    let yaml = format!(
        "server:\n  port: 8791\nagents:\n  - id: p4c1f\n    name: \"P4c1f\"\n    provider: claude\n    \
         channels:\n      claude:\n        id: \"{CHANNEL_ID}\"\n{name}        \
         workspace: \"{workspace}\"\n"
    );
    std::fs::write(&config, yaml).unwrap();
    let validated = crate::config::load_from_path(&config).unwrap();
    crate::config_live_reload::install(validated);
}

pub(super) fn kick_off(harness: &RelayE2eHarness) {
    harness.cache_relay_transport();
    queue_io::schedule_deferred_idle_queue_kickoff_immediate(
        harness.shared.clone(),
        ProviderKind::Claude,
        harness.channel_id,
        "registered_bootstrap",
    );
}
