use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::turn_presence::activity::tests::BindingRoot;

pub type MakeShared = fn(Option<sqlx::PgPool>) -> Arc<SharedData>;

#[cfg(any(test, feature = "test-support"))]
const SHARED: MakeShared = crate::services::discord::make_shared_data_for_tests_with_storage;

pub async fn verdict_for_tests(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<String, String> {
    let ports = Arc::new(LivePorts {
        root: crate::services::tui_prompt_dedupe::binding_events::test_root(),
    });
    let (snapshot, next) = Snapshot::collect_pair(shared, provider, channel, ports).await?;
    if !snapshot.same_inputs(&next) {
        return Err("superseded".into());
    }
    Ok(format!("{:?}", snapshot.verdict(shared)))
}

pub struct Rig {
    pub shared: Arc<SharedData>,
    pub channel: ChannelId,
    pub config: Config,
    pub root: tempfile::TempDir,
    _binding: BindingRoot,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _namespace: crate::config::TestEnvVarGuard,
    _root_env: crate::config::TestEnvVarGuard,
    db: TestPostgresDb,
    _live: crate::config_live_reload::TestLiveGuard,
}
impl Rig {
    pub fn name(&self) -> String {
        ProviderKind::Claude.build_tmux_session_name(&format!("s1e-{}", self.channel))
    }
    pub fn pool(&self) -> &sqlx::PgPool {
        self.shared.pg_pool.as_ref().unwrap()
    }
    pub async fn close(self) {
        let drain = async {
            crate::services::discord::pg_wakeup::close_fixture_pool(self.pool()).await;
            self.db.assert_disconnected().await;
        };
        crate::test_support::wait::await_within(drain, std::time::Duration::from_secs(15)).await;
        self.db.drop().await;
    }
    pub fn watch(&self) -> Arc<Mutex<Watch>> {
        Arc::new(Mutex::new(Watch::default()))
    }
    pub fn ports(&self) -> Arc<LivePorts> {
        Arc::new(LivePorts {
            root: Some(self.root.path().to_owned()),
        })
    }
    pub async fn bind_transcript(
        &self,
        provider: &ProviderKind,
        path: &std::path::Path,
    ) -> crate::services::tui_o::turn_mode::TestConfirmation {
        use crate::services::tui_prompt_dedupe::{
            TuiRuntimeBinding, register_tmux_runtime_binding,
        };

        let name = provider.build_tmux_session_name(&format!("s1e-{}", self.channel));
        let nonce = crate::services::tmux_common::spawn_markers::write_spawn_nonce(&name).unwrap();
        self.admit_transcript_execution(provider, &name, &nonce)
            .await;
        super::super::super::tests::log_turn_source(
            provider,
            self.channel.get(),
            &name,
            &nonce,
            path,
        );
        register_tmux_runtime_binding(
            &name,
            TuiRuntimeBinding {
                runtime_kind: match provider {
                    ProviderKind::Claude => {
                        crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui
                    }
                    ProviderKind::Codex => {
                        crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
                    }
                    _ => unreachable!(),
                },
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("parent".into()),
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        crate::services::tui_o::turn_mode::TestConfirmation::new(self.channel.get())
    }
    pub async fn admit_transcript_execution(
        &self,
        provider: &ProviderKind,
        name: &str,
        nonce: &str,
    ) {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLocation, test_support::record,
        };
        let endpoint = crate::config::session_hosts::core_endpoint(self.channel.get()).unwrap();
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: self.shared.token_hash.clone(),
            channel_id: self.channel.to_string(),
            logical_key: name.into(),
            owner_node: endpoint.execution_node.clone(),
            runtime_root: self.root.path().display().to_string(),
        };
        let mut execution = record(&owner, nonce, HostedState::Bound);
        execution.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
        execution.location = Some(HostedLocation {
            host: "herdr_core".into(),
            execution_node: endpoint.execution_node.clone(),
            endpoint_config_key: endpoint.key,
            socket_addr: endpoint.socket_path.display().to_string(),
            named_session: crate::domain::provider::naming::build_hosted_session_name(
                self.channel.get(),
            ),
            pane_id: "p-1".into(),
        });
        let key =
            adk_session::build_namespaced_session_key(&self.shared.token_hash, provider, name);
        crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
            self.shared.pg_pool.as_ref().unwrap(),
            &key,
            self.channel.get(),
            &self.shared.token_hash,
            Some(serde_json::to_value(execution).unwrap()),
        )
        .await;
        sqlx::query("UPDATE sessions SET provider = $1 WHERE session_key = $2")
            .bind(provider.as_str())
            .bind(&key)
            .execute(self.pool())
            .await
            .unwrap();
        crate::services::tui_prompt_dedupe::admit_hosted_execution(name, nonce);
    }
    async fn seed_retired(&self) {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLocation, test_support::record,
        };
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: self.shared.token_hash.clone(),
            channel_id: self.channel.to_string(),
            logical_key: self.name(),
            owner_node: "test-node".into(),
            runtime_root: self.root.path().display().to_string(),
        };
        let boot =
            crate::config::session_hosts::BootSessionHosts::from_config(&self.config).unwrap();
        let endpoint = boot.core_endpoint(self.channel.get()).unwrap();
        let mut execution = record(&owner, "retired", HostedState::Retired);
        execution.location = Some(HostedLocation {
            host: "herdr_core".into(),
            execution_node: endpoint.execution_node.clone(),
            endpoint_config_key: endpoint.key.clone(),
            socket_addr: endpoint.socket_path.display().to_string(),
            named_session: crate::domain::provider::naming::build_hosted_session_name(
                self.channel.get(),
            ),
            pane_id: "p-1".into(),
        });
        let key = adk_session::build_namespaced_session_key(
            &self.shared.token_hash,
            &ProviderKind::Claude,
            &self.name(),
        );
        crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_hashed(
            self.shared.pg_pool.as_ref().unwrap(),
            &key,
            self.channel.get(),
            &self.shared.token_hash,
            Some(serde_json::to_value(execution).unwrap()),
        )
        .await;
    }
    pub fn history(&self, name: &str) {
        use crate::services::tui_prompt_dedupe::binding_events as p5;
        let path = self.root.path().join("old.jsonl");
        std::fs::write(&path, "{}\n").unwrap();
        let source =
            crate::services::tui_o::shadow::binding_reader::source_id_for("parent", &path).unwrap();
        let now = chrono::Utc::now();
        let event = p5::BindingEvent {
            seq: 1,
            channel_id: self.channel.get(),
            provider: "claude".into(),
            tmux_session: name.into(),
            execution_nonce: Some("old".into()),
            old: None,
            new: p5::BindingTarget::Source(source),
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: now,
            },
            committed_at: now,
        };
        let dir = self.root.path().join(p5::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{}.log", self.channel)),
            format!("{}\n", serde_json::to_string(&event).unwrap()),
        )
        .unwrap();
    }
}

