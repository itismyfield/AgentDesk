#![cfg(unix)]

use crate::services::session_host;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};

use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::claude_tui::hook_bundle::statusline;
use crate::services::discord::host_defer_gate::tests::map_channel;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::test_support::wait::{WAIT_CAP, await_within, recv_within};

const CHANNEL: u64 = 7_940_001;

async fn short_wait<F: Future>(command: F) -> F::Output {
    herdr_settings::COMMAND_WAIT
        .scope(Duration::from_millis(250), command)
        .await
}

#[tokio::test]
async fn herdr_settings_wait_is_scoped_to_the_command() {
    use herdr_settings::command_wait;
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

fn configured_endpoint() -> crate::services::herdr_launch::HerdrLaunchEndpoint {
    use crate::config::session_hosts;
    let endpoint = session_hosts::herdr_endpoint(CHANNEL).unwrap();
    crate::services::turn_host::launch_endpoint(endpoint)
}

struct Fixture {
    shared: Arc<SharedData>,
    record: std::path::PathBuf,
    logical: String,
    bound: HostedExecution,
    db: crate::db::test_postgres_db::TestPostgresDb,
    source_root: tempfile::TempDir,
    claude_home: tempfile::TempDir,
}

impl Fixture {
    async fn new(rig: &HerdrRig) -> Self {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        map_channel(&shared, ChannelId::new(CHANNEL), "herdr-effort").await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&ChannelId::new(CHANNEL)).unwrap();
            session.session_id = Some(native().into());
            session.current_path = Some("/work".into());
        }
        shared.settings.write().await.agent = Some("settings-agent".into());
        let logical = ProviderKind::Claude.build_tmux_session_name("herdr-effort");
        std::fs::write(
            session_host::session_temp_path(&logical, "host_kind"),
            "herdr",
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
            "schema":1,"provider":"claude","created_at":chrono::Utc::now(),"execution_nonce":nonce,
            "tmux_session":logical,"channel_id":CHANNEL,"owner_runtime_root":"test",
            "host":"herdr","expected_native_session_id":native(),"launch_mode":"fresh",
            "provider_root":source_root.path()
        }))
        .unwrap();
        let prepared = PreparedIncarnation::create(ctx).unwrap();
        std::fs::write(
            session_host::session_temp_path(&logical, "spawn_nonce"),
            &nonce,
        )
        .unwrap();
        rig.run_provider(&prepared.path, false);
        rig.show_panes(&[PANE]);
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: shared.token_hash.clone(),
            channel_id: CHANNEL.to_string(),
            logical_key: logical.clone(),
            owner_node: NODE.into(),
            runtime_root: crate::config::runtime_root().unwrap().display().to_string(),
        };
        let at = configured_endpoint();
        let bound = HostedExecution {
            ownership: Default::default(),
            launch: None,
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: nonce.clone(),
            expected: Some(rig.expected(&nonce)),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: at.execution_node,
                endpoint_config_key: at.config_key,
                socket_addr: at.socket_addr,
                named_session: at.herdr_session,
                pane_id: PANE.into(),
            }),
            source_ref: SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: CHANNEL.to_string(),
                provider: "claude".into(),
                logical_key: logical.clone(),
                execution_nonce: nonce,
                initial_source: None,
                baseline_event_seq: None,
            },
            owner,
        };
        sqlx::query("INSERT INTO agents (id, name) VALUES ('settings-agent','Settings'), ('other-agent','Other')").execute(&pool).await.unwrap();
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &ProviderKind::Claude,
            &logical,
        );
        sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,agent_id,claude_session_id,hosted_execution) VALUES ($1,'claude','idle','discord_channel',$2,$3,'/work','settings-agent',$4,$5)")
            .bind(key).bind(&shared.token_hash).bind(CHANNEL.to_string()).bind(native()).bind(serde_json::to_value(&bound).unwrap()).execute(&pool).await.unwrap();
        rig.answer("pane.get", json!({"type":"pane_info","pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,"cwd":"/work","foreground_cwd":"/work"}}));
        let record = statusline::record_path(&statusline::record_dir(), native());
        let _ = std::fs::remove_file(&record);
        let source = source_root.path().join(format!("{}.jsonl", native()));
        crate::services::claude_tui::readiness::test_support::pre_source(&logical, &source);
        Self {
            shared,
            record,
            logical,
            bound,
            db,
            source_root,
            claude_home,
        }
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

    async fn remote_effort(&self) -> SettingResult {
        let target = Target {
            shared: &self.shared,
            token: "test-token",
            channel: ChannelId::new(CHANNEL),
        };
        await_within(short_wait(target.set_effort("high")), WAIT_CAP).await
    }

    fn record_on_confirm(&self, rig: &HerdrRig, value: Value) {
        let path = self.record.clone();
        rig.on_send(move |params| {
            if params["keys"] == json!(["enter"]) {
                let mut value = value.clone();
                if value["written_at"] == "fresh" {
                    value["written_at"] = json!(now());
                }
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, value.to_string()).unwrap();
            }
        });
    }

    async fn finish(self) {
        let _ = std::fs::remove_file(self.record);
        self.shared.pg_pool.as_ref().unwrap().close().await;
        self.db.drop().await;
    }
}

fn typed(sends: &[Value]) -> Vec<&str> {
    sends
        .iter()
        .map(|p| {
            if p["text"].is_string() {
                &p["text"]
            } else {
                &p["keys"][0]
            }
        })
        .map(|v| v.as_str().unwrap())
        .collect()
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn runtime(rig: &HerdrRig) -> tokio::runtime::Runtime {
    runtime_with(rig, || {})
}

fn runtime_with(
    rig: &HerdrRig,
    core_threads: impl Fn() + Send + Sync + 'static,
) -> tokio::runtime::Runtime {
    let socket = rig.socket().to_owned();
    let registry = rig.thread_installer(NODE, KEY, SESSION);
    let install = move || {
        registry();
        std::mem::forget(crate::config::session_hosts::force_at_for_test(
            Some(NODE),
            &[(CHANNEL, NODE)],
            &socket,
            Some(KEY),
        ));
        std::mem::forget(crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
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
    _hosting: crate::services::discord::health::test_support::HostingConfig,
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
        let root = crate::config::TestRuntimeRootGuard::new();
        let temp = fast.then(|| {
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "TMPDIR",
                root.path(),
            )
        });
        let env = settings_env();
        let hosts = (!fast)
            .then(|| crate::config::session_hosts::force_for_test(Some(NODE), &[(CHANNEL, NODE)]));
        let hosting =
            crate::services::discord::health::test_support::HostingConfig::tui(&["claude"]);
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
fn a_session_core_takes_effort_and_compact_at_rest_pg() {
    use session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        let _settings = SettingsFixture::new(false);
        let (rig, core) = (HerdrRig::start(), FakeCore::start(kind));
        let configured = CHANNEL.to_string();
        let core_threads = core.thread_installer((NODE, &configured, &ProviderKind::Claude), &[]);
        runtime_with(&rig, core_threads).block_on(async {
            let fx = Fixture::new(&rig).await;
            let mut record = fx.bound.clone();
            let pool = fx.shared.pg_pool.as_ref().unwrap();
            let _hosts = core.take_over_stored(pool, &mut record, &[]).await;
            {
                let session = &mut core.world().sessions[0];
                session.cwd = json!("/work");
                session.report("idle");
            }
            let path = fx.record.clone();
            core.world().on_input = Some(Box::new(move |_| {
                let taken = json!({"session_id": native(), "written_at": now(),
                    "effort": {"level": "high"}});
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, taken.to_string()).unwrap();
            }));
            let told = fx.command().await;
            assert_eq!(told, "effort 설정을 적용했습니다: `high`.", "{kind:?}");
            {
                let session = &mut core.world().sessions[0];
                assert_eq!(std::mem::take(&mut session.typed), ["/effort high"]);
                assert_eq!(std::mem::take(&mut session.keys), ["ctrl+s", "enter"]);
                session.report("working");
            }

            let (provider, channel) = (ProviderKind::Claude, ChannelId::new(CHANNEL));
            let compact = compact::notice(&fx.shared, &provider, channel, &fx.logical);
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
            assert!(rig.sends().is_empty(), "{:?}", rig.sends());
            fx.finish().await;
        });
    }
}

#[test]
fn herdr_effort_applies_and_reports_only_fresh_matching_level_pg() {
    let _settings = SettingsFixture::new(false);
    let rig = HerdrRig::start();
    runtime(&rig).block_on(async {
        let fx = Fixture::new(&rig).await;
        {
            let _e2e =
                crate::services::discord::e2e_control::TestControlGuard::set(true, [CHANNEL]);
            assert!(fx.command().await.contains("E2E"));
            assert!(rig.sends().is_empty());
        }
        fx.record_on_confirm(
            &rig,
            json!({"session_id":native(),"written_at":"fresh","effort":{"level":"high"}}),
        );
        let notice = fx.command().await;
        assert!(!rig.requests().iter().any(|r| r["method"] == "pane.read"));
        assert!(
            notice.contains("effort 설정을 적용했습니다: `high`"),
            "{notice}"
        );
        let sends = rig.sends();
        assert!(sends.iter().all(|p| p["pane_id"] == PANE));
        assert_eq!(typed(&sends), ["ctrl+s", "/effort high", "enter"]);
        let settings = fx.shared.settings.read().await;
        assert!(settings.channel_relaunch_pending.is_empty());
        assert_eq!(
            settings
                .channel_effort_levels
                .get(&CHANNEL.to_string())
                .map(String::as_str),
            Some("high"),
            "the channel's settings name the level its live pane runs"
        );
        drop(settings);
        assert!(
            !fx.shared
                .overrides
                .session_reset_pending
                .contains(&ChannelId::new(CHANNEL))
        );
        std::fs::remove_file(&fx.record).unwrap();
        rig.on_send(|_| {});
        let without_receipt = short_wait(fx.command()).await;
        assert!(
            !without_receipt.contains("적용했습니다"),
            "ACK is not application: {without_receipt}"
        );
        fx.finish().await;
    });
}

#[test]
fn herdr_effort_waits_for_the_turn_end_in_the_transcript_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            let source = fx.source_root.path().join(format!("{}.jsonl", native()));
            std::fs::write(&source, format!("{}\n", json!({
                "type":"user","sessionId":native(),"message":{"role":"user","content":"running"}
            }))).unwrap();
            let (outcome, notice) = fx.remote_effort().await;
            assert!(matches!(outcome, Refused), "{notice}");
            assert!(notice.contains("앞 작업이 아직 끝나지 않아"), "{notice}");
            assert!(!notice.contains("적용했습니다"), "{notice}");
            assert!(rig.sends().is_empty());

            std::fs::write(
                &source,
                format!(
                    "{}\n",
                    json!({
                        "type":"system","subtype":"turn_duration","sessionId":native()
                    })
                ),
            )
            .unwrap();
            fx.record_on_confirm(
                rig,
                json!({
                    "session_id":native(),"written_at":"fresh","effort":{"level":"high"}
                }),
            );
            let notice = fx.command().await;
            assert!(
                notice.contains("effort 설정을 적용했습니다: `high`"),
                "{notice}"
            );
            assert_eq!(typed(&rig.sends()), ["ctrl+s", "/effort high", "enter"]);
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_effort_mismatch_or_stale_record_never_reports_success_pg() {
    let _settings = SettingsFixture::new(false);
    for record in [
        Some(json!({"session_id":native(),"written_at":"fresh","effort":{"level":"low"}})),
        Some(json!({"session_id":native(),"written_at":0.0,"effort":{"level":"high"}})),
        Some(json!({"session_id":"other","written_at":"fresh","effort":{"level":"high"}})),
        Some(json!({"session_id":native(),"written_at":"fresh"})),
        None,
    ] {
        let rig = HerdrRig::start();
        runtime(&rig).block_on(async {
            let fx = Fixture::new(&rig).await;
            if let Some(value) = record {
                fx.record_on_confirm(&rig, value);
            }
            let (outcome, notice) = fx.remote_effort().await;
            assert!(matches!(outcome, Failed), "{notice}");
            assert!(!notice.contains("적용했습니다"), "{notice}");
            assert!(notice.contains("적용 미확인"), "{notice}");
            assert!(notice.ends_with(NEXT_STEP), "{notice}");
            assert_eq!(
                typed(&rig.sends()),
                ["ctrl+s", "/effort high", "enter"],
                "{notice}"
            );
            fx.finish().await;
        });
    }
}

#[test]
fn herdr_settings_reject_foreign_channel_cwd_or_agent_before_keys_pg() {
    let _settings = SettingsFixture::new(false);
    for case in ["channel", "cwd", "agent", "pane-cwd", "pending", "gate"] {
        let rig = HerdrRig::start();
        runtime(&rig).block_on(async {
            let mut fx = Fixture::new(&rig).await;
            let pool = fx.shared.pg_pool.as_ref().unwrap();
            match case {
                "channel" => {fx.bound.owner.channel_id = (CHANNEL+1).to_string(); fx.bound.source_ref.channel = (CHANNEL+1).to_string();},
                "pending" => fx.bound.state = HostedState::Pending,
                "cwd" => {sqlx::query("UPDATE sessions SET cwd='/other'").execute(pool).await.unwrap();},
                "agent" => {sqlx::query("UPDATE sessions SET agent_id='other-agent'").execute(pool).await.unwrap();},
                "pane-cwd" => rig.answer("pane.get",json!({"type":"pane_info","pane":{"pane_id":PANE,"workspace_id":"w1","tab_id":"w1:1","revision":1,"cwd":"/other","foreground_cwd":"/other"}})),
                "gate" => {rig.run_provider(&rig.context(&uuid::Uuid::new_v4().simple().to_string()),false);},
                _ => unreachable!(),
            }
            if matches!(case,"channel"|"pending") {sqlx::query("UPDATE sessions SET hosted_execution=$1").bind(serde_json::to_value(&fx.bound).unwrap()).execute(pool).await.unwrap();}
            let notice = short_wait(fx.command()).await;
            assert!(rig.sends().is_empty(),"{case}: {:?}",rig.sends());
            assert!(!notice.contains("적용했습니다"),"{case}: {notice}");
            assert!(notice.to_ascii_lowercase().contains("pane") || notice.contains("cwd") || notice.contains("agent") || notice.contains("입력") || notice.contains("refused"),"{case}: {notice}");
            fx.finish().await;
        });
    }
}

#[test]
fn herdr_settings_apply_on_a_thread_whose_row_names_the_parent_agent_pg() {
    const PARENT: u64 = 1_489_000_000_007_940_001;
    with_fast_rig(|rig, rt| {
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        config.agents = serde_json::from_value(json!([{
            "id":"parent-agent","name":"Parent","provider":"claude",
            "channels":{"claude":{"id":PARENT.to_string()}}
        }]))
        .unwrap();
        crate::config_live_reload::install(config);
        rt.block_on(async {
            use crate::db::session_agent_resolution::{
                SessionAgentEvidence, resolve_session_agent_pg,
            };
            use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
            let fx = Fixture::new(rig).await;
            fx.shared.settings.write().await.agent = None;
            remember_thread_parent_for_tests(ChannelId::new(CHANNEL), ChannelId::new(PARENT));
            let pool = fx.shared.pg_pool.as_ref().unwrap();
            let parent = PARENT.to_string();
            crate::db::agents::insert_agent_channels_for_tests(
                pool,
                "parent-agent",
                Some(&parent),
                None,
            )
            .await;
            let evidence = SessionAgentEvidence {
                parent_channel_id: Some(&parent),
                ..Default::default()
            };
            let agent = resolve_session_agent_pg(pool, evidence).await;
            assert_eq!(agent.as_deref(), Some("parent-agent"));
            sqlx::query("UPDATE sessions SET agent_id=$1")
                .bind(agent)
                .execute(pool)
                .await
                .unwrap();

            let endpoint = configured_endpoint();
            let compact = herdr_settings::target_at(
                &fx.shared,
                &ProviderKind::Claude,
                ChannelId::new(CHANNEL),
                Some((&endpoint.config_key, &endpoint.execution_node)),
            )
            .await;
            assert_eq!(
                compact.map(|(_, _, session)| session),
                Ok(Some(native().into()))
            );

            fx.record_on_confirm(
                rig,
                json!({"session_id":native(),"written_at":"fresh","effort":{"level":"high"}}),
            );
            let notice = fx.command().await;
            assert!(
                notice.contains("effort 설정을 적용했습니다: `high`"),
                "{notice}"
            );

            let _ = std::fs::remove_file(&fx.record);
            let notice = fx
                .fast(
                    rig,
                    CHANNEL,
                    CHANNEL,
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":false})),
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":true})),
                )
                .await;
            assert!(
                notice.contains("fast mode를 `true`로 적용했습니다"),
                "{notice}"
            );
            fx.finish().await;
        });
    });
}

impl Fixture {
    async fn fast(
        &self,
        rig: &HerdrRig,
        runtime: u64,
        parent: u64,
        before: Option<Value>,
        after: Option<Value>,
    ) -> String {
        let shared = self.shared.clone();
        self.run_fast(rig, before, after, async move {
            super::super::fast_mode::fast_save_notice(
                &shared,
                "test-token",
                ChannelId::new(runtime),
                &ProviderKind::Claude,
                async { ChannelId::new(parent) },
            )
            .await
        })
        .await
    }

    async fn run_fast(
        &self,
        rig: &HerdrRig,
        before: Option<Value>,
        after: Option<Value>,
        command: impl std::future::Future<Output = std::io::Result<String>> + Send + 'static,
    ) -> String {
        let confirms = after.is_some();
        let path = self.record.clone();
        rig.on_send(move |params| {
            if params["keys"] == json!(["enter"]) {
                if let Some(mut value) = after.clone() {
                    if value["written_at"] == "fresh" {
                        value["written_at"] = json!(now());
                    }
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, value.to_string()).unwrap();
                }
            }
        });
        self.run_with_before(rig, before, confirms, command).await
    }

    async fn run_with_before(
        &self,
        rig: &HerdrRig,
        before: Option<Value>,
        confirms: bool,
        command: impl std::future::Future<Output = std::io::Result<String>> + Send + 'static,
    ) -> String {
        use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
        let path = self.record.clone();
        let written = std::sync::atomic::AtomicBool::new(false);
        rig.on_reply(move |call| {
            if matches!(call.request, HerdrRequest::PaneGet { .. })
                && !written.swap(true, Ordering::SeqCst)
                && let Some(mut value) = before.clone()
            {
                if value["written_at"] == "fresh" {
                    value["written_at"] = json!(now());
                }
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, value.to_string()).unwrap();
            }
        });
        let task = if confirms {
            tokio::spawn(command)
        } else {
            tokio::spawn(short_wait(command))
        };
        let result = await_within(task, WAIT_CAP)
            .await
            .unwrap()
            .unwrap_or_else(|e| e.to_string());
        rig.on_reply(|_| {});
        result
    }

    async fn assert_fast_preserved(&self, rig: &HerdrRig, runtime: u64, saved: bool) {
        let settings = self.shared.settings.read().await;
        assert!(
            settings.channel_fast_mode_reset_pending.is_empty(),
            "no persisted pending reset"
        );
        assert!(settings.channel_relaunch_pending.is_empty());
        assert!(
            self.shared
                .overrides
                .fast_mode_session_reset_pending
                .is_empty()
        );
        assert!(
            self.shared.overrides.session_reset_pending.is_empty(),
            "no pending reset"
        );
        assert_eq!(
            settings.channel_fast_modes.get(&runtime.to_string()),
            Some(&saved),
            "the channel's settings name the mode its live pane runs"
        );
        assert!(
            runtime == CHANNEL
                || settings.channel_fast_modes.get(&CHANNEL.to_string()) == Some(&true),
            "a thread pane leaves its parent's mode"
        );
        assert_eq!(
            self.shared.core.lock().await.sessions[&ChannelId::new(runtime)]
                .session_id
                .as_deref(),
            Some(native())
        );
        let bound: Value =
            sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id=$1")
                .bind(runtime.to_string())
                .fetch_one(self.shared.pg_pool.as_ref().unwrap())
                .await
                .unwrap();
        assert_eq!(
            bound,
            serde_json::to_value(&self.bound).unwrap(),
            "same execution/nonce/pane"
        );
        assert!(
            rig.requests().iter().all(|r| !r["method"]
                .as_str()
                .and_then(|method| method.rsplit('.').next())
                .is_some_and(|operation| matches!(operation, "close" | "create"))),
            "no close/create: {:?}",
            rig.requests()
        );
    }
}

