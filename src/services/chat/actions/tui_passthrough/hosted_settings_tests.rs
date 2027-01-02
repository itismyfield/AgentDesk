#![cfg(unix)]

use crate::services::session_host::{self, HostKind, registry::session_core_rig_tests::FakeCore};
use std::sync::Arc;
use std::time::Duration;

use crate::domain::ids::ChannelId;
use serde_json::json;

use super::effort_capability::DEFAULT_EFFORT;
use super::tui_effort::effort_save_notice;
use super::{tui_compact, tui_hosted_settings};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::host_defer_gate::tests::map_channel;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::claude_tui::hook_bundle::statusline;
use crate::services::session_host::session_fixture_tests::{KEY, NODE, PANE, SessionFixture};
use crate::test_support::wait::{WAIT_CAP, await_within};

const CHANNEL: u64 = 7_940_001;

async fn short_wait<F: Future>(command: F) -> F::Output {
    tui_hosted_settings::COMMAND_WAIT
        .scope(Duration::from_millis(250), command)
        .await
}

#[tokio::test]
async fn hosted_settings_wait_is_scoped_to_the_command() {
    use super::tui_hosted_settings::command_wait;
    let default = Duration::from_secs(45);
    assert_eq!(command_wait(), default);
    short_wait(async {
        assert_eq!(command_wait(), Duration::from_millis(250));
        let concurrent = tokio::spawn(async { command_wait() });
        assert_eq!(concurrent.await.unwrap(), default);
        assert_eq!(command_wait(), Duration::from_millis(250));
    })
    .await;
    assert_eq!(command_wait(), default);
}

fn native() -> &'static str {
    static NATIVE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NATIVE.get_or_init(|| uuid::Uuid::new_v4().to_string())
}
const NEXT_STEP: &str = "같은 명령을 다시 실행해 주세요.";
fn configured_endpoint() -> crate::services::hosted_launch::HostedLaunchEndpoint {
    use crate::config::session_hosts;
    let endpoint = session_hosts::core_endpoint(CHANNEL).unwrap();
    crate::services::turn_host::launch_endpoint(endpoint)
}

struct Fixture {
    shared: Arc<SharedData>,
    record: std::path::PathBuf,
    logical: String,
    execution: HostedExecution,
    db: crate::db::test_postgres_db::TestPostgresDb,
    source_root: tempfile::TempDir,
    _claude_home: tempfile::TempDir,
}

impl Fixture {
    async fn new(rig: &SessionFixture, state: HostedState) -> Self {
        Self::for_provider(rig, state, ProviderKind::Claude).await
    }

    async fn for_provider(
        rig: &SessionFixture,
        state: HostedState,
        provider: ProviderKind,
    ) -> Self {
        let cached = (state == HostedState::Bound).then(native);
        Self::with_session(rig, state, provider, cached, "/work").await
    }

