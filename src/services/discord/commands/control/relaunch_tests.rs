//! A fast change on a local Claude TUI, applied by restarting it on its own session, through the
//! turn-start consumer and the launch that follows.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use poise::serenity_prelude::ChannelId;
use serde_json::Value;

use super::*;
use crate::config::TestEnvVarGuard;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::admin_host_guard::tests::{Recorder, api_child};
use crate::services::discord::host_defer_gate::tests::{Case, map_channel, postgres};
use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key};
use crate::services::provider_teardown::test_support::{FakeTmux, cleared};
use crate::services::tmux_common as tc;

const SESSION: &str = "64860000-0000-4000-8000-000000000001";

/// A channel whose live tmux pane runs `kind` on `SESSION` under the `work` account, with a legacy
/// sessions row, a saved fast setting and its pending change.
struct Fixture {
    shared: Arc<SharedData>,
    channel: ChannelId,
    name: String,
    cwd: tempfile::TempDir,
    tmux: FakeTmux,
    discord: Recorder,
    _api: Recorder,
    /// The agent a turn on the channel runs as, as its provider context names it.
    agent: Option<&'static str>,
    _hosting: HostingConfig,
    _account: (TestEnvVarGuard, tempfile::TempDir, PathBuf),
    _db: crate::db::auto_queue::test_support::TestPostgresDb,
}

/// Claude channels on the hosted TUI driver for the fixture's life.
struct HostingConfig;

impl HostingConfig {
    fn tui() -> Self {
        let mut config = crate::config::Config::default();
        let claude = crate::config::ProviderConfig {
            tui_hosting: Some(true),
            ..Default::default()
        };
        config.providers.insert("claude".into(), claude);
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        Self
    }
}

impl Drop for HostingConfig {
    fn drop(&mut self) {
        let default = crate::config::Config::default();
        crate::services::provider_hosting::install_provider_hosting_config(&default);
    }
}