fn with_fast_rig(run: impl FnOnce(&HerdrRig, &tokio::runtime::Runtime)) {
    let _settings = SettingsFixture::new(true);
    let rig = HerdrRig::start();
    let rt = runtime(&rig);
    run(&rig, &rt);
}

#[test]
fn herdr_fast_toggles_native_once_without_reset_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            fx.shared
                .settings
                .write()
                .await
                .channel_fast_modes
                .insert(CHANNEL.to_string(), true);
            for enabled in [false, true] {
                rig.on_send(|_| {});
                let _ = std::fs::remove_file(&fx.record);
                let sent = rig.sends().len();
                let notice = fx
                    .fast(
                        rig,
                        CHANNEL,
                        CHANNEL,
                        Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":enabled})),
                        Some(
                            json!({"session_id":native(),"written_at":"fresh","fast_mode":!enabled}),
                        ),
                    )
                    .await;
                fx.assert_fast_preserved(rig, CHANNEL, !enabled).await;
                assert!(
                    notice.contains(&format!("fast mode를 `{}`로 적용했습니다", !enabled)),
                    "{notice}"
                );
                let sends = rig.sends();
                let command = if enabled { "/fast off" } else { "/fast on" };
                assert_eq!(typed(&sends[sent..]), ["ctrl+s", command, "enter"]);
                assert!(sends[sent..].iter().all(|p| p["pane_id"] == PANE));
            }
            let shared = fx.shared.clone();
            let sent = rig.sends().len();
            let changed = fx
                .run_fast(
                    rig,
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":false})),
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":true})),
                    async move {
                        super::super::config::update_channel_fast_mode(
                            &shared,
                            "test-token",
                            ChannelId::new(CHANNEL),
                            &ProviderKind::Claude,
                            true,
                            ChannelId::new(CHANNEL),
                        )
                        .await
                        .map(|changed| changed.to_string())
                    },
                )
                .await;
            assert_eq!(changed, "true");
            assert_eq!(typed(&rig.sends()[sent..]), ["ctrl+s", "/fast on", "enter"]);
            fx.assert_fast_preserved(rig, CHANNEL, true).await;
            let sent = rig.sends().len();
            let notice = fx
                .fast(
                    rig,
                    CHANNEL,
                    CHANNEL,
                    Some(json!({"session_id":native(),"written_at":"fresh","fast_mode":false})),
                    None,
                )
                .await;
            assert!(
                !notice.contains("적용했습니다"),
                "ACK is not application: {notice}"
            );
            assert!(notice.ends_with(NEXT_STEP), "{notice}");
            assert_eq!(
                typed(&rig.sends()[sent..]),
                ["ctrl+s", "/fast on", "enter"]
            );
            fx.assert_fast_preserved(rig, CHANNEL, true).await;
            fx.finish().await;
        })
    });
}