    async fn with_session(
        rig: &SessionFixture,
        state: HostedState,
        provider: ProviderKind,
        cached: Option<&str>,
        cwd: &str,
    ) -> Self {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        map_channel(&shared, ChannelId::new(CHANNEL), "hosted-effort").await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&ChannelId::new(CHANNEL)).unwrap();
            session.session_id = cached.map(String::from);
            session.current_path = Some(cwd.into());
        }
        shared.settings.write().await.agent = Some("settings-agent".into());
        let logical = provider.build_tmux_session_name("hosted-effort");
        std::fs::write(
            session_host::session_temp_path(&logical, "host_kind"),
            "herdr_core",
        )
        .unwrap();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let claude_home = tempfile::tempdir().unwrap();
        std::fs::write(claude_home.path().join("settings.json"), "{}").unwrap();
        let source_root = tempfile::tempdir_in(claude_home.path()).unwrap();
        use crate::services::tui_prompt_dedupe::binding_context::{
            BindingContext, PreparedIncarnation,
        };
        let ctx: BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":provider.as_str(),"created_at":chrono::Utc::now(),"execution_nonce":nonce,
            "tmux_session":logical,"channel_id":CHANNEL,"owner_runtime_root":"test",
            "host":"herdr_core","expected_native_session_id":native(),"launch_mode":"fresh",
            "provider_root":source_root.path()
        }))
        .unwrap();
        PreparedIncarnation::create(ctx).unwrap();
        std::fs::write(
            session_host::session_temp_path(&logical, "spawn_nonce"),
            &nonce,
        )
        .unwrap();
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: CHANNEL.to_string(),
            logical_key: logical.clone(),
            owner_node: NODE.into(),
            runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
        };
        let at = configured_endpoint();
        let mut expected = rig.expected(&nonce);
        expected.binding_provider = provider.as_str().into();
        let execution = HostedExecution {
            ownership: Default::default(),
            launch: None,
            direct: false,
            schema: 1,
            state,
            execution_nonce: nonce.clone(),
            expected: Some(expected),
            location: Some(HostedLocation {
                host: "herdr_core".into(),
                execution_node: at.execution_node,
                endpoint_config_key: at.config_key,
                socket_addr: at.socket_addr,
                named_session: at.session_name,
                pane_id: PANE.into(),
            }),
            source_ref: SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: CHANNEL.to_string(),
                provider: provider.as_str().into(),
                logical_key: logical.clone(),
                execution_nonce: nonce,
                initial_source: None,
                baseline_event_seq: None,
            },
            owner,
        };
        sqlx::query("INSERT INTO agents (id, name) VALUES ('settings-agent','Settings'), ('other-agent','Other')").execute(&pool).await.unwrap();
        let key = crate::services::chat::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &provider,
            &logical,
        );
        sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,agent_id,claude_session_id,hosted_execution) VALUES ($1,$6,'idle','discord_channel',$2,$3,$7,'settings-agent',$4,$5)")
            .bind(key).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(cached).bind(serde_json::to_value(&execution).unwrap()).bind(provider.as_str()).bind(cwd).execute(&pool).await.unwrap();
        let record = statusline::record_path(&statusline::record_dir(), native());
        let _ = std::fs::remove_file(&record);
        let source = source_root.path().join(format!("{}.jsonl", native()));
        crate::services::claude_tui::readiness::test_support::pre_source(&logical, &source);
        Self {
            shared,
            record,
            logical,
            execution,
            db,
            source_root: source_root,
            _claude_home: claude_home,
        }
    }

    async fn bound(
        rig: &SessionFixture,
        core: &FakeCore,
    ) -> (Self, crate::config::session_hosts::ForcedSessionHosts) {
        let mut fx = Self::new(rig, HostedState::Bound).await;
        let pool = fx.shared.pg_pool.as_ref().unwrap();
        let hosts = core.take_over_stored(pool, &mut fx.execution, &[]).await;
        let session = &mut core.world().sessions[0];
        session.cwd = json!("/work");
        session.report("idle");
        (fx, hosts)
    }

    async fn command(&self) -> String {
        self.command_level("high").await
    }

    async fn command_level(&self, level: &str) -> String {
        await_within(
            effort_save_notice(
                &self.shared,
                "test-token",
                ChannelId::new(CHANNEL),
                &ProviderKind::Claude,
                level,
            ),
            WAIT_CAP,
        )
        .await
    }

    async fn finish(self) {
        let _ = std::fs::remove_file(self.record);
        self.shared.pg_pool.as_ref().unwrap().close().await;
        self.db.drop().await;
    }
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn runtime_with(
    rig: &SessionFixture,
    core_threads: impl Fn() + Send + Sync + 'static,
) -> tokio::runtime::Runtime {
    let socket = rig.socket().to_owned();

    let install = move || {
        std::mem::forget(
            crate::config::session_hosts::force_at_for_test(
                Some(NODE),
                &[(CHANNEL, NODE)],
                &socket,
                Some(KEY),
            )
            .with_screen(),
        );
        std::mem::forget(crate::services::hosted_admission::force_for_test(
            crate::services::hosted_admission::Admission::new(
                true,
                Some(std::env::temp_dir().join("adk-i7940-no-stop")),
            ),
        ));
    };
    install();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || {
            install();
            core_threads();
        })
        .build()
        .unwrap()
}

fn settings_env() -> (
    crate::config::TestEnvVarGuard,
    crate::config::TestEnvVarGuard,
) {
    let node = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        std::ffi::OsStr::new(NODE),
    );
    let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &crate::config::runtime_root().unwrap().join("missing.yaml"),
    );
    (config, node)
}

struct SettingsFixture {
    _hosting: crate::services::chat::status::test_support::HostingConfig,
    _hosts: Option<crate::config::session_hosts::ForcedSessionHosts>,
    _env: (
        crate::config::TestEnvVarGuard,
        crate::config::TestEnvVarGuard,
    ),
    _temp: Option<crate::config::TestEnvVarGuard>,
    _root: crate::config::TestRuntimeRootGuard,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl SettingsFixture {
    fn new(fast: bool) -> Self {
        let lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let root = crate::config::TestRuntimeRootGuard::with_env_lock();
        let temp = fast.then(|| {
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "TMPDIR",
                root.path(),
            )
        });
        let env = settings_env();
        let hosts = (!fast).then(|| {
            crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)])
                .with_screen()
        });
        let hosting = crate::services::chat::status::test_support::HostingConfig::tui(&["claude"]);
        Self {
            _hosting: hosting,
            _hosts: hosts,
            _env: env,
            _temp: temp,
            _root: root,
            _lock: lock,
        }
    }
}

