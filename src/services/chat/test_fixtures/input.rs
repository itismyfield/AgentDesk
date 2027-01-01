use crate::services::chat::SharedData;
#[cfg(unix)]
use crate::services::chat::state::make_shared_data_for_tests_with_ports;
#[cfg(unix)]
use std::sync::Arc;

pub fn queued_intervention(
    id: u64,
    text: impl Into<String>,
) -> crate::services::turn_orchestrator::Intervention {
    use crate::services::turn_orchestrator::test_support::queue_input;
    queue_input(id, 7, 1, text, std::time::Instant::now)
}

#[cfg(unix)]
pub struct StoredRuntime {
    authority: crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    base: std::path::PathBuf,
}

#[cfg(unix)]
impl StoredRuntime {
    pub fn at(root: &std::path::Path) -> Self {
        let base = root.canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        Self { authority, base }
    }

    pub fn attach(&self, shared: &SharedData) {
        use crate::services::chat::shared_state::ChannelOwners;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        let namespace = format!("{}/{}", shared.provider.as_str(), shared.token_hash);
        let root = ActivationRoot::activate(&self.authority, &self.base, &namespace).unwrap();
        let owners = ChannelOwners::new(root).unwrap();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
    }

    pub async fn restart(&self, previous: Arc<SharedData>) -> Arc<SharedData> {
        use crate::test_support::wait::{WAIT_CAP, poll_within};
        let mut next = make_shared_data_for_tests_with_ports(
            previous.pg_pool.clone(),
            Arc::default(),
            previous.runtime_ports,
        );
        let data = Arc::get_mut(&mut next).unwrap();
        data.provider = previous.provider.clone();
        data.token_hash = previous.token_hash.clone();
        let mut previous =
            Some(previous).filter(|old| old.restart.native_channel_owners.get().is_some());
        poll_within(
            async || {
                previous = previous.take().and_then(|old| Arc::try_unwrap(old).err());
                previous.as_ref().map_or(Ok(()), |old| {
                    Err(format!("predecessor SharedData strong references (including rig): {}", Arc::strong_count(old)))
                })
            },
            WAIT_CAP,
            "stored runtime predecessor release (inspect live-turn notice, reaction drain, registry)",
        ).await.unwrap();
        self.attach(&next);
        next
    }
}

#[cfg(unix)]
pub fn intake_request(
    channel: u64,
    message: u64,
) -> crate::services::cluster::intake_turn::IntakeRequest {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::cluster::intake_turn::{IntakeRequest, TurnKind};
    IntakeRequest {
        intake_outbox_id: None,
        channel_id: ChannelId::new(channel),
        user_msg_id: MessageId::new(message),
        source_message_ids: vec![],
        request_owner: UserId::new(7),
        request_owner_name: "author".into(),
        user_text: "raw\r\n_ WIP literal".into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: Some("raw quote".into()),
        has_reply_boundary: true,
        dm_hint: None,
        turn_kind: TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: true,
    }
}

pub(in crate::services::chat) const CHANNEL_NAME: &str = "adk-6233-clear-persist";
pub(in crate::services::chat) const SESSION_ID: &str = "provider-session-6233";

pub(in crate::services::chat) async fn seed_session(
    shared: &std::sync::Arc<SharedData>,
    channel_id: crate::domain::ids::ChannelId,
) {
    shared.core.lock().await.sessions.insert(
        channel_id,
        crate::services::chat::DiscordSession {
            session_id: Some(SESSION_ID.to_string()),
            memento_context_loaded: false,
            selector_generation: 0,
            memento_reflected: false,
            current_path: None,
            history: Vec::new(),
            pending_uploads: Vec::new(),
            cleared: false,
            channel_id: Some(channel_id.get()),
            channel_name: Some(CHANNEL_NAME.to_string()),
            category_name: None,
            last_active: tokio::time::Instant::now(),
            worktree: None,
            born_generation: shared.restart.current_generation,
        },
    );
}

#[cfg(unix)]
pub mod canary {