impl Fixture {
    async fn restart_dcserver(&self) {
        self.shared.core.lock().await.sessions.clear();
    }

    async fn record_execution(&self, state: HostedState) {
        let mut record = self.bound.clone();
        record.state = state;
        sqlx::query("UPDATE sessions SET hosted_execution=$1")
            .bind(serde_json::to_value(&record).unwrap())
            .execute(self.shared.pg_pool.as_ref().unwrap())
            .await
            .unwrap();
    }

    async fn next_launch(&self) -> (Option<String>, Option<bool>) {
        use super::super::config::{channel_fast_mode_setting, channel_model_and_effort};
        let channel = ChannelId::new(CHANNEL);
        let (_, effort) =
            channel_model_and_effort(&self.shared, &ProviderKind::Claude, channel).await;
        (
            effort,
            channel_fast_mode_setting(&self.shared, channel).await,
        )
    }
}

#[test]
fn herdr_effort_on_a_dormant_channel_runs_from_the_next_message_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            fx.record_execution(HostedState::Retired).await;
            for (level, restarted) in [("medium", false), ("high", true)] {
                if restarted {
                    fx.restart_dcserver().await;
                }
                let notice = short_wait(fx.command_level(level)).await;
                assert_eq!(
                    notice,
                    format!("effort 설정을 저장했습니다: `{level}`. 다음 글부터 적용됩니다.")
                );
                assert_eq!(fx.next_launch().await.0.as_deref(), Some(level));
            }
            assert!(rig.sends().is_empty());
            assert!(
                fx.shared
                    .settings
                    .read()
                    .await
                    .channel_relaunch_pending
                    .is_empty()
            );

            fx.record_execution(HostedState::Bound).await;
            fx.record_on_confirm(
                rig,
                json!({"session_id":native(),"written_at":"fresh","effort":{"level":"low"}}),
            );
            let notice = fx.command_level("low").await;
            assert!(
                notice.contains("effort 설정을 적용했습니다: `low`"),
                "{notice}"
            );
            assert_eq!(typed(&rig.sends()), ["ctrl+s", "/effort low", "enter"]);
            fx.record_execution(HostedState::Retired).await;
            assert_eq!(fx.next_launch().await.0.as_deref(), Some("low"));
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_fast_on_a_dormant_channel_runs_from_the_next_message_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            fx.record_execution(HostedState::Retired).await;
            fx.restart_dcserver().await;
            for enabled in [true, false] {
                let notice = fx.fast(rig, CHANNEL, CHANNEL, None, None).await;
                assert_eq!(
                    notice,
                    format!("fast mode를 `{enabled}`로 저장했습니다. 다음 글부터 적용됩니다.")
                );
                assert_eq!(fx.next_launch().await.1, Some(enabled));
            }
            assert!(rig.sends().is_empty());
            assert!(fx.shared.overrides.session_reset_pending.is_empty());
            assert!(
                fx.shared
                    .settings
                    .read()
                    .await
                    .channel_fast_mode_reset_pending
                    .is_empty()
            );
            fx.finish().await;
        })
    });
}