#[test]
fn truthful_failed_fast_save_never_publishes_or_resets_live_pg() {
    use super::fast_mode_save::fast_save_notice;
    use super::provider_settings::update_channel_fast_mode;
    use crate::services::chat::settings::load_bot_settings;

    let settings = SettingsFixture::new(false);
    let rig = SessionFixture::start();
    let core = FakeCore::start(HostKind::HerdrCore);
    let (provider, channel) = (ProviderKind::Claude, ChannelId::new(CHANNEL));
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        let (fx, _hosts) = Fixture::bound(&rig, &core).await;
        let (token, codex, shared) = ("test-token", ProviderKind::Codex, &fx.shared);
        let save_off = || update_channel_fast_mode(shared, token, channel, &codex, false, channel);
        assert!(save_off().await.unwrap());
        let path = fx.record.clone();
        let report = move |enabled: bool| {
            let taken = json!({"session_id": native(), "written_at": now(), "fast_mode": enabled});
            std::fs::write(&path, taken.to_string()).unwrap();
        };
        std::fs::create_dir_all(fx.record.parent().unwrap()).unwrap();
        report(false);
        let config = settings._root.path().join("missing.yaml");
        core.world().on_input = Some(Box::new(move |_| {
            report(true);
            std::fs::write(&config, "[").unwrap();
        }));
        let live = fast_save_notice(shared, token, (42, channel), &provider, async { channel });
        let error = await_within(live, WAIT_CAP).await.unwrap_err();
        assert_eq!(core.world().sessions[0].typed, ["/fast on"]);
        assert!(
            error
                .to_string()
                .contains("지금 세션에 적용했지만 채널 설정을 저장하지 못했어요."),
            "{error}"
        );
        let current = shared.channel_fast_mode_setting(channel).await;
        assert_eq!(current, Some(false));
        assert!(!save_off().await.unwrap());
        let saved = load_bot_settings(token);
        assert!(!saved.channel_fast_modes[&channel.to_string()]);
        assert!(saved.channel_fast_mode_reset_pending.is_empty());
        let discord = crate::services::chat::admin_host_guard::tests::Recorder::start().await;
        let _rest = crate::services::chat::state::test_rest::install(discord.http.clone());
        for target in [&provider, &codex] {
            let reset = super::control::reset_provider_session_if_pending;
            let pending = reset(
                crate::services::chat::outbound::channel::turn_io(&discord.http),
                shared,
                target,
                channel,
                channel,
                None,
            );
            assert!(pending.await.is_none());
        }
        assert!(discord.take().is_empty());
        fx.finish().await;
    });
}

#[test]
fn fast_timeout_keeps_the_default_on_retry_pg() {
    use super::provider_settings::update_channel_fast_mode;
    let _settings = SettingsFixture::new(false);
    let (rig, core) = (
        SessionFixture::start(),
        FakeCore::start(HostKind::HerdrCore),
    );
    let provider = ProviderKind::Claude;
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        let (fx, _hosts) = Fixture::bound(&rig, &core).await;
        let channel = ChannelId::new(CHANNEL);
        let save = || {
            update_channel_fast_mode(&fx.shared, "test-token", channel, &provider, true, channel)
        };
        let file = fx._claude_home.path().join("settings.json");
        let written = file.clone();
        core.world().on_input = Some(Box::new(move |_| {
            std::fs::write(&written, r#"{"fastMode":true}"#).unwrap();
        }));
        std::fs::create_dir_all(fx.record.parent().unwrap()).unwrap();
        for enabled in [false, true] {
            let status = json!({"session_id":native(),"written_at":now(),"fast_mode":enabled});
            std::fs::write(&fx.record, status.to_string()).unwrap();
            let result = await_within(short_wait(save()), WAIT_CAP).await;
            if enabled {
                assert!(!result.unwrap());
            } else {
                assert!(result.unwrap_err().to_string().contains(NEXT_STEP));
            }
            let now: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            assert!(now.get("fastMode").is_none());
        }
        fx.finish().await;
    });
}