    use crate::domain::ids::ChannelId;

    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
    };
    use crate::db::dispatched_sessions::HookSessionUpsert;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::SharedData;
    use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
    use crate::services::provider_hosting::ForcedHosting;
    use crate::services::session_host;
    use crate::services::tui_o::turn_mode::TestConfirmation;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_events as p5};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    pub(in crate::services::chat) const NATIVE_ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";
    pub(in crate::services::chat) const PROMPT: &str =
        "canary clear before the first new input\n한글";
    pub(in crate::services::chat) const TEST_BOT: &str = "e51-isolated-test-bot";

    struct Isolation {
        _dedupe: std::sync::MutexGuard<'static, ()>,
        _live: crate::config_live_reload::TestLiveGuard,
    }

    pub struct CanaryFixture {
        pub shared: Arc<SharedData>,
        pub old_source: p5::SourceId,
        pub root: tempfile::TempDir,
        _confirmation: TestConfirmation,
        _database: TestPostgresDb,
        _hosts: crate::config::session_hosts::ForcedSessionHosts,
        _env: [crate::config::TestEnvVarGuard; 2],
        _host_env: Option<crate::config::TestEnvVarGuard>,
        _hosting: ForcedHosting,
        _isolation: Isolation,
    }

    impl CanaryFixture {
        pub(in crate::services::chat) async fn new() -> Self {
            Self::build_with_host(None).await
        }

        pub async fn build_with_host(host: Option<&str>) -> Self {
            let environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
            let live = crate::config_live_reload::test_live_guard(environment);
            let host_env = Some(
                crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                    "AGENTDESK_INSTANCE_ID",
                    std::ffi::OsStr::new(host.unwrap_or("")),
                ),
            );
            let dedupe_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let isolation = Isolation {
                _dedupe: dedupe_lock,
                _live: live,
            };
            let (root, env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
            let hosts = crate::config::session_hosts::force_for_test(None, &[]);
            let workspace = serde_json::to_string(root.path()).unwrap();
            let yaml = format!(
                "server: {{}}\ndiscord:\n  bots:\n    codex: {{token: '{TEST_BOT}', provider: codex}}\nagents:\n  - id: clear-canary\n    name: clear-canary\n    provider: codex\n    channels:\n      codex: {{id: '{CANARY_CHANNEL}', name: adk-codex-tui-e2e, workspace: {workspace}, runtime: tui}}\n"
            );
            let mut config: crate::config::Config = serde_yaml::from_str(&yaml).unwrap();
            config.session_hosts =
                crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
            fs::write(root.path().join("config.yaml"), &yaml).unwrap();
            let disk = crate::runtime_layout::config_file_path(root.path());
            fs::create_dir_all(disk.parent().unwrap()).unwrap();
            fs::write(disk, &yaml).unwrap();
            let hosting = ForcedHosting::install(&config);
            crate::config_live_reload::install(config);
            assert_eq!(
                crate::services::chat::settings::resolve_workspace(
                    ChannelId::new(CANARY_CHANNEL),
                    None,
                ),
                Some(root.path().display().to_string()),
                "boot without a core session resolves the configured workspace",
            );
            assert_eq!(
                crate::services::provider_hosting::resolve_provider_session_selection_with_channel(
                    &ProviderKind::Codex,
                    true,
                    Some(CANARY_CHANNEL),
                )
                .driver,
                crate::services::provider_hosting::ProviderSessionDriver::TuiHosting,
                "the fixture must execute the real direct TUI launch rather than a wrapper",
            );
            dedupe::reset_state_for_tests();
            p5::set_test_root(Some(root.path()));
            let sessions = root.path().join("sessions");
            fs::create_dir(&sessions).unwrap();
            let context = BindingContext {
                schema: 1,
                provider: "codex".into(),
                created_at: chrono::Utc::now(),
                execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
                tmux_session: CANARY_TMUX.into(),
                channel_id: Some(CANARY_CHANNEL),
                owner_runtime_root: session_host::current_tmux_owner_marker(),
                host: host.map(str::to_owned),
                expected_native_session_id: None,
                launch_mode: "fresh".into(),
                provider_root: Some(sessions.canonicalize().unwrap()),
                first_prompt_digest: Some(format!(
                    "sha256:{:x}",
                    Sha256::digest(PROMPT.as_bytes())
                )),
                source_policy: None,
                resume_start: None,
            };
            let prepared = PreparedIncarnation::create(context.clone()).unwrap();
            crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
                CANARY_TMUX,
                Some(&prepared),
            )
            .unwrap();
            dedupe::register_tmux_channel(CANARY_TMUX, CANARY_CHANNEL);
            let native = context
                .provider_root
                .as_ref()
                .unwrap()
                .join(format!("rollout-{NATIVE_ID}.jsonl"));
            let at = (context.created_at + chrono::Duration::seconds(1)).to_rfc3339();
            let metadata = json!({"type":"session_meta", "timestamp":at, "payload":{
            "id":NATIVE_ID,"timestamp":at,"cwd":root.path(),
            "source":"cli","originator":"codex_cli_rs"}});
            fs::write(&native, format!("{metadata}\n")).unwrap();
            crate::services::codex_tui::session::install_codex_tui_runtime_binding(
                CANARY_TMUX,
                Some(0),
                dedupe::TuiRuntimeBinding::codex(&native, Some(NATIVE_ID.into()), 0, (None, None)),
            );
            let p5::BindingTarget::Source(old_source) = p5::binding_events_since(CANARY_CHANNEL, 0)
                .unwrap()
                .pop()
                .unwrap()
                .new
            else {
                panic!("missing launch source")
            };
            let database = TestPostgresDb::create().await;
            let pool = database.connect_and_migrate().await;
            let mut shared =
                crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool));
            Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
            shared.settings.write().await.provider = ProviderKind::Codex;
            let channel = ChannelId::new(CANARY_CHANNEL);
            super::seed_session(&shared, channel).await;
            {
                let mut core = shared.core.lock().await;
                let session = core.sessions.get_mut(&channel).unwrap();
                session.channel_name = Some("adk-codex-tui-e2e".into());
                session.session_id = Some(NATIVE_ID.into());
                session.current_path = Some(root.path().display().to_string());
            }
            let key = crate::services::chat::adk_session::build_namespaced_session_key(
                &shared.token_hash,
                &ProviderKind::Codex,
                CANARY_TMUX,
            );
            let channel_text = CANARY_CHANNEL.to_string();
            upsert_hook_session_with_identity_pg(
                shared.pg_pool.as_ref().unwrap(),
                HookSessionUpsert {
                    session_key: &key,
                    instance_id: Some("clear-canary"),
                    agent_id: None,
                    provider: "codex",
                    status: "idle",
                    session_info: None,
                    model: None,
                    tokens: None,
                    cwd: None,
                    thread_channel_id: None,
                    channel_id: Some(&channel_text),
                    claude_session_id: None,
                    raw_provider_session_id: Some(NATIVE_ID),
                    turn_start_nonce: None,
                    dispatched_origin: false,
                },
                Some(CanonicalSessionIdentity {
                    kind: SessionIdentityKind::DiscordChannel,
                    discord_token_hash: &shared.token_hash,
                    channel_id: &channel_text,
                }),
            )
            .await
            .unwrap();
            Self {
                shared,
                old_source,
                root,
                _confirmation: TestConfirmation::new(CANARY_CHANNEL),
                _database: database,
                _hosts: hosts,
                _env: env,
                _host_env: host_env,
                _hosting: hosting,
                _isolation: isolation,
            }
        }

        pub fn scoped_test_env(
            &self,
            key: &'static str,
            value: &std::ffi::OsStr,
        ) -> crate::config::TestEnvVarGuard {
            crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(key, value)
        }
    }

    impl Drop for CanaryFixture {
        fn drop(&mut self) {
            p5::forget_channel_for_tests(CANARY_CHANNEL);
            p5::set_test_root(None);
            dedupe::reset_state_for_tests();
        }
    }
}