#[test]
fn herdr_settings_on_a_bound_channel_whose_pane_is_gone_run_from_the_next_message_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let mut fx = Fixture::new(rig).await;
            rig.show_panes(&[]);
            let ours = fx.bound.clone();
            fx.bound.owner.runtime_root = "/adk/other-runtime".into();
            fx.bound.source_ref.runtime_root = "/adk/other-runtime".into();
            fx.record_execution(HostedState::Bound).await;
            let notice = short_wait(fx.command_level("high")).await;
            assert!(notice.contains("effort를 바꾸지 않았습니다"), "{notice}");
            assert_eq!(fx.next_launch().await, (None, None));
            fx.bound = ours;
            fx.record_execution(HostedState::Bound).await;
            for (level, restarted) in [("medium", false), ("high", true)] {
                if restarted {
                    fx.restart_dcserver().await;
                }
                let notice = short_wait(fx.command_level(level)).await;
                assert_eq!(
                    notice,
                    format!("effort 설정을 저장했습니다: `{level}`. 다음 글부터 적용됩니다.")
                );
            }
            let notice = fx.fast(rig, CHANNEL, CHANNEL, None, None).await;
            assert_eq!(
                notice,
                "fast mode를 `true`로 저장했습니다. 다음 글부터 적용됩니다."
            );
            assert_eq!(fx.next_launch().await, (Some("high".into()), Some(true)));
            assert!(rig.sends().is_empty());
            fx.finish().await;
        })
    });
}