#[test]
fn effort_timeout_restores_shared_defaults_before_another_channel_applies_pg() {
    use crate::services::session_host::{LiveSetting, SettingRequest, hosted_run};
    use crate::services::tui_prompt_dedupe::binding_context::{
        PreparedIncarnation, execution_context,
    };
    use std::fs;

    let _settings = SettingsFixture::new(false);
    let (rig, core) = (
        SessionFixture::start(),
        FakeCore::start(HostKind::HerdrCore),
    );
    let provider = ProviderKind::Claude;
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        let (fx, _hosts) = Fixture::bound(&rig, &core).await;
        let other = CHANNEL + 1;
        let mut second = fx.execution.clone();
        let mut ctx = execution_context("claude", &second.execution_nonce).unwrap();
        let logical = provider.build_tmux_session_name("other-effort");
        let id = uuid::Uuid::new_v4().to_string();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        ctx.channel_id = Some(other);
        ctx.tmux_session = logical.clone();
        ctx.execution_nonce = nonce.clone();
        ctx.expected_native_session_id = Some(id.clone());
        PreparedIncarnation::create(ctx).unwrap();
        fs::write(
            session_host::session_temp_path(&logical, "spawn_nonce"),
            &nonce,
        )
        .unwrap();
        let source = fx.source_root.path().join(format!("{id}.jsonl"));
        crate::services::claude_tui::readiness::test_support::pre_source(&logical, &source);
        second.owner.channel_id = other.to_string();
        second.owner.logical_key = logical.clone();
        second.execution_nonce = nonce.clone();
        second.source_ref.channel = other.to_string();
        second.source_ref.logical_key = logical.clone();
        second.source_ref.execution_nonce = nonce.clone();
        second.expected.as_mut().unwrap().binding_nonce = nonce;
        let other_hosts = core.take_over(&mut second, &[]);
        fs::write(
            session_host::session_temp_path(&logical, "host_kind"),
            "herdr_core",
        )
        .unwrap();
        core.world().sessions[1].cwd = json!("/work");
        core.world().sessions[1].report("idle");
        let pane = hosted_run::of(&second).unwrap();
        drop(other_hosts);
        let file = fx._claude_home.path().join("settings.json");
        let defaults =
            |level: &str| json!({"modelSettings":{"m":{"effortLevel":level}}}).to_string();
        fs::write(&file, defaults("medium")).unwrap();
        fs::create_dir_all(fx.record.parent().unwrap()).unwrap();
        let before = json!({"session_id":native(),"written_at":now(),"model":{"id":"m"},
            "effort":{"level":"medium"}});
        fs::write(&fx.record, before.to_string()).unwrap();
        let (sent, start) = tokio::sync::oneshot::channel();
        let mut sent = Some(sent);
        let shared = file.clone();
        let (prior, observed) = tokio::sync::oneshot::channel();
        let mut prior = Some(prior);
        let report = statusline::record_path(&statusline::record_dir(), &id);
        let confirmed = id.clone();
        core.world().on_input = Some(Box::new(move |session| {
            if session.typed.last().unwrap() == "/effort high" {
                fs::write(&shared, defaults("high")).unwrap();
                if let Some(sent) = sent.take() {
                    sent.send(()).unwrap();
                }
            } else {
                let contents = fs::read(&shared).unwrap();
                prior
                    .take()
                    .unwrap()
                    .send(serde_json::from_slice::<serde_json::Value>(&contents).unwrap())
                    .unwrap();
                fs::write(&shared, defaults("low")).unwrap();
                let taken = json!({"session_id":confirmed,"written_at":now(),
                    "model":{"id":"m"},"effort":{"level":"low"}});
                fs::write(&report, taken.to_string()).unwrap();
            }
        }));
        let follow = async {
            start.await.unwrap();
            tokio::task::spawn_blocking(move || {
                let request = SettingRequest {
                    setting: LiveSetting::Effort("low"),
                    channel_model: None,
                    logical_key: &logical,
                    provider_session: &id,
                    current: &|| Ok(()),
                    timeout: Duration::from_secs(2),
                };
                hosted_run::apply_setting(&*pane, &request, || Some(()))
            })
            .await
            .unwrap()
            .unwrap()
        };
        let (notice, _) = await_within(
            async { tokio::join!(short_wait(fx.command()), follow) },
            WAIT_CAP,
        )
        .await;
        assert!(
            notice.contains(NEXT_STEP) && !notice.contains("written_at"),
            "{notice}"
        );
        assert_eq!(
            await_within(observed, WAIT_CAP).await.unwrap()["modelSettings"]["m"]["effortLevel"],
            "medium"
        );
        let read =
            || serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(read()["modelSettings"]["m"]["effortLevel"], "medium");
        let unknown = json!({"session_id":native(),"written_at":now()});
        fs::write(&fx.record, unknown.to_string()).unwrap();
        assert!(short_wait(fx.command()).await.contains(NEXT_STEP));
        assert_eq!(read()["modelSettings"]["m"]["effortLevel"], "medium");
        fs::write(&fx.record, before.to_string()).unwrap();
        let edited = file.clone();
        core.world().on_input = Some(Box::new(move |_| {
            fs::write(&edited, defaults("max")).unwrap();
        }));
        assert!(short_wait(fx.command()).await.contains(NEXT_STEP));
        assert_eq!(read()["modelSettings"]["m"]["effortLevel"], "max");
        let path = fx.record.clone();
        core.world().on_input = Some(Box::new(move |session| {
            assert_eq!(session.typed.last().unwrap(), "/effort medium");
            let mut fresh = before.clone();
            fresh["written_at"] = json!(now());
            fs::write(&path, fresh.to_string()).unwrap();
        }));
        let restored = short_wait(fx.command_level("medium")).await;
        assert!(restored.contains("적용했어요"), "{restored}");
        fx.finish().await;
    });
}

