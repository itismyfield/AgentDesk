use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::outbound::bot_http;
use crate::services::turn_orchestrator::Intervention;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

#[cfg(unix)]
pub fn admit_child_thread(
    parent: ChannelId,
    thread: ChannelId,
    kind: crate::services::agent_protocol::RuntimeHandoffKind,
) -> impl Sized {
    use crate::services::hosted_admission::{Admission, force_for_test};
    use crate::services::tui_o::cutover::{intake_route, test_override, with_boot_channels};
    let boot = test_override::force_channels(&[(parent.get(), kind)]);
    let root = crate::config::runtime_root().unwrap();
    let ids = [parent.get(), thread.get()];
    let (store, era) = crate::services::hosted_launch::o_store_for_test(&root, &ids);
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
            && with_boot_channels(|boot| {
                boot.and_then(|boot| boot.child(id))
                    .and_then(Result::ok)
                    .is_some_and(|child| child.candidate.confirm_store_for_test())
            })
    });
    let writer = crate::services::hosted_launch::force_writer_accepts(Some(true));
    let admission = force_for_test(Admission::new(
        true,
        Some(root.join("hosted/admission-off")),
    ));
    (admission, writer, intake, boot)
}

pub use crate::services::chat::test_fixtures::fingerprint;

pub fn tree_fingerprint(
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

#[cfg(unix)]
pub struct ReadyGatewayForTests {
    server: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl Drop for ReadyGatewayForTests {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[cfg(unix)]
pub async fn gateway_ready_for_tests(
    shared: &super::SharedData,
    channels: &[u64],
) -> ReadyGatewayForTests {
    use crate::services::chat::terminal::relay_e2e::discord_mock;

    let state = discord_mock::DiscordMockState::new();
    for channel in channels {
        state.allow_channel(*channel);
    }
    let (proxy, gateway, server) = discord_mock::start(state).await;
    let context = discord_mock::serenity_context(proxy, gateway).await;
    assert!(
        shared
            .http
            .gateway
            .set(bot_http::connection(context))
            .is_ok()
    );
    assert!(
        shared
            .http
            .cached_bot_token
            .set("test-token".to_string())
            .is_ok()
    );
    ReadyGatewayForTests { server }
}

#[must_use]
pub fn isolated_runtime_root() -> crate::config::TestRuntimeRootGuard {
    crate::config::TestRuntimeRootGuard::new()
}

pub fn queued_for_process(message_id: u64) -> Intervention {
    queued_at_generation(
        message_id,
        crate::services::chat::runtime_store::process_generation(),
    )
}

pub fn queued_at_generation(message_id: u64, generation: u64) -> Intervention {
    Intervention {
        queued_generation: generation,
        source_message_queued_generations: Vec::new(),
        merge_consecutive: false,
        ..crate::services::turn_orchestrator::queued_head::root_test_support::human(
            message_id,
            7,
            &format!("queued behind orphan token {message_id}"),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub enum FollowUp {
    FinishOwned,
    FinishCancelled,
    Finish,
    FinishIfMatches,
    FinishEpisode,
    ClearRecoveryMarker,
    ClearChannel,
}

impl FollowUp {
    pub const ALL: [Self; 7] = [
        Self::FinishOwned,
        Self::FinishCancelled,
        Self::Finish,
        Self::FinishIfMatches,
        Self::FinishEpisode,
        Self::ClearRecoveryMarker,
        Self::ClearChannel,
    ];

    pub fn needs_live_turn(self) -> bool {
        matches!(
            self,
            Self::FinishCancelled | Self::FinishIfMatches | Self::FinishEpisode
        )
    }

    pub fn run<'a>(
        self,
        shared: &'a SharedData,
        provider: &'a ProviderKind,
        channel: ChannelId,
        message: MessageId,
        nonce: Option<String>,
    ) -> Pin<Box<dyn Future<Output = ()> + 'a>> {
        use crate::services::chat;
        Box::pin(async move {
            match self {
                Self::FinishOwned => {
                    let peek = chat::MailboxLookup::Peek;
                    chat::mailbox_finish_judged_turn(shared, provider, channel, None, peek).await;
                }
                Self::FinishCancelled => {
                    chat::mailbox_finish_cancelled_turn(shared, channel).await;
                }
                Self::Finish => {
                    chat::mailbox_finish_turn(shared, provider, channel).await;
                }
                Self::FinishIfMatches => {
                    chat::mailbox_finish_turn_if_matches(shared, provider, channel, message).await;
                }
                Self::FinishEpisode => {
                    chat::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
                        shared,
                        provider,
                        channel,
                        message,
                        nonce,
                        std::time::Instant::now(),
                        None,
                    )
                    .await;
                }
                Self::ClearRecoveryMarker => {
                    chat::mailbox_clear_recovery_marker(shared, channel).await;
                }
                Self::ClearChannel => {
                    chat::mailbox_clear_channel(shared, provider, channel).await;
                }
            }
        })
    }
}

pub async fn seed_runtime_session(shared: &Arc<SharedData>, channel: ChannelId) {
    shared.core.lock().await.sessions.insert(
        channel,
        crate::services::chat::DiscordSession {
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
            born_generation: crate::services::chat::runtime_store::process_generation(),
        },
    );
}

pub struct HostingConfig;

impl HostingConfig {
    pub fn tui(providers: &[&str]) -> Self {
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

#[cfg(unix)]
pub mod observation {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::SharedData;
    use crate::services::chat::host_teardown_gate::test_support::nameless_turn;
    use serde_json::Value;
    use std::{sync::Arc, time::Duration};
    use tokio::{runtime::Runtime, sync::oneshot};
    pub fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap()
    }

    #[cfg(test)]
    pub struct WaitingInput(super::super::HealthRegistry, ChannelId);

    #[cfg(test)]
    impl WaitingInput {
        pub async fn enqueue(channel: u64) -> Self {
            use crate::domain::provider::ProviderKind;
            use crate::services::chat::{
                self,
                input::start::provider_dispatch::owner_input::acp_input::hold,
                queue::input_owner::{
                    admission::{Admission, AdmissionTicket, admit},
                    drive::{Drive, wake},
                },
            };
            use crate::services::turn_orchestrator::test_support::queue_item;
            use crate::test_support::wait::{WAIT_CAP, await_within};
            let registry = chat::outbound::registry::new_registry();
            let mut shared = chat::make_shared_data_for_tests();
            let provider = ProviderKind::Antigravity;
            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
            registry
                .register(provider.as_str().to_string(), shared.clone())
                .await;
            let id = ChannelId::new(channel);
            let mailbox = shared.mailbox(id);
            let persistence = chat::queue_dispatch::persistence_context(&shared, &provider, id);
            mailbox.v2_ensure_channel(&persistence, id).await.unwrap();
            let input = queue_item(channel, 7123, 7, 1, "follow up");
            assert!(matches!(
                admit(&mailbox, &input, AdmissionTicket::new()).await,
                Admission::Accepted(_)
            ));
            let settled = Arc::new(tokio::sync::Notify::new());
            let done = settled.clone();
            wake(Arc::new(Drive {
                channel,
                mailbox: mailbox.clone(),
                shutdown: None,
                notice: None,
                handoff: Arc::new(move |front| {
                    let mailbox = mailbox.clone();
                    Box::pin(async move { hold(&mailbox, front, None, false).await })
                }),
                settled: Some(Arc::new(move || {
                    done.notify_one();
                    Box::pin(async {})
                })),
            }));
            await_within(settled.notified(), WAIT_CAP).await;

            Self(registry, id)
        }

        pub async fn wait_until_active(&self) {
            use crate::test_support::wait::{WAIT_CAP, await_within};
            await_within(
                async {
                    loop {
                        let snapshot = super::super::build_health_snapshot(&self.0).await;
                        let json = serde_json::to_value(snapshot).unwrap();
                        if mailbox(&json, "antigravity", self.1)
                            .is_some_and(|row| row["agent_turn_status"] == "active")
                        {
                            return;
                        }
                        tokio::task::yield_now().await;
                    }
                },
                WAIT_CAP,
            )
            .await;
        }

        pub async fn check(&self, busy: bool) {
            let id = self.1;
            let channel = id.get();
            let provider = crate::domain::provider::ProviderKind::Antigravity.as_str();
            let snapshot = super::super::build_health_snapshot(&self.0).await;
            let json = serde_json::to_value(&snapshot).unwrap();
            let mailbox = mailbox(&json, provider, id).unwrap();
            assert_eq!(mailbox["queue_depth"], 1);
            assert_eq!(
                mailbox["agent_turn_status"],
                if busy { "active" } else { "idle" }
            );
            assert_eq!(mailbox["relay_stall_state"] == "queue_blocked", !busy);
            let ops = snapshot.ops_sample(&crate::config::runtime_config(), 0, Vec::new());
            assert_eq!(
                ops.blocked
                    .contains_key(&(provider.into(), channel.to_string())),
                !busy
            );
        }
    }

    pub fn parked_runtime() -> Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    pub fn parked_turn(parked: &Runtime, shared: &Arc<SharedData>, channel: ChannelId) {
        parked.block_on(nameless_turn(shared, channel));
    }

    pub struct Driver {
        stop: Option<oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<Runtime>>,
    }

    impl Driver {
        pub fn answer_from(parked: Runtime, after: Duration) -> Self {
            let (stop, stopped) = oneshot::channel::<()>();
            let thread = std::thread::spawn(move || {
                std::thread::sleep(after);
                parked.block_on(async move {
                    let _ = stopped.await;
                });
                parked
            });
            Self {
                stop: Some(stop),
                thread: Some(thread),
            }
        }
    }

    impl Drop for Driver {
        fn drop(&mut self) {
            if let Some(stop) = self.stop.take() {
                let _ = stop.send(());
            }
            if let Some(thread) = self.thread.take() {
                drop(thread.join());
            }
        }
    }

    pub fn mailbox<'a>(json: &'a Value, provider: &str, channel: ChannelId) -> Option<&'a Value> {
        json["mailboxes"]
            .as_array()?
            .iter()
            .find(|entry| entry["provider"] == provider && entry["channel_id"] == channel.get())
    }

    pub fn read_failures(json: &Value) -> Vec<(String, u64, String)> {
        json["mailbox_observation_failures"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|failure| {
                assert_eq!(failure["observation_failure"], "unreachable");
                (
                    failure["provider"].as_str().unwrap().to_string(),
                    failure["channel_id"].as_u64().unwrap(),
                    failure["read"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    pub fn reasons(json: &Value) -> Vec<String> {
        json["degraded_reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|reason| reason.as_str().map(str::to_string))
            .collect()
    }
}