fn bound_prompt(
    pool: &sqlx::PgPool,
    record: &HostedExecution,
    transcript: std::path::PathBuf,
    prompt: &'static str,
) -> Result<(), String> {
    use crate::services::claude::herdr_turn::{HerdrTurn, owned_prompt_for_tests};
    use crate::services::claude_tui::owner_input::{self, Lineage};
    let _launch = owner_input::install_launch(Box::new(move |_, _, _, _, send| {
        send(prompt.into()).map_err(|e| e.into_legacy())
    }));
    let turn = HerdrTurn {
        pool,
        owner: record.owner.clone(),
        channel_id: CHANNEL,
        endpoint: configured_endpoint(),
        row: None,
        prompt,
        working_dir: "/work",
        session_id: Some(native()),
        force_fresh: false,
        system_prompt: None,
        model: None,
        effort: None,
        fast_mode: None,
        hook_endpoint: None,
        cancel: None,
    };
    owned_prompt_for_tests(&turn, record, (native(), transcript), Lineage::Existing)
}

#[test]
fn herdr_first_input_and_effort_never_submit_mixed_content_pg() {
    let _settings = SettingsFixture::new(false);
    let rig = HerdrRig::start();
    runtime(&rig).block_on(async {
        use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
        let fx = Fixture::new(&rig).await;
        crate::services::claude_tui::readiness::test_support::pre_source(
            &fx.logical,
            &crate::config::runtime_root()
                .unwrap()
                .join("not-created.jsonl"),
        );
        let submitted = Arc::new(std::sync::Mutex::new((String::new(), Vec::<String>::new())));
        let seen = submitted.clone();
        rig.on_send(move |params| {
            let mut state = seen.lock().unwrap();
            if let Some(text) = params["text"].as_str() {
                state.0.push_str(
                    text.trim_start_matches("\x1b[200~")
                        .trim_end_matches("\x1b[201~"),
                );
            }
            if params["keys"] == json!(["enter"]) {
                let text = std::mem::take(&mut state.0);
                state.1.push(text);
            }
        });
        let (pasted_tx, pasted_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let pasted = std::sync::atomic::AtomicBool::new(false);
        rig.on_reply(move |call| {
            if matches!(call.request, HerdrRequest::PaneSendText { .. })
                && !pasted.swap(true, Ordering::SeqCst)
            {
                pasted_tx.send(()).unwrap();
                recv_within(&release_rx.lock().unwrap(), WAIT_CAP);
            }
        });
        let record = fx.bound.clone();
        let pool = fx.shared.pg_pool.as_ref().unwrap().clone();
        let prompt = "normal first prompt";
        let normal = tokio::task::spawn_blocking(move || {
            bound_prompt(
                &pool,
                &record,
                crate::config::runtime_root()
                    .unwrap()
                    .join("not-created.jsonl"),
                prompt,
            )
        });
        await_within(
            tokio::task::spawn_blocking(move || recv_within(&pasted_rx, WAIT_CAP)),
            WAIT_CAP,
        )
        .await
        .unwrap();
        let notice = short_wait(fx.command()).await;
        release_tx.send(()).unwrap();
        await_within(normal, WAIT_CAP).await.unwrap().unwrap();
        assert!(notice.contains("effort를 바꾸지 않았습니다"), "{notice}");
        assert_eq!(
            submitted.lock().unwrap().1,
            [prompt],
            "a pasted first input keeps every settings command out of its composer"
        );
        fx.finish().await;
    });
}

#[test]
fn rejected_compact_allows_effort_and_another_compact_pg() {
    use std::io::Write;
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            let channel = ChannelId::new(CHANNEL);
            let path = fx.source_root.path().join(format!("{}.jsonl", native()));
            let mut file = std::fs::File::create(path).unwrap();
            let prompt = json!({"type":"user","sessionId":native(),"message":{"content":"Hi"}});
            let end = json!({"type":"system","subtype":"turn_duration","sessionId":native()});
            writeln!(file, "{prompt}\n{end}").unwrap();
            let compact =
                || compact::notice(&fx.shared, &ProviderKind::Claude, channel, &fx.logical);
            assert_eq!(compact().await, "압축을 시작했어요.");
            let rejected =
                include_str!("../../../../../tests/fixtures/claude_compact/rejected-2.1.358.jsonl");
            file.write_all(rejected.as_bytes()).unwrap();
            let status =
                json!({"session_id":native(),"written_at":"fresh","effort":{"level":"high"}});
            fx.record_on_confirm(rig, status);
            let notice = short_wait(fx.command()).await;
            assert!(notice.contains("effort 설정을 적용했습니다"), "{notice}");
            assert_eq!(compact().await, "압축을 시작했어요.");
            assert_eq!(commands(rig), ["/compact", "/effort high", "/compact"]);
            fx.finish().await;
        });
    });
}