#[test]
fn a_session_core_takes_effort_and_compact_at_rest_pg() {
    use super::channel_settings::NO_CHANGE;
    use super::fast_mode_save::fast_save_notice;
    use crate::services::chat::settings::load_bot_settings;

    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        let _settings = SettingsFixture::new(false);
        let (rig, core) = (SessionFixture::start(), FakeCore::start(kind));
        let configured = CHANNEL.to_string();
        let core_threads = core.thread_installer((NODE, &configured, &ProviderKind::Claude), &[]);
        runtime_with(&rig, core_threads).block_on(async {
            let (fx, _hosts) = Fixture::bound(&rig, &core).await;
            let path = fx.record.clone();
            core.world().on_input = Some(Box::new(move |session| {
                let fast = session.typed.last().is_some_and(|cmd| cmd == "/fast on");
                if !fast && path.exists() {
                    return;
                }
                let taken = json!({"session_id": native(), "written_at": now(),
                    "fast_mode": fast, "model": {"id": if fast { "opus" } else { "haiku" }},
                    "effort": {"level": "high"}});
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, taken.to_string()).unwrap();
            }));
            let told = fx.command().await;
            assert_eq!(told, "추론 강도를 `high`로 적용했어요.", "{kind:?}");
            let again = short_wait(fx.command()).await;
            assert!(
                again.contains(NO_CHANGE) && again.contains("`high`"),
                "{kind:?}: {again}"
            );
            let saved = || {
                load_bot_settings("test-token")
                    .channel_effort_levels
                    .get(&configured)
                    .cloned()
            };
            let reset = fx.command_level(DEFAULT_EFFORT).await;
            assert!(reset.contains("다음 세션부터"), "{kind:?}: {reset}");
            assert_eq!(saved(), None);
            let back = short_wait(fx.command()).await;
            assert_eq!(saved().as_deref(), Some("high"), "{kind:?}: {back}");
            assert!(
                back.contains("저장했어요") && !back.contains(NO_CHANGE),
                "{kind:?}: {back}"
            );
            let (provider, channel) = (ProviderKind::Claude, ChannelId::new(CHANNEL));
            let fast =
                fast_save_notice(&fx.shared, "test-token", (42, channel), &provider, async {
                    channel
                });
            let notice = await_within(fast, WAIT_CAP).await.unwrap();
            assert!(
                notice.contains("`opus`") && notice.contains("바뀌었어요"),
                "{kind:?}: {notice}"
            );
            {
                let session = &mut core.world().sessions[0];
                assert_eq!(
                    std::mem::take(&mut session.typed),
                    ["/effort high", "/fast on"]
                );
                assert_eq!(
                    std::mem::take(&mut session.keys),
                    ["ctrl+s", "enter", "ctrl+s", "enter"]
                );
                session.report("working");
            }

            let compact = tui_compact::notice(&fx.shared, &provider, channel, &fx.logical);
            let rest = async {
                tokio::time::sleep(Duration::from_millis(700)).await;
                let session = &mut core.world().sessions[0];
                assert!(session.typed.is_empty(), "{:?}", session.typed);
                session.report("idle");
            };
            let (told, ()) = tokio::join!(compact, rest);
            assert_eq!(told, "압축을 시작했어요.", "{kind:?}");
            {
                let session = &core.world().sessions[0];
                assert_eq!(session.typed, ["/compact"], "{kind:?}");
                assert_eq!(session.keys, ["ctrl+s", "enter"], "{kind:?}");
            }
            assert!(rig.keys().is_empty());
            fx.finish().await;
        });
    }
}

#[test]
fn compact_waits_for_the_claude_thread_binding_without_a_cached_id_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookup, HostedLookupKey, bind_published_source_pg,
        load_hosted_execution_pg,
    };
    use crate::services::claude_tui::input::compact::Outcome;
    use std::os::unix::fs::MetadataExt;

    let _settings = SettingsFixture::new(false);
    let (rig, core) = (
        SessionFixture::start(),
        FakeCore::start(HostKind::HerdrCore),
    );
    let (provider, channel) = (ProviderKind::Claude, ChannelId::new(CHANNEL));
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        let fx = Fixture::new(&rig, HostedState::Pending).await;
        let mut record = fx.execution.clone();
        let pool = fx.shared.pg_pool.as_ref().unwrap();
        let _hosts = core.take_over_stored(pool, &mut record, &[]).await;
        {
            let session = &mut core.world().sessions[0];
            session.cwd = json!("/work");
            session.report("idle");
        }
        let approved = tui_compact::prepare(&fx.shared, &provider, channel, &fx.logical)
            .await
            .unwrap();
        let (checked, signal) = tokio::sync::oneshot::channel();
        core.world().before_read = Some(Box::new(move || {
            let _ = checked.send(());
        }));
        {
            let order = tui_hosted_settings::Command::begin(&fx.shared, channel).await;
            let send = approved.send(order);
            tokio::pin!(send);
            tokio::select! {
                outcome = &mut send => panic!("before binding: {outcome:?}"),
                seen = await_within(signal, WAIT_CAP) => seen.unwrap(),
            }
            assert!(core.world().sessions[0].typed.is_empty());
            let key = crate::services::chat::adk_session::build_namespaced_session_key(
                &fx.shared.token_hash,
                &provider,
                &fx.logical,
            );
            let HostedLookup::Found(row) =
                load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
            else {
                panic!()
            };
            let source = fx.source_root.path().join(format!("{}.jsonl", native()));
            let terminal = json!({"type":"system","subtype":"turn_duration","sessionId":native()});
            std::fs::write(&source, format!("{terminal}\n")).unwrap();
            let file = source.metadata().unwrap();
            let proof = (native(), source.as_path(), (file.dev(), file.ino()));
            let bound = bind_published_source_pg(
                pool,
                &row,
                &record.owner,
                &record.execution_nonce,
                Some(proof),
            )
            .await
            .unwrap();
            assert_eq!(bound, HostedCasOutcome::Written);
            assert_eq!(send.await, Outcome::Sent);
        }
        assert_eq!(core.world().sessions[0].typed, ["/compact"]);
        fx.finish().await;
    });
}

