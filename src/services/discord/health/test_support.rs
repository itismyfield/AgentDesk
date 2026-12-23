//! Durable-record fingerprints and runtime port installation for health tests.

use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{Intervention, InterventionMode};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

#[cfg(unix)]
pub(crate) use crate::services::discord::router::message_handler::HeadlessHost;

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

pub(in crate::services::discord) fn install_runtime_ports_for_tests() {
    crate::services::discord::terminal_delivery_custody::install_dl_ports_for_tests();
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
pub(in crate::services::discord) fn isolated_runtime_root() -> (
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

pub(in crate::services::discord) fn queued(message_id: u64) -> Intervention {
    queued_at_generation(
        message_id,
        crate::services::discord::runtime_store::load_generation(),
    )
}

pub(in crate::services::discord) fn queued_for_process(message_id: u64) -> Intervention {
    queued_at_generation(
        message_id,
        crate::services::discord::runtime_store::process_generation(),
    )
}

pub(in crate::services::discord) fn queued_at_generation(
    message_id: u64,
    generation: u64,
) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(message_id),
        queued_generation: generation,
        source_message_ids: vec![MessageId::new(message_id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("queued behind orphan token {message_id}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[cfg(unix)]
pub(in crate::services::discord) struct MissingSessionTmux {
    binary: std::path::PathBuf,
    socket: std::path::PathBuf,
    _env: [crate::config::TestEnvVarGuard; 3],
    _root: tempfile::TempDir,
}

#[cfg(unix)]
impl MissingSessionTmux {
    pub(in crate::services::discord) fn new_after_shared_test_env_lock() -> Self {
        crate::config::test_env_lock::assert_shared_test_env_lock_held();
        use crate::config::TestEnvVarGuard as Guard;
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::Builder::new()
            .prefix("adk-missing-")
            .tempdir_in("/tmp")
            .expect("short private tmux root");
        let socket_dir = root
            .path()
            .join(format!("tmux-{}", unsafe { libc::getuid() }));
        std::fs::create_dir(&socket_dir).expect("private tmux socket directory");
        std::fs::set_permissions(&socket_dir, std::fs::Permissions::from_mode(0o700))
            .expect("private socket permissions");
        let env = [
            Guard::capture_after_shared_test_env_lock("TMUX"),
            Guard::capture_after_shared_test_env_lock("TMUX_PANE"),
            Guard::set_path_after_shared_test_env_lock("TMUX_TMPDIR", root.path()),
        ];
        unsafe {
            std::env::remove_var("TMUX");
            std::env::remove_var("TMUX_PANE");
        }
        let command = crate::services::platform::binary_resolver::runtime_command("tmux")
            .expect("real tmux is required by the measured-missing fixture");
        let fixture = Self {
            binary: std::path::PathBuf::from(command.get_program()),
            socket: socket_dir.join("default"),
            _env: env,
            _root: root,
        };
        let started = fixture
            .command()
            .args([
                "new-session",
                "-d",
                "-s",
                "fixture-keeper",
                "exec sleep 600",
            ])
            .output()
            .expect("start private tmux server");
        assert!(
            started.status.success(),
            "private tmux keeper must start: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        fixture
    }

    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.binary);
        command
            .args(["-f", "/dev/null", "-S"])
            .arg(&self.socket)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        command
    }
}

#[cfg(unix)]
impl Drop for MissingSessionTmux {
    fn drop(&mut self) {
        let _ = self.command().arg("kill-server").output();
    }
}

#[derive(Clone, Copy, Debug)]
pub(in crate::services::discord) enum FollowUp {
    FinishOwned,
    FinishCancelled,
    Finish,
    FinishIfMatches,
    FinishEpisode,
    ClearRecoveryMarker,
    ClearChannel,
}

impl FollowUp {
    pub(in crate::services::discord) const ALL: [Self; 7] = [
        Self::FinishOwned,
        Self::FinishCancelled,
        Self::Finish,
        Self::FinishIfMatches,
        Self::FinishEpisode,
        Self::ClearRecoveryMarker,
        Self::ClearChannel,
    ];

    pub(in crate::services::discord) fn needs_live_turn(self) -> bool {
        matches!(
            self,
            Self::FinishCancelled | Self::FinishIfMatches | Self::FinishEpisode
        )
    }

    pub(in crate::services::discord) fn run<'a>(
        self,
        shared: &'a SharedData,
        provider: &'a ProviderKind,
        channel: ChannelId,
        message: MessageId,
        nonce: Option<String>,
    ) -> Pin<Box<dyn Future<Output = ()> + 'a>> {
        use crate::services::discord;
        Box::pin(async move {
            match self {
                Self::FinishOwned => {
                    let peek = discord::MailboxLookup::Peek;
                    discord::mailbox_finish_judged_turn(shared, provider, channel, None, peek)
                        .await;
                }
                Self::FinishCancelled => {
                    discord::mailbox_finish_cancelled_turn(shared, channel).await;
                }
                Self::Finish => {
                    discord::mailbox_finish_turn(shared, provider, channel).await;
                }
                Self::FinishIfMatches => {
                    discord::mailbox_finish_turn_if_matches(shared, provider, channel, message)
                        .await;
                }
                Self::FinishEpisode => {
                    discord::mailbox_finish_turn_if_matches_episode_started_before(
                        shared,
                        provider,
                        channel,
                        message,
                        nonce,
                        std::time::Instant::now(),
                    )
                    .await;
                }
                Self::ClearRecoveryMarker => {
                    discord::mailbox_clear_recovery_marker(shared, channel).await;
                }
                Self::ClearChannel => {
                    discord::mailbox_clear_channel(shared, provider, channel).await;
                }
            }
        })
    }
}

pub(super) async fn seed_runtime_session(shared: &Arc<SharedData>, channel: ChannelId) {
    shared.core.lock().await.sessions.insert(
        channel,
        crate::services::discord::DiscordSession {
            session_id: Some("runtime-provider-session".to_string()),
            memento_context_loaded: true,
            selector_generation: 0,
            memento_reflected: false,
            current_path: None,
            history: Vec::new(),
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(channel.get()),
            channel_name: None,
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: crate::services::discord::runtime_store::process_generation(),
        },
    );
}

pub(in crate::services::discord) struct HostingConfig;

impl HostingConfig {
    pub(in crate::services::discord) fn tui(providers: &[&str]) -> Self {
        let mut config = crate::config::Config::default();
        for provider in providers {
            config.providers.insert(
                (*provider).into(),
                crate::config::ProviderConfig {
                    tui_hosting: Some(true),
                    ..Default::default()
                },
            );
        }
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        Self
    }
}

impl Drop for HostingConfig {
    fn drop(&mut self) {
        crate::services::provider_hosting::install_provider_hosting_config(
            &crate::config::Config::default(),
        );
    }
}