impl Fixture {
    async fn new(n: u64, kind: RuntimeHandoffKind) -> Self {
        let account = crate::services::claude::herdr_return::tests::claude_account("work");
        let provider = ProviderKind::Claude;
        let channel = ChannelId::new(1_486_486_000_000_000_000 + n);
        let channel_name = format!("i6486-relaunch-{n}");
        let name = provider.build_tmux_session_name(&channel_name);
        let tmux = FakeTmux::install(&name);
        tmux.become_missing_after_kill();
        let (db, pool) = postgres().await;
        let shared = shared_on(&pool).await;
        let api = Recorder::start().await;
        crate::services::discord::internal_api::init(api.port, None);
        let discord = Recorder::start().await;
        map_channel(&shared, channel, &channel_name).await;
        let cwd = tempfile::tempdir().unwrap();
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.session_id = Some(SESSION.to_string());
        session.current_path = Some(cwd.path().to_str().unwrap().to_string());
        drop(core);
        let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
            cwd.path(),
            SESSION,
            Some(&account.2),
        )
        .unwrap();
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        tc::write_tmux_runtime_kind_marker(&name, kind).unwrap();
        tc::write_tmux_session_auth_profile(&name, "work").unwrap();
        tc::write_claude_session_auth(&name, SESSION, "work").unwrap();
        Case::Stored(Stored::Legacy)
            .seed(&pool, &channel_key(&shared, &name), &name, channel.get())
            .await;
        let key = super::super::config::fast_mode_reset_pending_key(channel, &provider);
        shared.overrides.fast_mode_session_reset_pending.insert(key);
        let fast = channel.get().to_string();
        shared
            .settings
            .write()
            .await
            .channel_fast_modes
            .insert(fast, true);
        tmux.take_calls();
        Self {
            shared,
            channel,
            name,
            cwd,
            tmux,
            discord,
            _api: api,
            agent: None,
            _hosting: HostingConfig::tui(),
            _account: account,
            _db: db,
        }
    }

    async fn consume(&self) -> Option<ManagedReset> {
        self.consume_on(self.channel).await
    }

    /// A turn start on `channel`, whose fast setting is the fixture channel's.
    async fn consume_on(&self, channel: ChannelId) -> Option<ManagedReset> {
        let http = &self.discord.http;
        let provider = &ProviderKind::Claude;
        reset_provider_session_if_pending(http, &self.shared, provider, channel, self.channel).await
    }

    /// The provider context a turn on `channel` runs its launch under.
    fn context(
        &self,
        channel: ChannelId,
    ) -> crate::services::provider_cli::ProviderExecutionContext {
        crate::services::provider_cli::ProviderExecutionContext {
            provider: "claude".to_string(),
            agent_id: self.agent.map(str::to_string),
            channel_id: Some(channel.get().to_string()),
            ..Default::default()
        }
    }

    /// The real streaming entry with fast mode on and `model`, as `launch_fast`.
    fn launch(
        &self,
        channel: ChannelId,
        name: &str,
        session: &str,
        model: Option<&str>,
    ) -> (Vec<String>, Value) {
        let (args, settings, _) = self.launch_with(channel, name, session, model, None);
        (args, settings)
    }

    /// As `launch`, with `effort` too; also the effort variable the CLI saw, `-` when unset.
    fn launch_with(
        &self,
        channel: ChannelId,
        name: &str,
        session: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> (Vec<String>, Value, String) {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = tempfile::tempdir().unwrap();
        let (claude, argv) = (bin.path().join("claude"), bin.path().join("argv"));
        let (settings, env) = (bin.path().join("settings.json"), bin.path().join("env"));
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"${{CLAUDE_CODE_EFFORT_LEVEL--}}\" > '{}'\nprintf '%s\\n' \"$@\" > '{argv}.tmp'\nwhile [ $# -gt 0 ]; do [ \"$1\" = --settings ] && cp \"$2\" '{}'; shift; done\nmv '{argv}.tmp' '{argv}'\n",
            env.display(),
            settings.display(),
            argv = argv.display()
        );
        std::fs::write(&claude, script).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let set = TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _cli = set("AGENTDESK_CLAUDE_PATH", &claude);
        self.tmux.enable_fixture_launch();
        crate::services::platform::tmux::mark_available_from_live_session();
        let _hooks = crate::services::claude_tui::hook_server::publish_hook_endpoint(
            "http://127.0.0.1:9".to_string(),
        );
        let cancel = Arc::new(CancelToken::new());
        let (cwd, context) = (self.cwd.path().to_str().unwrap(), self.context(channel));
        std::thread::scope(|scope| {
            let (token, clearance) = (cancel.clone(), cleared(name));
            let turn = scope.spawn(move || {
                crate::services::platform::with_provider_execution_context(context, || {
                    let (tx, _rx) = std::sync::mpsc::channel();
                    crate::services::claude::execute_command_streaming(
                        "hello",
                        Some(session),
                        cwd,
                        tx,
                        None,
                        None,
                        Some(token),
                        Some(name),
                        Some(&clearance),
                        Some(channel.get()),
                        None,
                        model,
                        Some(true),
                        effort,
                        None,
                        0,
                        None,
                        None,
                    )
                })
            });
            let deadline = Instant::now() + Duration::from_secs(60);
            while !argv.exists() && !turn.is_finished() {
                assert!(Instant::now() < deadline, "the relaunch never ran its CLI");
                std::thread::sleep(Duration::from_millis(50));
            }
            cancel.cancelled.store(true, Ordering::SeqCst);
            let _ = turn.join().unwrap();
        });
        let args = std::fs::read_to_string(&argv).expect("the CLI ran");
        let settings = std::fs::read(&settings).expect("the CLI got a settings file");
        let args = args.lines().map(str::to_string).collect();
        let env = std::fs::read_to_string(&env).expect("the CLI saw its environment");
        (args, serde_json::from_slice(&settings).unwrap(), env)
    }

    fn pending(&self) -> bool {
        let pending = super::super::config::fast_mode_reset_pending_for_provider;
        pending(&self.shared, self.channel, &ProviderKind::Claude)
    }

    /// One tmux turn on the channel's session; with `argv` it runs until the launched CLI wrote its
    /// arguments there, then is cancelled.
    fn turn(&self, argv: Option<&Path>) -> Result<(), String> {
        let cancel = Arc::new(CancelToken::new());
        let (cwd, name, channel) = (self.cwd.path().to_str().unwrap(), &self.name, self.channel);
        let context = self.context(channel);
        std::thread::scope(|scope| {
            let (token, clearance) = (cancel.clone(), cleared(name));
            let turn = scope.spawn(move || {
                crate::services::platform::with_provider_execution_context(context, || {
                    let turn = crate::services::claude::tmux_tui_turn_for_tests;
                    turn(cwd, Some(SESSION), token, name, &clearance, channel.get())
                })
            });
            if let Some(argv) = argv {
                let deadline = Instant::now() + Duration::from_secs(60);
                while !argv.exists() && !turn.is_finished() {
                    assert!(Instant::now() < deadline, "the relaunch never ran its CLI");
                    std::thread::sleep(Duration::from_millis(50));
                }
                cancel.cancelled.store(true, Ordering::SeqCst);
            }
            turn.join().unwrap()
        })
    }
}

#[path = "relaunch_model_tests.rs"]
mod model_tests;

#[path = "relaunch_effort_restart_tests.rs"]
mod restart_tests;