#[test]
fn codex_compact_before_first_message_after_restart_pg() {
    let (notice, typed, keys) = compact_after_restart(ProviderKind::Codex, Some(native()), "ready");
    assert_eq!(notice, "압축을 시작했어요.");
    assert_eq!(typed, ["/compact"]);
    assert_eq!(keys, ["enter"]);
}

#[test]
fn compact_refusal_after_restart_gives_each_ai_the_same_reason_pg() {
    let number = "실행 중인 세션의 번호를 찾지 못했어요.";
    let cleared = "초기화된 세션이에요.";
    let folder = "세션 작업 폴더가 채널 설정과 달라요.";
    let mut told = Vec::new();
    let mut expected = Vec::new();
    for (provider, saved, state, reason) in [
        (ProviderKind::Codex, None, "ready", number),
        (ProviderKind::Claude, Some(native()), "other-folder", folder),
        (ProviderKind::Codex, Some(native()), "other-folder", folder),
        (ProviderKind::Claude, Some(native()), "cleared", cleared),
        (ProviderKind::Codex, Some(native()), "cleared", cleared),
    ] {
        let name = provider.as_str().to_owned();
        let (notice, typed, keys) = compact_after_restart(provider, saved, state);
        let sent = typed.iter().any(|command| command == "/compact")
            || state != "cleared" && !keys.is_empty();
        told.push((name.clone(), state, notice, sent));
        let notice = format!("/compact를 전달하지 않았어요. {reason}");
        expected.push((name, state, notice, false));
    }
    assert_eq!(told, expected);
}

fn compact_after_restart(
    provider: ProviderKind,
    saved: Option<&str>,
    state: &str,
) -> (String, Vec<String>, Vec<String>) {
    use crate::services::chat::{
        input::test_fixture::StoredRuntime, session_runtime::auto_restore_session_force,
        test_fixtures::recorder::Recorder,
    };

    let settings = SettingsFixture::new(false);
    let _hosting =
        crate::services::chat::status::test_support::HostingConfig::tui(&[provider.as_str()]);
    let workspace = tempfile::tempdir_in(settings._root.path()).unwrap();
    let cwd = workspace.path().to_str().unwrap();
    let rig = SessionFixture::start();
    let core = FakeCore::start(HostKind::HerdrCore);
    let channel = ChannelId::new(CHANNEL);
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        let mut fx =
            Fixture::with_session(&rig, HostedState::Bound, provider.clone(), saved, cwd).await;
        let pool = fx.shared.pg_pool.as_ref().unwrap();
        let _hosts = core.take_over_stored(pool, &mut fx.execution, &[]).await;
        {
            let session = &mut core.world().sessions[0];
            session.cwd = json!(cwd);
            session.report("idle");
        }
        let stored = StoredRuntime::at(settings._root.path());
        Arc::get_mut(&mut fx.shared).unwrap().provider = provider.clone();
        stored.attach(&fx.shared);
        fx.shared = stored.restart(fx.shared).await;
        {
            let mut settings = fx.shared.settings.write().await;
            settings.provider = provider.clone();
            settings.agent = Some("settings-agent".into());
        }
        let discord = Recorder::start_with(Arc::new(|_, path| {
            path.ends_with(&format!("/channels/{CHANNEL}")).then(|| {
                json!({
                    "id": CHANNEL.to_string(), "type": 0, "name": "hosted-effort",
                    "guild_id": "1", "position": 0, "permission_overwrites": []
                })
            })
        }))
        .await;
        auto_restore_session_force(&fx.shared, channel, &turn_io(&discord.http)).await;
        let (_, name) =
            super::config_channel::channel_target(&fx.shared, channel, &provider, None).await;
        let logical = provider.build_tmux_session_name(&name.expect("restored channel"));
        match state {
            "cleared" => {
                let io = turn_io(&discord.http);
                let clear = super::clear_channel_session_state;
                Box::pin(clear(io, &fx.shared, &provider, channel, "/clear"))
                    .await
                    .unwrap();
            }
            "other-folder" => core.world().sessions[0].cwd = json!("/other"),
            _ => {}
        }
        let notice = tui_compact::notice(&fx.shared, &provider, channel, &logical).await;
        fx.finish().await;
        let session = &core.world().sessions[0];
        (notice, session.typed.clone(), session.keys.clone())
    })
}