#[test]
fn setting_wait_keeps_input_after_compact_effort_and_fast_pg() {
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit,
    };
    use crate::services::discord::router::message_handler::{
        install_root_recovery_launch, owner_wake,
    };
    use crate::services::discord::shared_state::test_rest::recording_mock;
    use crate::services::session_host::herdr_socket_rig_tests::HerdrRequest;
    use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let mut fx = Fixture::new(rig).await;
            let data = Arc::get_mut(&mut fx.shared).unwrap();
            data.router_ports.attach_restarted_herdr_source = |_, _, _, _| Box::pin(async {
                crate::services::discord::recovery_engine::herdr_attach::HerdrSourceAttach::NoBaseline
            });
            data.http.cached_bot_token.set("setting-wait".into()).unwrap();
            let (_posts, _http) = recording_mock(800, CHANNEL).await;
            let channel = ChannelId::new(CHANNEL);
            let provider = ProviderKind::Claude;
            let context = crate::services::discord::queue_dispatch::persistence_context(&fx.shared, &provider, channel);
            let (path, namespace) = v2_queue(&context, channel).unwrap();
            let mailbox = fx.shared.mailbox(channel);
            mailbox.v2_ensure(path, namespace).await.unwrap();
            let order = Arc::new(std::sync::Mutex::new(Vec::new()));
            let observed = order.clone();
            let record = fx.record.clone();
            let mut command = String::new();
            rig.on_send(move |params| {
                if let Some(text) = params["text"].as_str() {
                    command = text.trim_start_matches("\x1b[200~").trim_end_matches("\x1b[201~").to_owned();
                }
                if params["keys"] == json!(["enter"]) {
                    observed.lock().unwrap().push(command.clone());
                    let status = json!({"session_id":native(),"written_at":now(),
                        "effort":{"level":"medium"},"fast_mode":command == "/fast on"});
                    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
                    std::fs::write(&record, status.to_string()).unwrap();
                }
            });
            let source = fx.source_root.path().join(format!("{}.jsonl", native()));
            let asked = json!({"type":"user","sessionId":native(),"message":{"role":"user","content":"hello"}});
            let ended = json!({"type":"system","subtype":"turn_duration","sessionId":native()});
            let settled = format!("{asked}\n{ended}\n");
            std::fs::write(&source, &settled).unwrap();
            let compact = compact::notice(&fx.shared, &provider, channel, &fx.logical).await;
            assert_eq!(compact, "압축을 시작했어요.");
            let early = short_wait(fx.command_level("medium")).await;
            let (bound, pool) = (fx.bound.clone(), fx.shared.pg_pool.clone().unwrap());
            let unmarked = source.clone();
            let text = tokio::task::spawn_blocking(move || {
                bound_prompt(&pool, &bound, unmarked, "before compact mark")
            });
            let text = await_within(text, WAIT_CAP).await.unwrap();
            assert_eq!(*order.lock().unwrap(), ["/compact"], "{early} / {text:?}");
            assert!(early.contains("앞 작업이 아직 끝나지 않아"), "{early}");
            assert!(text.is_err());
            let seen = Arc::new(tokio::sync::Notify::new());
            let signal = seen.clone();
            rig.on_reply(move |call| {
                if matches!(call.request, HerdrRequest::PaneGet { .. }) {
                    signal.notify_one();
                }
            });
            let (sent, delivered) = tokio::sync::oneshot::channel();
            let launched = order.clone();
            let _launch = install_root_recovery_launch(channel, Box::new(move |owner, text| {
                launched.lock().unwrap().push(text.to_owned());
                tokio::spawn(async move {
                    owner.complete_locally().await;
                    sent.send(()).unwrap();
                });
                Ok(())
            }));
            let effort = fx.command_level("medium");
            let fast = super::super::fast_mode::fast_save_notice(
                &fx.shared, "test-token", channel, &provider, async { channel },
            );
            let input = async {
                await_within(seen.notified(), WAIT_CAP).await;
                let item: PendingQueueItem = serde_json::from_value(json!({
                    "author_id":7,"message_id":CHANNEL+1,"channel_id":CHANNEL,
                    "source_message_ids":[CHANNEL+1],"queued_generation":1,"text":"after compact"
                })).unwrap();
                assert!(matches!(admit(&mailbox, &item, AdmissionTicket::new()).await, Admission::Accepted(_)));
                owner_wake(&fx.shared, channel);
                let free = fx.shared.session_transition_locks.acquire(channel).await.unwrap();
                assert_eq!(*order.lock().unwrap(), ["/compact"]);
                let compacted = include_str!(
                    "../../../../../tests/fixtures/claude_compact/local-command-2.1.333.jsonl"
                );
                std::fs::write(&source, format!("{settled}{compacted}")).unwrap();
                drop(free);
                await_within(delivered, WAIT_CAP).await.unwrap();
            };
            let (effort, fast, ()) = tokio::join!(biased; effort, fast, input);
            assert!(effort.contains("effort 설정을 적용했습니다: `medium`"), "{effort}");
            let fast = fast.unwrap();
            assert!(fast.contains("fast mode를 `true`로 적용했습니다"), "{fast}");
            assert_eq!(*order.lock().unwrap(), ["/compact", "/effort medium", "/fast on", "after compact"]);
            fx.finish().await;
        })
    });
}