impl Rig {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn new(id: u64, hosted: bool, retired: bool) -> Self {
        Self::new_on(SHARED, id, hosted, retired).await
    }
    pub async fn hosted_for(id: u64, provider: &ProviderKind) -> Self {
        let mut rig = Self::new(id, true, false).await;
        if *provider != ProviderKind::Claude {
            let agent = &mut rig.config.agents[0];
            let channel = agent.channels.get("claude").unwrap().clone();
            agent.provider = provider.as_str().to_owned();
            agent.channels = crate::config::AgentChannels::new().with(provider.as_str(), channel);
            crate::config_live_reload::install(rig.config.clone());
            let config_path = crate::runtime_layout::config_file_path(rig.root.path());
            std::fs::write(config_path, serde_yaml::to_string(&rig.config).unwrap()).unwrap();
            Arc::get_mut(&mut rig.shared).unwrap().provider = provider.clone();
            rig.shared.settings.write().await.provider = provider.clone();
        }
        rig
    }
    #[cfg(any(test, feature = "test-support"))]
    pub async fn with_live_guard(
        id: u64,
        hosted: bool,
        retired: bool,
        live: crate::config_live_reload::TestLiveGuard,
    ) -> Self {
        Self::with_live_guard_on(SHARED, id, hosted, retired, live).await
    }
    pub fn with_owner_wake_probe(mut self) -> Self {
        Arc::get_mut(&mut self.shared)
            .unwrap()
            .router_ports
            .owner_wake = |_, _| {};
        self
    }
    pub async fn new_on(make: MakeShared, id: u64, hosted: bool, retired: bool) -> Self {
        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        Self::with_live_guard_on(make, id, hosted, retired, live).await
    }
    pub async fn with_live_guard_on(
        make: MakeShared,
        id: u64,
        hosted: bool,
        retired: bool,
        live: crate::config_live_reload::TestLiveGuard,
    ) -> Self {
        Self::with_schema_on(make, id, hosted, retired, live, None).await
    }
    pub async fn with_schema_on(
        make: MakeShared,
        id: u64,
        hosted: bool,
        retired: bool,
        live: crate::config_live_reload::TestLiveGuard,
        version: Option<i64>,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let root_env = set("AGENTDESK_ROOT_DIR", root.path());
        let namespace = set("TMUX_TMPDIR", &root.path().canonicalize().unwrap());
        let target = [(id, "test-node")];
        let hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            if hosted { &target } else { &[] },
        );
        let mut config: Config = serde_yaml::from_str(&format!("server: {{}}\ncluster: {{enabled: true, instance_id: test-node, gateway_preferred_instance_id: test-node}}\nagents:\n  - id: fixture\n    name: fixture\n    provider: claude\n    channels:\n      claude: {{id: '{id}', name: s1e-{id}, runtime: tui}}\n")).unwrap();
        config.session_hosts =
            crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
        crate::config_live_reload::install(config.clone());
        let config_path = crate::runtime_layout::config_file_path(root.path());
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(config_path, serde_yaml::to_string(&config).unwrap()).unwrap();
        let db = TestPostgresDb::create().await;
        let pool = if let Some(version) = version {
            let pool = crate::db::postgres::connect_test_pool(&db.database_url, "presence upgrade")
                .await
                .unwrap();
            sqlx::migrate!("../../migrations/postgres")
                .run_to(version, &pool)
                .await
                .unwrap();
            pool
        } else {
            db.connect_and_migrate().await
        };
        let shared = make(Some(pool));
        let channel = ChannelId::new(id);
        crate::services::discord::host_defer_gate::tests::map_channel(
            &shared,
            channel,
            &format!("s1e-{id}"),
        )
        .await;
        let binding = BindingRoot::enter(root.path());
        let rig = Self {
            shared,
            channel,
            config,
            root,
            _binding: binding,
            _hosts: hosts,
            _live: live,
            _namespace: namespace,
            _root_env: root_env,
            db,
        };
        if retired {
            rig.seed_retired().await;
        }
        rig
    }
}