#[test]
fn compact_targets_only_the_verified_codex_pane_pg() {
    verified_compact(ProviderKind::Codex);
}

#[test]
fn compact_targets_only_the_verified_claude_pane_pg() {
    verified_compact(ProviderKind::Claude);
}

fn verified_compact(provider: ProviderKind) {
    use session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    let _settings = SettingsFixture::new(false);
    let rig = SessionFixture::start();
    let core = FakeCore::start(HostKind::HerdrCore);
    let channel = ChannelId::new(CHANNEL);
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        let fx = Fixture::for_provider(&rig, HostedState::Bound, provider.clone()).await;
        let mut record = fx.execution.clone();
        let pool = fx.shared.pg_pool.as_ref().unwrap();
        let _hosts = core.take_over_stored(pool, &mut record, &[]).await;
        {
            let session = &mut core.world().sessions[0];
            session.cwd = json!("/work");
            session.ask("approval", "Approve?");
        }
        let foreign = tui_compact::notice(&fx.shared, &provider, channel, "foreign-pane").await;
        assert!(
            foreign.starts_with("/compact를 전달하지 않았어요"),
            "{foreign}"
        );
        assert!(
            tui_compact::prepare(
                &fx.shared,
                &provider,
                ChannelId::new(CHANNEL + 1),
                &fx.logical
            )
            .await
            .is_err()
        );
        let send = tui_compact::notice(&fx.shared, &provider, channel, &fx.logical);
        let release = async {
            tokio::time::sleep(Duration::from_millis(700)).await;
            let session = &mut core.world().sessions[0];
            assert!(session.typed.is_empty() && session.keys.is_empty());
            session.report("idle");
        };
        let (reply, ()) = tokio::join!(send, release);
        assert_eq!(reply, "압축을 시작했어요.");
        {
            let session = &core.world().sessions[0];
            assert_eq!(session.typed, ["/compact"]);
            if provider == ProviderKind::Codex {
                assert_eq!(session.keys, ["enter"]);
            } else {
                assert_eq!(session.keys, ["ctrl+s", "enter"]);
            }
        }
        assert!(rig.keys().is_empty());
        fx.finish().await;
    });
}

