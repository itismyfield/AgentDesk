//! Durable-record fingerprints and runtime port installation for health tests.

use std::path::{Path, PathBuf};

pub(in crate::services::discord) use crate::services::discord::test_fixtures::TestOverrideGuard;
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use crate::services::discord::test_fixtures::age_file;
#[cfg(feature = "test-support")]
pub use crate::services::discord::test_fixtures::age_file;
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use crate::services::discord::test_fixtures::fingerprint;
#[cfg(feature = "test-support")]
pub use crate::services::discord::test_fixtures::fingerprint;

/// Fingerprints of every file under `dir`, keyed by path.
macro_rules! __upper_host_vis_10 {
    ($v10_0:vis) => {
$v10_0 fn tree_fingerprint(
    dir: &Path,
) -> std::collections::BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Some(print) = fingerprint(&path) {
                out.insert(path, print);
            }
        }
    }
    out
}
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_10!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_10!(pub(in crate::services::discord));

/// Test entry points install the runtime ports they reach: the Codex row reader, the custody
/// reads and (unix) the strict journal append. Each keeps its first value, so repeats are harmless.
pub(in crate::services::discord) fn install_runtime_ports_for_tests() {
    crate::services::discord::terminal_delivery_custody::install_dl_ports_for_tests();
    #[cfg(unix)]
    crate::services::discord::install_exact_append();
}

#[cfg(all(test, unix))]
pub(crate) struct ReadyGatewayForTests {
    server: tokio::task::JoinHandle<()>,
}

#[cfg(all(test, unix))]
impl Drop for ReadyGatewayForTests {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[cfg(all(test, unix))]
pub(crate) async fn gateway_ready_for_tests(
    shared: &super::SharedData,
    channels: &[u64],
) -> ReadyGatewayForTests {
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;

    let state = discord_mock::DiscordMockState::new();
    for channel in channels {
        state.allow_channel(*channel);
    }
    let (proxy, gateway, server) = discord_mock::start(state).await;
    let context = discord_mock::serenity_context(proxy, gateway).await;
    assert!(shared.http.cached_serenity_ctx.set(context).is_ok());
    assert!(
        shared
            .http
            .cached_bot_token
            .set("test-token".to_string())
            .is_ok()
    );
    ReadyGatewayForTests { server }
}