#[test]
fn settings_follow_a_finished_setting_command_without_a_turn_or_a_new_status_line_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            let source = fx.source_root.path().join(format!("{}.jsonl", native()));
            let user = |prompt: usize, meta: bool, content: String| {
                json!({"type":"user","isMeta":meta,"promptId":format!("command-{prompt}"),
                    "sessionId":native(),"message":{"role":"user","content":content}})
            };
            let ended = json!({"type":"system","subtype":"turn_duration","sessionId":native()});
            let asked = user(0, false, "hello".into());
            std::fs::write(&source, format!("{asked}\n{ended}\n")).unwrap();
            let status = |fast: bool| {
                json!({"session_id":native(),"written_at":now(),
                    "effort":{"level":"medium"},"fast_mode":fast})
            };
            let record = fx.record.clone();
            std::fs::create_dir_all(record.parent().unwrap()).unwrap();
            std::fs::write(&record, status(false).to_string()).unwrap();
            let transcript = source.clone();
            let mut command = String::new();
            rig.on_send(move |params| {
                if let Some(text) = params["text"].as_str() {
                    command = text
                        .trim_start_matches("\x1b[200~")
                        .trim_end_matches("\x1b[201~")
                        .to_owned();
                }
                if params["keys"] == json!(["enter"]) {
                    let (name, args) = command.split_once(' ').unwrap();
                    let mut rows = std::fs::read_to_string(&transcript).unwrap();
                    let prompt = rows.lines().count();
                    for (meta, content) in [
                        (true, "<local-command-caveat>Run directly.</local-command-caveat>".into()),
                        (false, format!("<command-name>{name}</command-name>\n<command-args>{args}</command-args>")),
                        (false, format!("<local-command-stdout>{args}</local-command-stdout>")),
                    ] {
                        rows.push_str(&format!("{}\n", user(prompt, meta, content)));
                    }
                    std::fs::write(&transcript, rows).unwrap();
                    std::fs::write(&record, status(command == "/fast on").to_string()).unwrap();
                }
            });
            let effort = fx.command_level("medium").await;
            assert!(effort.contains("effort 설정을 적용했습니다: `medium`"), "{effort}");
            let channel = ChannelId::new(CHANNEL);
            for enabled in [true, false] {
                let fast = super::super::fast_mode::fast_save_notice(
                    &fx.shared,
                    "test-token",
                    channel,
                    &ProviderKind::Claude,
                    async { channel },
                )
                .await
                .unwrap_or_else(|error| error.to_string());
                assert_eq!(fast, format!("fast mode를 `{enabled}`로 적용했습니다."));
            }
            let sends = rig.sends();
            let commands: Vec<_> = typed(&sends)
                .into_iter()
                .filter(|sent| sent.starts_with('/'))
                .collect();
            assert_eq!(commands, ["/effort medium", "/fast on", "/fast off"]);
            fx.finish().await;
        })
    });
}

impl Fixture {
    fn claude_takes(
        &self,
        effort: &'static str,
        models: [&'static str; 2],
    ) -> impl FnMut(&str) + Send + 'static + use<> {
        let file = self.claude_home.path().join("settings.json");
        let record = self.record.clone();
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let status = move |fast: bool, model: &str| {
            json!({"session_id":native(),"written_at":now(),"model":{"id":model},
                "effort":{"level":"high"},"fast_mode":fast})
            .to_string()
        };
        std::fs::write(&record, status(false, models[0])).unwrap();
        move |command| {
            let held = std::fs::read(&file).unwrap_or(b"{}".to_vec());
            let mut cells: Value = serde_json::from_slice(&held).unwrap();
            cells["theme"] = json!("light");
            match command {
                "/effort high" => cells["modelSettings"][models[1]]["effortLevel"] = json!(effort),
                "/fast on" => cells["fastMode"] = json!(true),
                _ => drop(cells.as_object_mut().unwrap().remove("fastMode")),
            }
            std::fs::write(&file, cells.to_string()).unwrap();
            std::fs::write(&record, status(command == "/fast on", models[1])).unwrap();
        }
    }

