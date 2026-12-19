use super::super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{
    self,
    health::{self as turn_deliver, HealthRegistry, HumanInputDelivery, HumanInputRequest},
    turn_presence::activity::tests as activity,
};
use poise::serenity_prelude::ChannelId;
use std::io::Write;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

async fn runtime(
    pool: sqlx::PgPool,
    api_port: u16,
    ctx: &serenity::Context,
    channels: &[u64],
    workspace: &std::path::Path,
    provider: &ProviderKind,
) -> (Arc<discord::SharedData>, HealthRegistry) {
    let mut shared = discord::make_shared_data_for_tests_with_storage(Some(pool));
    Arc::get_mut(&mut shared).unwrap().api_port = api_port;
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    shared.http.cached_serenity_ctx.set(ctx.clone()).unwrap();
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    {
        let mut settings = shared.settings.write().await;
        settings.provider = provider.clone();
        settings.owner_user_id = Some(100);
        settings.allowed_user_ids = vec![200];
        settings.allowed_channel_ids = channels.to_vec();
    }
    for id in channels {
        let channel = ChannelId::new(*id);
        discord::host_defer_gate::tests::map_channel(&shared, channel, &format!("s1-entry-{id}"))
            .await;
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.current_path = Some(workspace.display().to_string());
        session.session_id = Some("s1-provider-session".into());
    }
    let registry = HealthRegistry::new();
    registry
        .register(provider.as_str().into(), shared.clone())
        .await;
    (shared, registry)
}
fn request(channel: ChannelId) -> HumanInputRequest {
    request_for(channel, ProviderKind::Claude)
}
fn request_for(channel: ChannelId, provider: ProviderKind) -> HumanInputRequest {
    HumanInputRequest {
        channel_id: channel,
        provider,
        text: "human input".into(),
        author_id: 200,
        source: "test".into(),
        metadata: Some(serde_json::json!({"silent":true})),
        channel_name_hint: None,
    }
}
type DriverProbe = (
    tokio::sync::oneshot::Receiver<std::thread::ThreadId>,
    std::sync::mpsc::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
    Arc<AtomicUsize>,
);
fn arm(channel: u64) -> DriverProbe {
    let (entered, receiver) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    assert!(
        provider_dispatch::INPUT_EFFECT_PROBE
            .lock()
            .unwrap()
            .replace(provider_dispatch::InputEffectProbe {
                channel,
                entered,
                release: wait,
                terminal_before_release: false
            })
            .is_none()
    );
    let (completed, completion) = tokio::sync::oneshot::channel();
    assert!(
        discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap()
            .replace((ChannelId::new(channel), completed))
            .is_none()
    );
    let extra = Arc::new(AtomicUsize::new(0));
    let count = extra.clone();
    assert!(
        provider_dispatch::CLAUDE_LEGACY_PROBE
            .lock()
            .unwrap()
            .replace((
                channel,
                Box::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                    Err("duplicate selected driver".into())
                })
            ))
            .is_none()
    );
    (receiver, release, completion, extra)
}
#[tokio::test(flavor = "current_thread")]
async fn s1_real_missing_namespace_reaches_selected_tmux_start_pg() {
    if !discord::admin_host_guard::tests::api_child(concat!(
        "services::discord::router::message_handler::session_strategy_lifecycle_tests::s1_entry_tests::",
        "s1_real_missing_namespace_reaches_selected_tmux_start_pg"
    )) {
        return;
    }
    use crate::services::platform::tmux::session_inventory::{
        self as inventory, EmptyReason, Inventory,
        test_support::{self as inventory_tests, ChannelNamespace, ChannelProbeTrace},
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _injection = injection_off();
    // TUI bindings outside the writer selection hold their bodies, so these Legacy turns read the
    // process-wide empty list instead.
    let _legacy = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
        std::ffi::OsStr::new("[]"),
    );
    let root = tempfile::tempdir().unwrap();
    let _binding = activity::BindingRoot::enter(root.path());
    // tmux reports the realpath of TMUX_TMPDIR (macOS /var -> /private/var); match it.
    let _namespace = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "TMUX_TMPDIR",
        &root.path().canonicalize().unwrap(),
    );
    let api = discord::admin_host_guard::tests::Recorder::start().await;
    discord::internal_api::init(api.port, None);
    let mock = discord_mock::DiscordMockState::new();
    for id in [69_184_201, 69_184_202, 69_184_203, 69_184_204] {
        mock.allow_channel(id);
    }
    let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let ids = [69_184_201, 69_184_202, 69_184_203, 69_184_204];
    let (shared, registry) = runtime(
        pool.clone(),
        api.port,
        &ctx,
        &ids,
        root.path(),
        &ProviderKind::Claude,
    )
    .await;
    let provider = ProviderKind::Claude;
    let agents: Vec<_> = ids.iter().enumerate().map(|(i,id)| serde_json::json!({
        "id":format!("fixture{i}"), "name":format!("fixture{i}"), "provider":"claude",
        "channels":{"claude":{"id":id.to_string(),"name":format!("s1-entry-{id}"),"runtime":"tui"}}
    })).collect();
    let config: crate::config::Config = serde_json::from_value(
        serde_json::json!({"server":{},"agents":agents,"tui_o":{"turn":{"all_owned":false}}}),
    )
    .unwrap();
    crate::config_live_reload::install(config.clone());
    crate::services::tui_o::channel_policy::install(&config).unwrap();
    let path = crate::runtime_layout::config_file_path(&crate::config::runtime_root().unwrap());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
    for (index, explicit) in [true, false, true, true].into_iter().enumerate() {
        let channel = ChannelId::new(ids[index]);
        shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .channel_name = None;
        let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
        let socket = root.path().join(format!("explicit-{channel}"));
        let namespace = explicit.then(|| ChannelNamespace::new(channel.get(), socket.clone()));
        let probe = ChannelProbeTrace::new(channel.get());
        let mut unrelated = None;
        if index == 2 {
            drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        } else if index == 3 {
            let other_name = format!("unrelated-{channel}");
            shared
                .tmux_watchers
                .restore_owner_channel_for_tmux_session(&other_name, ChannelId::new(99_000_001));
            let lifetime = SessionLifetime::new(root.path(), channel.get() + 10_000);
            let output = namespace
                .as_ref()
                .unwrap()
                .start_command()
                .args(["new-session", "-d", "-s", &other_name, &lifetime.command])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            unrelated = Some(lifetime);
        }
        let first = inventory::observe_inventory(channel.get());
        let reported = match &first.inventory {
            Inventory::Empty(EmptyReason::MissingSocket(path)) if index < 2 => {
                assert!(!path.exists());
                path.clone()
            }
            Inventory::Empty(EmptyReason::NoServer(path)) if index == 2 => {
                assert!(path.exists());
                path.clone()
            }
            Inventory::Sessions(names) if index == 3 => {
                assert_eq!(names, &[format!("unrelated-{channel}")]);
                socket.clone()
            }
            _ => panic!("unexpected namespace control: {first:?}"),
        };
        let read =
            discord::turn_presence::activity::activity_now(&shared, &provider, channel).await;
        assert_eq!(
            read.activity,
            discord::turn_presence::activity::Activity::Idle,
            "{read:?}"
        );
        assert!(probe.calls() >= 2);
        assert_eq!(reported.exists(), index >= 2, "probe changed the namespace");
        let mut command = namespace.as_ref().map_or_else(
            inventory_tests::production_start_command,
            ChannelNamespace::start_command,
        );
        inventory_tests::assert_same_start_context(
            &first,
            &command,
            explicit.then_some(socket.clone()),
        );
        let name = provider.build_tmux_session_name(&format!("s1-entry-{channel}"));
        let mut lifetime = SessionLifetime::new(root.path(), channel.get());
        let command_text = lifetime.command.clone();
        let (release_driver, wait_driver) = std::sync::mpsc::channel();
        let expected = name.clone();
        let observed = first.clone();
        let selected_socket = explicit.then(|| reported.clone());
        let selected_path = reported.clone();
        let (sent, ran) = tokio::sync::oneshot::channel();
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        *provider_dispatch::CLAUDE_LEGACY_PROBE.lock().unwrap() = Some((
            channel.get(),
            Box::new(move || {
                let actual =
                    discord::inflight::load_inflight_state(&ProviderKind::Claude, channel.get())
                        .expect("selected driver has its actual inflight row");
                assert_eq!(
                    actual.tmux_session_name.as_deref(),
                    Some(expected.as_str()),
                    "observation and actual start chose different targets"
                );
                crate::services::claude_tui::submission_fence::before_first_payload()?;
                inventory_tests::assert_same_start_context(&observed, &command, selected_socket);
                assert_eq!(
                    selected_path.exists(),
                    index >= 2,
                    "probe changed socket before execution"
                );
                command.args(["new-session", "-d", "-s", &expected, &command_text]);
                let output = command.output().map_err(|e| e.to_string())?;
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                calls.fetch_add(1, Ordering::SeqCst);
                let _ = sent.send(());
                let _ = wait_driver.recv_timeout(Duration::from_secs(30));
                Err("selected fixture driver completed".into())
            }),
        ));
        let (complete, completion) = tokio::sync::oneshot::channel();
        *discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap() = Some((channel, complete));
        let delivery = turn_deliver::deliver_human_input(&registry, request(channel))
            .await
            .unwrap();
        assert!(
            matches!(delivery, HumanInputDelivery::Started { .. }),
            "{delivery:?}"
        );
        tokio::time::timeout(Duration::from_secs(20), ran)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(reported.exists());
        assert!(
            discord::mailbox_snapshot(&shared, channel)
                .await
                .intervention_queue
                .is_empty()
        );
        lifetime.release();
        release_driver.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(20), completion)
            .await
            .unwrap()
            .unwrap();
        if let Some(other) = &mut unrelated {
            other.release();
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            while !matches!(
                inventory::observe_inventory(channel.get()).inventory,
                Inventory::Empty(_)
            ) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("fixture tmux must exit after its short-lived command");
        eprintln!(
            "S1_REAL_START explicit={explicit} name={name} socket={} uid={} io={} skip=0",
            reported.display(),
            unsafe { libc::geteuid() },
            count.load(Ordering::SeqCst)
        );
        tokio::time::timeout(Duration::from_secs(20), async {
            while discord::inflight::load_inflight_state(&provider, channel.get()).is_some()
                || discord::mailbox_snapshot(&shared, channel)
                    .await
                    .cancel_token
                    .is_some()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        if reported.exists() {
            use std::os::unix::fs::FileTypeExt;
            assert!(
                std::fs::symlink_metadata(&reported)
                    .unwrap()
                    .file_type()
                    .is_socket()
            );
            std::fs::remove_file(&reported).unwrap();
        }
        std::fs::write(&reported, "ordinary file, not a tmux socket").unwrap();
        let before = probe.calls();
        let failure = inventory::observe_inventory(channel.get());
        let (mut entered, release, completion, extra) = arm(channel.get());
        let held = turn_deliver::deliver_human_input(&registry, request(channel))
            .await
            .unwrap();
        assert!(
            matches!(held, HumanInputDelivery::Queued {ref reason,..} if reason == turn_deliver::ExternalHold::Unknown.reason()),
            "{held:?}"
        );
        assert!(probe.calls() > before);
        assert!(matches!(failure.inventory, Inventory::ProbeFailed(_)));
        assert!(matches!(
            entered.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(extra.load(Ordering::SeqCst), 0);
        assert!(discord::inflight::load_inflight_state(&provider, channel.get()).is_none());
        let snapshot = discord::mailbox_snapshot(&shared, channel).await;
        assert!(snapshot.cancel_token.is_none());
        assert_eq!(snapshot.intervention_queue.len(), 1);
        assert!(reported.is_file(), "probe changed the failing path");
        provider_dispatch::INPUT_EFFECT_PROBE.lock().unwrap().take();
        provider_dispatch::CLAUDE_LEGACY_PROBE
            .lock()
            .unwrap()
            .take();
        discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE
            .lock()
            .unwrap()
            .take();
        drop(release);
        drop(completion);
        let persistence = discord::queue_persistence_context(&shared, &provider, channel);
        shared
            .mailbox(channel)
            .replace_queue(vec![], persistence)
            .await;
        std::fs::remove_file(&reported).unwrap();
        eprintln!(
            "S1_REAL_PROBE_FAILURE case={index} selected_io=0 queue=1 probe_calls={} skip=0",
            probe.calls() - before
        );
        shared.mailboxes.remove_fixture_for_test(channel);
    }
    server.abort();
    let _ = server.await;
    pool.close().await;
    db.drop().await;
}

struct SessionLifetime {
    fifo: std::path::PathBuf,
    command: String,
    released: bool,
}
impl SessionLifetime {
    fn new(root: &std::path::Path, id: u64) -> Self {
        let fifo = root.join(format!("lifetime-{id}.fifo"));
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let read = format!(
            "read adk_fixture_line < {}",
            crate::services::process::shell_escape(fifo.to_str().unwrap())
        );
        let command = format!(
            "/bin/sh -c {}",
            crate::services::process::shell_escape(&read)
        );
        Self {
            fifo,
            command,
            released: false,
        }
    }
    fn release(&mut self) {
        if self.released {
            return;
        }
        use std::os::unix::fs::OpenOptionsExt;
        for _ in 0..300 {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.fifo)
            {
                let _ = file.write_all(b"done\n");
                self.released = true;
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for SessionLifetime {
    fn drop(&mut self) {
        self.release();
    }
}

fn injection_off() -> [crate::config::TestEnvVarGuard; 2] {
    let set = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock;
    [
        set("ADK_BUSY_INJECT", std::ffi::OsStr::new("0")),
        set("ADK_QUEUED_HEAD_INJECT", std::ffi::OsStr::new("0")),
    ]
}
