//! E2E smoke test suite for AgentDesk HTTP API.
//!
//! Spawns a real AgentDesk server on a random port, runs the full API lifecycle,
//! and verifies responses. No Discord integration required.

mod smoke_test;

#[path = "../../src/config/runtime_root_guard/test_process.rs"]
mod test_runtime_process;

#[cfg(target_os = "linux")]
#[path = "../../src/services/discord/tui_prompt_relay/relay_e2e/discord_mock.rs"]
#[allow(dead_code)]
mod discord_mock;

#[cfg(target_os = "linux")]
mod mock_support {
    pub(crate) const BOT_ID: u64 = 940_487_400_000_003;

    pub(crate) fn discord_user_json(id: u64, name: &str, bot: bool) -> serde_json::Value {
        serde_json::json!({"id":id.to_string(),"username":name,"bot":bot,"discriminator":"0",
            "avatar":null,"flags":0,"public_flags":0,"system":false,"mfa_enabled":false})
    }
}

#[cfg(target_os = "linux")]
mod pending_admission_e2e {
    pub(super) enum EffectProbe {}
    impl EffectProbe {
        pub(super) async fn observe(&self, _: &axum::http::Method, _: &str) {
            match *self {}
        }
    }
}