    fn answer_as_claude(&self, rig: &HerdrRig, effort: &'static str, models: [&'static str; 2]) {
        let mut take = self.claude_takes(effort, models);
        let mut command = String::new();
        rig.on_send(move |params| {
            if let Some(text) = params["text"].as_str() {
                command = text
                    .trim_start_matches("\x1b[200~")
                    .trim_end_matches("\x1b[201~")
                    .to_owned();
            }
            if params["keys"] == json!(["enter"]) {
                take(&command);
            }
        });
    }

    async fn toggle_fast(&self) -> String {
        let channel = ChannelId::new(CHANNEL);
        super::super::fast_mode::fast_save_notice(
            &self.shared,
            "test-token",
            channel,
            &ProviderKind::Claude,
            async { channel },
        )
        .await
        .unwrap_or_else(|error| error.to_string())
    }

    fn channel_model(&self, channel: u64, model: &str) {
        let models = &self.shared.overrides.model_overrides;
        models.insert(ChannelId::new(channel), model.into());
    }
}

fn commands(rig: &HerdrRig) -> Vec<String> {
    let sends = rig.sends();
    let typed = typed(&sends).into_iter();
    typed
        .filter(|sent| sent.starts_with('/'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn setting_commands_put_back_only_the_shared_cell_they_wrote_pg() {
    with_fast_rig(|rig, rt| {
        rt.block_on(async {
            let fx = Fixture::new(rig).await;
            let file = fx.claude_home.path().join("settings.json");
            let shared =
                || -> Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };
            let model = "claude-opus-5-5";
            fx.channel_model(CHANNEL, "claude-opus-5-5[1m]");
            for before in [
                None,
                Some(json!({"theme":"dark"})),
                Some(json!({"theme":"dark","fastMode":true,"modelSettings":{
                    "claude-opus-5-5":{"effortLevel":"low"},
                    "claude-sonnet-5-6":{"effortLevel":"max"}}})),
            ] {
                let sent = commands(rig).len();
                match &before {
                    Some(before) => std::fs::write(&file, before.to_string()).unwrap(),
                    None => std::fs::remove_file(&file).unwrap(),
                }
                fx.answer_as_claude(rig, "high", [model, model]);
                let mut expected = before.unwrap_or(json!({}));
                expected["theme"] = json!("light");
                assert_eq!(fx.command().await, "effort 설정을 적용했습니다: `high`.");
                assert_eq!(shared(), expected, "effort");
                for enabled in [true, false] {
                    let notice = fx.toggle_fast().await;
                    assert_eq!(notice, format!("fast mode를 `{enabled}`로 적용했습니다."));
                    assert_eq!(shared(), expected, "fast {enabled}");
                }
                assert_eq!(
                    commands(rig)[sent..],
                    ["/effort high", "/fast on", "/fast off"]
                );
            }
            fx.answer_as_claude(rig, "medium", [model, model]);
            fx.command().await;
            assert_eq!(
                shared()["modelSettings"][model]["effortLevel"],
                "medium",
                "a level a person chose meanwhile stays"
            );
            fx.finish().await;
        })
    });
}

#[test]
fn fast_off_in_a_thread_relaunches_on_the_parent_model_only_when_the_old_session_ended_pg() {
    use crate::services::discord::health::HealthRegistry;
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    const PARENT: u64 = 1_489_000_000_007_940_002;
    let _settings = SettingsFixture::new(false);
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let allow_termination = |allowed| {
        let mut config = crate::config::Config::default();
        config.runtime.herdr_terminate_enabled = Some(allowed);
        crate::config_live_reload::install(config);
    };
    let (rig, core) = (HerdrRig::start(), FakeCore::start(HostKind::HerdrCore));
    let configured = CHANNEL.to_string();
    let core_threads = core.thread_installer((NODE, &configured, &ProviderKind::Claude), &[]);
    runtime_with(&rig, core_threads).block_on(async {
        let mut fx = Fixture::new(&rig).await;
        let registry = Arc::new(HealthRegistry::new());
        Arc::get_mut(&mut fx.shared).unwrap().health_registry = (&registry).into();
        registry.register("claude".into(), fx.shared.clone()).await;
        remember_thread_parent_for_tests(ChannelId::new(CHANNEL), ChannelId::new(PARENT));
        fx.channel_model(PARENT, "claude-opus-5-6");
        let mut record = fx.bound.clone();
        let pool = fx.shared.pg_pool.as_ref().unwrap();
        let _hosts = core.take_over_stored(pool, &mut record, &[]).await;
        let mut take = fx.claude_takes("high", ["claude-opus-5-6", "claude-opus-5-5"]);
        {
            let world = &mut core.world();
            world.sessions[0].cwd = json!("/work");
            world.sessions[0].report("idle");
            world.on_input = Some(Box::new(move |session| {
                if let Some(command) = session.typed.last() {
                    take(command);
                }
            }));
        }
        assert_eq!(
            fx.toggle_fast().await,
            "fast mode를 `true`로 적용했습니다. 모델이 바뀌었습니다: `claude-opus-5-5`."
        );

        allow_termination(false);
        let refused = fx.toggle_fast().await;
        assert!(core.world().sessions[0].live, "{refused}");
        assert_eq!(
            refused,
            "세션을 재시작하지 않았습니다. 현재 세션을 안전하게 확인할 수 없습니다."
        );
        assert_eq!(fx.next_launch().await.1, Some(true), "the live mode stays");

        allow_termination(true);
        let ended = fx.toggle_fast().await;
        assert!(!core.world().sessions[0].live, "{ended}");
        assert!(ended.contains("`claude-opus-5-6`"), "{ended}");
        assert!(ended.contains("기존 세션 종료를 확인했습니다."), "{ended}");
        assert_eq!(fx.next_launch().await.1, Some(false));
        let typed = core.world().sessions[0].typed.clone();
        assert_eq!(typed, ["/fast on"], "the relaunch needs no /fast off");
        fx.finish().await;
    });
}
