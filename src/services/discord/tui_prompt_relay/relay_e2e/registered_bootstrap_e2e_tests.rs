//! Shared registered-channel helpers for the relay e2e scenarios: the agentdesk.yaml
//! registration under a fallback name and the production idle kickoff.

use super::{CHANNEL_ID, RelayE2eHarness};
use crate::services::discord::{ProviderKind, kickoff_idle_queue_channel, router};

pub(super) const FALLBACK: &str = "p4c1f-registered";

pub(super) fn recent_message_id() -> u64 {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let discord_ms = chrono::Utc::now().timestamp_millis() - 30_000 - DISCORD_EPOCH_MS;
    (u64::try_from(discord_ms).expect("after Discord epoch") << 22) | 1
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

/// The production idle kickoff for the channel; whether it started a turn.
pub(super) async fn kick_off(harness: &RelayE2eHarness) -> bool {
    let deps = router::IntakeDeps {
        http: &harness.ctx.http,
        cache: Some(&harness.ctx.cache),
        ctx_for_chained_dispatch: Some(&harness.ctx),
        shared: &harness.shared,
        token: &harness.data.token,
    };
    let channel = harness.channel_id;
    let outcome = kickoff_idle_queue_channel(&deps, &ProviderKind::Claude, channel).await;
    outcome.started
}
