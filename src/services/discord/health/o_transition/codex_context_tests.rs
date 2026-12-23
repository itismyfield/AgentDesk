use super::*;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use crate::services::tui_prompt_dedupe::binding_events::{
    self as p5, BindingCause, BindingEvent, BindingEvidence, BindingTarget,
};
use serde_json::json;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

#[path = "codex_retention_e2e_tests.rs"]
mod retention_e2e;

const CHANNEL: u64 = 7;
const ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";
pub(crate) struct Fixture {
    _config: crate::config::TestEnvVarGuard,
    _host: crate::config::TestEnvVarGuard,
    _p5: crate::config::TestEnvVarGuard,
    context: BindingContext,
    pub(crate) source: crate::services::tui_o::shadow::SourceId,
    // Release the environment lock only after all other guards restore their values.
    _root: crate::config::TestRuntimeRootGuard,
}
impl Fixture {
    pub(crate) fn new() -> Self {
        Self::with_policy(None)
    }

    fn with_policy(source_policy: Option<String>) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let runtime_root = crate::config::runtime_root().unwrap();
        let config = runtime_root.join("config.yaml");
        std::fs::write(
            &config,
            format!(
                "server: {{}}\ncluster: {{instance_id: bo-test-host}}\ndata: {{dir: {}}}\n",
                serde_json::to_string(&runtime_root.join("data")).unwrap(),
            ),
        )
        .unwrap();
        let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &config,
        );
        let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            std::ffi::OsStr::new("bo-test-host"),
        );
        let p5 = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_TEST_CODEX_BINDING_ROOT",
            &runtime_root,
        );
        p5::set_test_root(Some(&runtime_root));
        let tmux = "AgentDesk-codex-bo-observe";
        let native = runtime_root.join("native");
        std::fs::create_dir_all(&native).unwrap();
        let native = native.canonicalize().unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: "a".repeat(32),
            tmux_session: tmux.into(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: runtime_root.display().to_string(),
            host: context::stable_host_identity(),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(native.clone()),
            first_prompt_digest: None,
            source_policy,
            resume_start: None,
        };
        PreparedIncarnation::create(context.clone()).unwrap();
        let source_path = native.join(format!("rollout-test-{ID}.jsonl"));
        std::fs::write(&source_path, format!("{}\n", json!({"type":"session_meta", "payload": {"id": ID, "cwd": "/test", "source":"cli", "timestamp": chrono::Utc::now().to_rfc3339()}}))).unwrap();
        let meta = std::fs::metadata(&source_path).unwrap();
        let source = crate::services::tui_o::shadow::SourceId {
            session_id: ID.into(),
            path: source_path,
            dev: meta.dev(),
            ino: meta.ino(),
        };
        std::fs::create_dir_all(PathBuf::from(tc::tmux_owner_path(tmux)).parent().unwrap())
            .unwrap();
        std::fs::write(
            tc::tmux_owner_path(tmux),
            session_host::current_tmux_owner_marker(),
        )
        .unwrap();
        std::fs::write(
            session_host::session_temp_path(tmux, "spawn_nonce"),
            &context.execution_nonce,
        )
        .unwrap();
        dedupe::register_tmux_channel(tmux, CHANNEL);
        dedupe::register_tmux_runtime_binding(
            tmux,
            dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::CodexTui,
                output_path: source.path.display().to_string(),
                session_id: Some(ID.into()),
                relay_output_path: None,
                input_fifo_path: None,
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let event = BindingEvent {
            seq: 1,
            channel_id: CHANNEL,
            provider: "codex".into(),
            tmux_session: tmux.into(),
            execution_nonce: Some(context.execution_nonce.clone()),
            old: None,
            new: BindingTarget::Source(source.clone()),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: Some("session_start".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        std::fs::create_dir_all(runtime_root.join("binding_events")).unwrap();
        std::fs::write(
            runtime_root.join(format!("binding_events/{CHANNEL}.log")),
            format!("{}\n", serde_json::to_string(&event).unwrap()),
        )
        .unwrap();
        Self {
            _config: config,
            _host: host,
            _p5: p5,
            context,
            source,
            _root: root,
        }
    }
    fn binding(&self) -> dedupe::TuiRuntimeBinding {
        dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::CodexTui,
            output_path: self.source.path.display().to_string(),
            session_id: Some(self.source.session_id.clone()),
            relay_output_path: None,
            input_fifo_path: None,
            last_offset: 0,
            relay_last_offset: None,
        }
    }

    async fn connect_test_pool_hosted(&self) -> HostedFixture {
        use crate::config::session_hosts::{EndpointConfig, EndpointMode, force_config_for_test};
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support as rows};
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
        let rig = HerdrRig::start();
        rig.show_panes(&[PHYSICAL]);
        rig.run_provider(
            &context::context_path("codex", &self.context.execution_nonce).unwrap(),
            false,
        );
        let mut config: crate::config::Config = serde_json::from_value(json!({
            "server": {}, "cluster": {"instance_id": NODE},
            "agents": [{"id": "codex", "name": "Codex", "channels": {
                "codex": {"id": CHANNEL.to_string(), "runtime": "tui"}}}]
        }))
        .unwrap();
        let layout = &mut config.session_hosts.herdr;
        layout.channels.insert(CHANNEL.to_string(), ENDPOINT.into());
        layout.endpoints.insert(
            ENDPOINT.into(),
            EndpointConfig {
                mode: EndpointMode::LegacyDedicated,
                execution_node: NODE.into(),
                socket_path: rig.socket().to_owned(),
                herdr_home: rig.socket().parent().unwrap().to_owned(),
                herdr_session: SESSION.into(),
            },
        );
        let hosts = force_config_for_test(&config);
        let registry = rig.registry_as_on_this_thread(NODE, ENDPOINT, rig.socket(), SESSION);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool));
        Arc::get_mut(&mut shared).unwrap().provider =
            crate::services::provider::ProviderKind::Codex;
        {
            let mut settings = shared.settings.write().await;
            settings.provider = crate::services::provider::ProviderKind::Codex;
            settings.allowed_channel_ids = vec![CHANNEL];
        }
        let mut owner = rows::owner(&CHANNEL.to_string());
        owner.provider = "codex".into();
        owner.discord_token_hash = shared.token_hash.clone();
        owner.logical_key = self.context.tmux_session.clone();
        owner.runtime_root = self.context.owner_runtime_root.clone();
        owner.owner_node = NODE.into();
        let mut row = rows::record(&owner, &self.context.execution_nonce, HostedState::Bound);
        let location = row.location.as_mut().unwrap();
        location.pane_id = PHYSICAL.into();
        location.execution_node = NODE.into();
        location.endpoint_config_key = ENDPOINT.into();
        location.named_session = SESSION.into();
        location.socket_addr = rig.socket().display().to_string();
        let mut expected = rig.expected(&self.context.execution_nonce);
        expected.binding_provider = "codex".into();
        row.expected = Some(expected);
        let key = format!(
            "codex/{}/{NODE}:{}",
            shared.token_hash, self.context.tmux_session
        );
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3, $4)")
            .bind(key)
            .bind(&shared.token_hash)
            .bind(CHANNEL.to_string())
            .bind(serde_json::to_value(row).unwrap())
            .execute(shared.pg_pool.as_ref().unwrap())
            .await
            .unwrap();
        dedupe::install_herdr_execution(&self.context.tmux_session, &self.context.execution_nonce);
        dedupe::admit_herdr_execution(&self.context.tmux_session, &self.context.execution_nonce);
        HostedFixture {
            shared,
            rig,
            _hosts: hosts,
            _registry: registry,
            db,
        }
    }

    fn append_native_source(&self, previous: Option<p5::SourceId>) {
        use std::io::Write;
        let path = crate::config::runtime_root()
            .unwrap()
            .join(format!("binding_events/{CHANNEL}.log"));
        let seq = std::fs::read_to_string(&path).unwrap().lines().count() as u64 + 1;
        let event = BindingEvent {
            seq,
            channel_id: CHANNEL,
            provider: "codex".into(),
            tmux_session: self.context.tmux_session.clone(),
            execution_nonce: Some(self.context.execution_nonce.clone()),
            old: previous,
            new: BindingTarget::Source(self.source.clone()),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: Some("session_start".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(file, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        p5::forget_channel_for_tests(CHANNEL);
    }
    fn observe(&self, prepared: &Prepared) -> Result<model::Inputs, String> {
        session_host::with_tmux_source_authority(&prepared.tmux, |authority| {
            prepared.observer.observe(authority)
        })
    }
}
const NODE: &str = "bo-test-host";
const ENDPOINT: &str = "bo-test-endpoint";
const SESSION: &str = "agentdesk";
const PHYSICAL: &str = "w1-1";

struct HostedFixture {
    shared: Arc<SharedData>,
    rig: session_host::herdr_socket_rig_tests::HerdrRig,
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _registry: session_host::herdr_registry::ForcedRegistry,
    db: crate::db::test_postgres_db::TestPostgresDb,
}

impl HostedFixture {
    async fn finish(self) {
        self.shared.pg_pool.as_ref().unwrap().close().await;
        self.db.drop().await;
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        dedupe::reset_state_for_tests();
        p5::forget_channel_for_tests(CHANNEL);
        p5::set_test_root(None);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn codex_sweep_timeout_keeps_later_observations_running_pg() {
    let fixture = Fixture::new();
    let host = fixture.connect_test_pool_hosted().await;
    let registry = HealthRegistry::new();
    registry.register("codex".into(), host.shared.clone()).await;
    crate::services::tui_o::writer::test_support::codex_ready::with_blocked_codex(
        |ready, mut waiting| async move {
            use super::super::automatic::test_support;
            for _ in 0..2 {
                let sweep = test_support::codex_sweep_for_test(&registry, &ready, CHANNEL);
                let (result, ()) = tokio::join!(sweep, async {
                    tokio::time::timeout(std::time::Duration::from_secs(30), waiting.recv())
                        .await
                        .unwrap()
                        .expect("actual Inspect reached the blocked actor");
                    tokio::time::pause();
                    tokio::time::advance(std::time::Duration::from_secs(90)).await;
                    tokio::time::resume();
                });
                assert_eq!(result.unwrap_err(), "codex_inspect_timeout");
                assert_eq!(
                    test_support::codex_skips_for_test(),
                    std::collections::BTreeMap::from([("codex_inspect_timeout".into(), 1)])
                );
            }
        },
    )
    .await;
    host.finish().await;
}

#[test]
fn codex_child_transition_observes_the_bound_rollout() {
    let fixture = Fixture::with_policy(Some("codex_thread_writer:8".into()));
    let binding =
        session_host::with_tmux_source_authority(&fixture.context.tmux_session, current_binding)
            .unwrap();
    assert_eq!(binding.session_id.as_deref(), Some(ID));
    assert_eq!(PathBuf::from(binding.output_path), fixture.source.path);
}

#[tokio::test(flavor = "current_thread")]
async fn codex_refresh_rechecks_host_inventory_and_final_publication_pg() {
    let fixture = Fixture::new();
    let host = fixture.connect_test_pool_hosted().await;
    let prepared = prepare(&HealthRegistry::new(), host.shared.clone(), CHANNEL)
        .await
        .unwrap();
    let refreshed = Prepared {
        tmux: prepared.tmux.clone(),
        nonce: prepared.nonce.clone(),
        observer: prepared.observer.refresh().await.unwrap(),
    };
    assert_eq!(fixture.observe(&refreshed).unwrap().current, fixture.source);
    host.rig.show_panes(&[PHYSICAL, "w1-2"]);
    assert_eq!(
        fixture.observe(&refreshed).err().as_deref(),
        Some("unassigned Herdr pane in complete census")
    );
    host.rig.show_panes(&[PHYSICAL]);
    assert_eq!(fixture.observe(&refreshed).unwrap().current, fixture.source);
    let path = session_host::session_temp_path(&prepared.tmux, "spawn_nonce");
    std::fs::write(&path, "b".repeat(32)).unwrap();
    assert_eq!(
        fixture.observe(&refreshed).err().as_deref(),
        Some("current Codex publication/context changed")
    );
    std::fs::write(path, &prepared.nonce).unwrap();
    let replacement = fixture.source.path.with_extension("tracked-replacement");
    std::fs::copy(&fixture.source.path, &replacement).unwrap();
    std::fs::rename(replacement, &fixture.source.path).unwrap();
    assert_eq!(
        fixture.observe(&refreshed).err().as_deref(),
        Some("current native descriptor changed")
    );
    host.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn pg_configured_herdr_production_prepare_is_complete_and_extra_pane_is_unknown() {
    let fixture = Fixture::new();
    let host = fixture.connect_test_pool_hosted().await;
    let prepared = prepare(&HealthRegistry::new(), host.shared.clone(), CHANNEL)
        .await
        .unwrap();
    assert_actual_codex_sweep(&fixture, host.shared.clone()).await;
    assert!(matches!(
        fixture.observe(&prepared).unwrap().target.host_path,
        model::HostPath::Herdr { .. }
    ));
    host.rig.show_panes(&[PHYSICAL, "w1-2"]);
    let refused = prepare(&HealthRegistry::new(), host.shared.clone(), CHANNEL)
        .await
        .err()
        .unwrap();
    assert_eq!(refused.component.as_str(), "host_inventory");
    assert!(host.rig.sends().is_empty());
    host.finish().await;
}

async fn assert_actual_codex_sweep(fixture: &Fixture, shared: Arc<SharedData>) {
    shared.settings.write().await.allowed_channel_ids = vec![CHANNEL];
    let registry = HealthRegistry::new();
    registry.register("codex".into(), shared).await;
    crate::services::tui_o::writer::test_support::codex_ready::with_ready_codex(
        fixture.source.clone(),
        CHANNEL,
        |ready| async move {
            let reply = super::super::automatic::test_support::codex_sweep_for_test(
                &registry, &ready, CHANNEL,
            )
            .await
            .unwrap();
            assert!(reply.refused.is_none(), "{reply:?}");
            let diagnostics = serde_json::to_value(reply.diagnostics.as_ref().unwrap()).unwrap();
            assert!(
                diagnostics["codex"]["Complete"].is_object(),
                "{diagnostics}"
            );
            assert!(
                reply.hops.is_empty(),
                "the current admitted source is never a retirement hop"
            );
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn verified_fresh_durable_source_and_marker_reach_actual_codex_sweep_pg() {
    let mut fixture = Fixture::new();
    let predecessor = fixture.source.clone();
    let fresh_id = "019e660d-4859-7522-9cee-8ba7c4e7c744";
    let mut next = fixture.context.clone();
    next.execution_nonce = "b".repeat(32);
    next.created_at = chrono::Utc::now();
    PreparedIncarnation::create(next.clone()).unwrap();
    fixture.context = next;
    std::fs::write(
        session_host::session_temp_path(&fixture.context.tmux_session, "spawn_nonce"),
        &fixture.context.execution_nonce,
    )
    .unwrap();
    let fresh_path = fixture
        .context
        .provider_root
        .as_ref()
        .unwrap()
        .join(format!("rollout-fresh-{fresh_id}.jsonl"));
    std::fs::write(&fresh_path, format!("{}\n", json!({"type":"session_meta", "payload": {"id": fresh_id, "cwd": "/test", "source":"cli", "timestamp": chrono::Utc::now().to_rfc3339()}}))).unwrap();
    let meta = std::fs::metadata(&fresh_path).unwrap();
    fixture.source = p5::SourceId {
        session_id: fresh_id.into(),
        path: fresh_path,
        dev: meta.dev(),
        ino: meta.ino(),
    };
    let host = fixture.connect_test_pool_hosted().await;
    let before_publication = prepare(&HealthRegistry::new(), host.shared.clone(), CHANNEL).await;
    assert_eq!(
        before_publication.err().unwrap().component.as_str(),
        "hosted_execution"
    );
    dedupe::register_launched_tmux_runtime_binding(
        &fixture.context.tmux_session,
        fixture.binding(),
    );
    let history = p5::codex::observe_channel(CHANNEL, census::LIMIT).unwrap();
    assert_eq!(history.events.len(), 2);
    assert_eq!(history.events[0].new, BindingTarget::Source(predecessor));
    assert_eq!(
        history.events[1].execution_nonce.as_deref(),
        Some(fixture.context.execution_nonce.as_str())
    );
    assert_eq!(
        history.events[1].new,
        BindingTarget::Source(fixture.source.clone())
    );
    let log = crate::config::runtime_root()
        .unwrap()
        .join(format!("binding_events/{CHANNEL}.log"));
    let before = std::fs::read(&log).unwrap();
    assert_actual_codex_sweep(&fixture, host.shared.clone()).await;
    assert_eq!(std::fs::read(&log).unwrap(), before);
    host.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn same_source_resume_requires_its_native_publication_before_actual_codex_sweep_pg() {
    let mut fixture = Fixture::new();
    let log = crate::config::runtime_root()
        .unwrap()
        .join(format!("binding_events/{CHANNEL}.log"));
    let before = std::fs::read(&log).unwrap();
    let mut resumed = fixture.context.clone();
    resumed.execution_nonce = "b".repeat(32);
    resumed.created_at = chrono::Utc::now();
    resumed.launch_mode = "resume".into();
    resumed.expected_native_session_id = Some(ID.into());
    PreparedIncarnation::create(resumed.clone()).unwrap();
    fixture.context = resumed;
    std::fs::write(
        session_host::session_temp_path(&fixture.context.tmux_session, "spawn_nonce"),
        &fixture.context.execution_nonce,
    )
    .unwrap();
    dedupe::register_launched_tmux_runtime_binding(
        &fixture.context.tmux_session,
        fixture.binding(),
    );
    let host = fixture.connect_test_pool_hosted().await;
    let refused = prepare(&HealthRegistry::new(), host.shared.clone(), CHANNEL)
        .await
        .err()
        .unwrap();
    assert_eq!(refused.component.as_str(), "hosted_execution");
    assert_eq!(
        std::fs::read(&log).unwrap(),
        before,
        "a stale source cannot synthesize its own event"
    );
    fixture.append_native_source(Some(fixture.source.clone()));
    let published = std::fs::read(&log).unwrap();
    let prepared = prepare(&HealthRegistry::new(), host.shared.clone(), CHANNEL)
        .await
        .unwrap();
    assert_eq!(fixture.observe(&prepared).unwrap().current, fixture.source);
    assert_actual_codex_sweep(&fixture, host.shared.clone()).await;
    assert_eq!(
        std::fs::read(&log).unwrap(),
        published,
        "the sweep leaves the native proof untouched"
    );
    host.finish().await;
}
