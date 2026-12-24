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

#[cfg(unix)]
pub(crate) fn admit_child_thread(
    parent: ChannelId,
    thread: ChannelId,
    kind: crate::services::agent_protocol::RuntimeHandoffKind,
) -> impl Sized {
    use crate::services::herdr_admission::{Admission, force_for_test};
    use crate::services::tui_o::cutover::{intake_route, test_override};
    let boot = test_override::force_channels(&[(parent.get(), kind)]);
    let root = crate::config::runtime_root().unwrap();
    let ids = [parent.get(), thread.get()];
    let (store, era) = crate::services::herdr_launch::o_store_for_test(&root, &ids);
    for id in ids {
        store
            .open_channel(&era, id)
            .unwrap()
            .unwrap()
            .set_binding_checkpoint(1)
            .unwrap();
    }
    let intake = intake_route::test_probe::answer_with(move |id| {
        if id == parent.get() {
            return true;
        }
        id == thread.get()
            && store.peek_binding_checkpoint(id).unwrap().is_some()
            && test_override::with_channels(|boot| {
                boot.and_then(|boot| boot.child(id))
                    .and_then(Result::ok)
                    .is_some_and(|child| child.candidate.confirm_store_for_test())
            })
    });
    let switch = crate::services::turn_host::force_switch_for_test(Some(true));
    let codex = crate::services::turn_host::force_codex_switch_for_test(Some(true));
    let writer = crate::services::herdr_launch::force_writer_accepts(Some(true));
    let admission = force_for_test(Admission::new(true, Some(root.join("herdr/admission-off"))));
    (admission, writer, codex, switch, intake, boot)
}

pub(in crate::services::discord) use crate::services::discord::test_fixtures::fingerprint;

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

pub struct TestOverrideGuard<T: Copy + 'static> {
    cell: &'static std::sync::Mutex<Option<T>>,
    previous: Option<T>,
}

impl<T: Copy + 'static> TestOverrideGuard<T> {
    pub fn current(cell: &std::sync::Mutex<Option<T>>) -> Option<T> {
        *cell.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    pub fn replace(cell: &'static std::sync::Mutex<Option<T>>, value: T) -> Self {
        let previous = cell
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .replace(value);
        Self { cell, previous }
    }
}

impl<T: Copy + 'static> Drop for TestOverrideGuard<T> {
    fn drop(&mut self) {
        *self
            .cell
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = self.previous.take();
    }
}