#[cfg(unix)]
pub(in crate::services::chat) mod hosted_postlude {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::{
        SharedData, krx_session_host_test_host::hosted_termination_rig as hosted,
    };
    use crate::services::cluster::intake_router_hook::owner_record::cleanup::tests::Fixture;
    use crate::services::session_host;
    use serde_json::json;
    use std::sync::Arc;
    #[derive(Clone, Copy, PartialEq)]
    pub(crate) enum Selector {
        Absent,
        Successor,
        AgyProcess,
        OtherExecution,
        OldNonce,
    }

    pub(crate) fn boot(
        name: &str,
        channel: u64,
        _selector: Selector,
    ) -> Option<(hosted::P11TerminationRig, tokio::runtime::Runtime)> {
        if !hosted::in_child(name, channel) {
            return None;
        }
        let rig = hosted::P11TerminationRig::boot(channel);
        rig.thread_installer()();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(rig.thread_installer())
            .build()
            .unwrap();
        Some((rig, runtime))
    }

    pub(crate) async fn bound(
        rig: &hosted::P11TerminationRig,
        channel: u64,
        selector: Selector,
        make_shared: impl FnOnce(Option<sqlx::PgPool>) -> Arc<SharedData>,
    ) -> (Fixture, Arc<SharedData>, String, hosted::LiveSwitches) {
        let hash = "discord_6772d0000000a0d3";
        let provider = ProviderKind::Claude;
        let logical = provider.build_tmux_session_name("e07");
        let name = provider.as_str();
        let key = format!("{name}/{hash}/{}:{logical}", hosted::NODE);
        let mut binding = json!({"host":"herdr_core","endpoint":hosted::NODE,"owner":logical,
        "root":session_host::current_tmux_owner_marker(),"execution_nonce":hosted::EXECUTION});
        match selector {
            Selector::AgyProcess => binding["host"] = json!("process"),
            Selector::OldNonce => {
                binding["execution_nonce"] = json!(uuid::Uuid::new_v4().simple().to_string())
            }
            _ => {}
        }
        let fx = Fixture::on_executor(channel, name, Some(binding), hosted::NODE).await;
        let mut shared = make_shared(Some(fx.pool.clone()));
        let data = Arc::get_mut(&mut shared).unwrap();
        data.token_hash = hash.into();
        data.provider = provider.clone();
        let switches = rig
            .bind(&fx.pool, hash, &key, hosted::HostedState::Bound)
            .await;
        sqlx::query("INSERT INTO session_key_aliases(session_key,session_id) SELECT $1,id FROM sessions WHERE session_key=$2")
        .bind(&logical).bind(&key).execute(&fx.pool).await.unwrap();
        (fx, shared, key, switches)
    }
}