#[test]
fn codex_effort_saved_during_compaction_keeps_execution_pg() {
    use crate::services::chat::models::launch::turn_launch_settings;
    use crate::services::chat::watch::{
        activity::tests::{codex, codex_probe, strict_reading, write},
        supervisor::{
            compact_pending,
            tests::{NoticeProbe, forget},
        },
    };
    use crate::services::tui_o::turn_mode::TestConfirmation;

    let settings = SettingsFixture::new(false);
    let _hosting = crate::services::chat::status::test_support::HostingConfig::tui(&["codex"]);
    let home = settings._root.path().join("codex");
    std::fs::create_dir_all(&home).unwrap();
    let _home =
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("CODEX_HOME", &home);
    std::fs::write(home.join("config.toml"), "model = \"fixture-model\"\n").unwrap();
    let rig = SessionFixture::start();
    let core = FakeCore::start(HostKind::HerdrCore);
    let (provider, channel) = (ProviderKind::Codex, ChannelId::new(CHANNEL));
    let threads = core.thread_installer((NODE, &CHANNEL.to_string(), &provider), &[]);
    runtime_with(&rig, threads).block_on(async {
        forget(CHANNEL);
        let _confirmed = TestConfirmation::new(CHANNEL);
        let mut fx = Fixture::for_provider(&rig, HostedState::Bound, provider.clone()).await;
        Arc::get_mut(&mut fx.shared).unwrap().provider = provider.clone();
        fx.shared.settings.write().await.provider = provider.clone();
        let mut record = fx.execution.clone();
        let pool = fx.shared.pg_pool.as_ref().unwrap();
        let _hosts = core.take_over_stored(pool, &mut record, &[]).await;
        {
            let session = &mut core.world().sessions[0];
            session.cwd = json!("/work");
            session.report("idle");
        }
        use crate::services::chat::{
            actions::channel_settings::{SettingOutcome::*, Target},
            models::settings::set_model,
            settings::load_bot_settings,
        };
        let save = async |model: &str| {
            set_model(
                Target {
                    shared: &fx.shared,
                    token: "test-token",
                    channel,
                },
                model.into(),
            )
            .await
            .0
        };
        let cache = home.join("models_cache.json");
        assert!(matches!(save("first-model").await, Deferred));
        std::fs::write(&cache, r#"{"models":[]}"#).unwrap();
        assert!(matches!(save("fixture-model").await, Deferred));
        std::fs::write(
            home.join("models_cache.json"),
            json!({
                "models":[{"slug":"fixture-model","supported_reasoning_levels":[{"effort":"high"}]}]
            })
            .to_string(),
        )
        .unwrap();
        assert!(matches!(save("missing-model").await, Refused));
        assert_eq!(
            load_bot_settings("test-token").channel_model_overrides[&channel.to_string()],
            "fixture-model"
        );
        let launch = turn_launch_settings(&fx.shared, channel, None).await;
        assert_eq!(
            launch.model_for_turn(&provider).as_deref(),
            Some("fixture-model")
        );
        assert!(matches!(save("o3").await, Refused));
        assert!(matches!(save("default").await, Deferred));
        let before = [codex("task_started", "a"), codex("task_complete", "a")];
        let (probe, path) = codex_probe(fx.source_root.path(), &before);
        probe.settle();
        let notice = NoticeProbe::new(CHANNEL);
        notice
            .tick(strict_reading(&probe), tokio::time::Instant::now())
            .await;
        assert_eq!(
            tui_compact::notice(&fx.shared, &provider, channel, &fx.logical).await,
            "압축을 시작했어요."
        );
        let append = |mut rows: Vec<serde_json::Value>| {
            for row in &mut rows {
                row["timestamp"] = json!(chrono::Utc::now());
            }
            write(&path, &rows);
        };
        append(vec![codex("task_started", "c")]);
        probe.settle();
        notice
            .tick(strict_reading(&probe), tokio::time::Instant::now())
            .await;
        assert!(compact_pending(CHANNEL, &record.execution_nonce));
        let told = effort_save_notice(&fx.shared, "test-token", channel, &provider, "high").await;
        assert_eq!(
            told,
            "추론 강도를 `high`로 저장했어요. 다음 글부터 적용돼요."
        );
        let stored: serde_json::Value =
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
                .bind(CHANNEL.to_string())
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(stored["execution_nonce"], record.execution_nonce);
        assert_eq!(core.world().sessions.len(), 1);
        assert_eq!(core.world().sessions[0].typed, ["/compact"]);
        assert!(rig.keys().is_empty());
        assert_eq!(notice.notice_count(), 0);
        append(vec![
            json!({"type":"compacted","payload":{"turn_id":"c"}}),
            codex("task_complete", "c"),
        ]);
        probe.settle();
        for _ in 0..2 {
            notice
                .tick(strict_reading(&probe), tokio::time::Instant::now())
                .await;
        }
        assert!(!compact_pending(CHANNEL, &record.execution_nonce));
        assert_eq!(notice.notice_count(), 1);
        assert_eq!(
            turn_launch_settings(&fx.shared, channel, None)
                .await
                .model_and_effort(&provider)
                .await
                .1
                .as_deref(),
            Some("high")
        );
        forget(CHANNEL);
        fx.finish().await;
    });
}

#[test]
fn settings_reject_foreign_channel_cwd_or_agent_before_keys_pg() {
    use session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    let _settings = SettingsFixture::new(false);
    for case in ["channel", "cwd", "agent", "pane-cwd", "pending"] {
        let (rig, core) = (
            SessionFixture::start(),
            FakeCore::start(HostKind::HerdrCore),
        );
        let threads =
            core.thread_installer((NODE, &CHANNEL.to_string(), &ProviderKind::Claude), &[]);
        runtime_with(&rig, threads).block_on(async {
            let state = if case == "pending" {
                HostedState::Pending
            } else {
                HostedState::Bound
            };
            let fx = Fixture::new(&rig, state).await;
            let mut record = fx.execution.clone();
            let pool = fx.shared.pg_pool.as_ref().unwrap();
            let _hosts = core.take_over_stored(pool, &mut record, &[]).await;
            {
                let session = &mut core.world().sessions[0];
                session.cwd = json!(if case == "pane-cwd" {
                    "/other"
                } else {
                    "/work"
                });
                session.report("idle");
            }
            match case {
                "channel" => {
                    record.owner.channel_id = (CHANNEL + 1).to_string();
                    record.source_ref.channel = record.owner.channel_id.clone();
                    sqlx::query("UPDATE sessions SET hosted_execution=$1")
                        .bind(serde_json::to_value(&record).unwrap())
                        .execute(pool)
                        .await
                        .unwrap();
                }
                "cwd" => {
                    sqlx::query("UPDATE sessions SET cwd='/other'")
                        .execute(pool)
                        .await
                        .unwrap();
                }
                "agent" => {
                    sqlx::query("UPDATE sessions SET agent_id='other-agent'")
                        .execute(pool)
                        .await
                        .unwrap();
                }
                _ => {}
            }
            let notice = short_wait(fx.command()).await;
            {
                let session = &core.world().sessions[0];
                assert!(
                    session.typed.is_empty() && session.keys.is_empty(),
                    "{case}: {notice}"
                );
            }
            assert!(!notice.contains("적용했어요"), "{case}: {notice}");
            assert!(
                notice.contains("세션")
                    || notice.contains("작업 폴더")
                    || notice.contains("에이전트")
                    || notice.contains("입력"),
                "{case}: {notice}"
            );
            fx.finish().await;
        });
    }
}
