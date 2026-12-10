//! Durable-record fingerprints and runtime port installation for health tests.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(in crate::services::discord) use crate::services::discord::test_fixtures::{
    TestOverrideGuard, age_file, fingerprint,
};

/// Fingerprints of every file under `dir`, keyed by path.
pub(in crate::services::discord) fn tree_fingerprint(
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

/// Test entry points install the runtime ports they reach: the Codex row reader, the custody
/// reads and (unix) the strict journal append. Each keeps its first value, so repeats are harmless.
pub(in crate::services::discord) fn install_runtime_ports_for_tests() {
    crate::services::discord::terminal_delivery_custody::install_dl_ports_for_tests();
    #[cfg(unix)]
    crate::services::discord::install_exact_append();
}

#[cfg(unix)]
pub(crate) struct ReadyGatewayForTests {
    server: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl Drop for ReadyGatewayForTests {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[cfg(unix)]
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

#[derive(Clone, Default)]
pub(super) struct LogSink(pub(super) Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSink {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub(super) fn local_string(unix: i64) -> String {
    use chrono::TimeZone;

    chrono::Local
        .timestamp_opt(unix, 0)
        .single()
        .expect("valid local time")
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Unhooks the channel's owner wake when the case ends.
pub(super) struct WakeHook(pub(super) poise::serenity_prelude::ChannelId);

impl Drop for WakeHook {
    fn drop(&mut self) {
        crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
            self.0, None,
        );
    }
}

/// The liveness evidence path reaches `latest_runtime_activity_unix_nanos`,
/// which resolves the runtime-store root. Under a live release
/// `AGENTDESK_ROOT_DIR` (the normal dev-machine env) the #3293 guard now
/// falls back to a shared throwaway tempdir instead of the live root (#4514).
/// Point it at a per-test throwaway root so these tests stay isolated and run
/// anywhere, not just under CI's temp root.
///
/// `AGENTDESK_ROOT_DIR` is process-global, so we hold the shared test env lock
/// (same as the sibling `recovery.rs` tests) for the whole test — otherwise a
/// parallel test's `Drop` could restore the live root mid-run. Hold the
/// returned tuple for the whole test. Tuple drop order is first-to-last, so it
/// restores the env, deletes the temp dir, then releases the lock — all while
/// still holding the lock.
#[must_use]
pub(super) fn isolated_runtime_root() -> (
    crate::config::TestEnvVarGuard,
    tempfile::TempDir,
    crate::config::test_env_lock::SharedTestEnvLockGuard,
) {
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let dir = tempfile::tempdir().expect("temp runtime root");
    let env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        dir.path(),
    );
    (env, dir, lock)
}
