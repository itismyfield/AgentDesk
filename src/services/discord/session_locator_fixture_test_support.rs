use sqlx::PgPool;
use std::{
    process::{Command, Output},
    sync::Arc,
};

use super::{
    ChannelId, SharedData, adk_session,
    health::HealthRegistry,
    herdr_terminate::{test_queue, test_turn},
    session_locator::{RegistrationScope, observe_old_for_tests},
};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::platform::tmux::session_inventory::test_support::ChannelNamespace;
use crate::services::provider::ProviderKind;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};

pub(super) struct SessionCleanup {
    pub(super) program: std::path::PathBuf,
    pub(super) names: Vec<String>,
}
impl Drop for SessionCleanup {
    fn drop(&mut self) {
        for name in &self.names {
            let _ = Command::new(&self.program)
                .args(["kill-session", "-t", &format!("={name}")])
                .output();
        }
    }
}

pub(crate) struct PromotionRig {
    pub(crate) pool: PgPool,
    pub(crate) shared: Arc<SharedData>,
    pub(crate) registry: Arc<HealthRegistry>,
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) old: String,
    pub(crate) channel: ChannelId,
    pub(crate) id: i64,
    _sessions: SessionCleanup,
    pub(crate) root: tempfile::TempDir,
    db: TestPostgresDb,
    pub(super) program: std::path::PathBuf,
    pub(super) _namespace: ChannelNamespace,
    _config: crate::config::TestEnvVarGuard,
    _path: crate::config::TestEnvVarGuard,
    _root: crate::config::TestEnvVarGuard,
    _env: crate::config::test_env_lock::SharedTestEnvLockGuard,
}
impl PromotionRig {
    pub(crate) async fn new(channel: u64) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().unwrap();
        let root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &root.path().join("unused-config"),
        );
        let binary = crate::services::platform::binary_resolver::runtime_command("tmux").unwrap();
        let socket = root.path().join("isolated.sock");
        let program = root.path().join("tmux");
        let quote = crate::services::process::shell_escape;
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nexec {} -S {} -f /dev/null \"$@\"\n",
                quote(&binary.get_program().to_string_lossy()),
                quote(&socket.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path =
            crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(root.path());
        let namespace = ChannelNamespace::new(channel, socket);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (shared, registry) =
            super::host_teardown_fixture_test_host::runtime(&pool).await;
        let old_name = format!("s2-old-{channel}");
        let keeper_name = format!("s2-keeper-{channel}");
        let name = format!("스마트홈-cc-{channel}");
        let old = adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &ProviderKind::Claude,
            &old_name,
        );
        let key = adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &ProviderKind::Claude,
            &name,
        );
        let id = sqlx::query_scalar("INSERT INTO sessions(session_key, provider, identity_kind, discord_token_hash, channel_id, active_turn_nonce, status) VALUES ($1, 'claude', 'discord_channel', $2, $3, 'old', 'idle') RETURNING id")
            .bind(&old).bind(&shared.token_hash).bind(channel.to_string()).fetch_one(&pool).await.unwrap();
        let rig = Self {
            pool,
            shared,
            registry,
            key,
            name: name.clone(),
            old,
            channel: ChannelId::new(channel),
            id,
            _sessions: SessionCleanup {
                program: program.clone(),
                names: vec![old_name.clone(), name.clone(), keeper_name.clone()],
            },
            root,
            db,
            program,
            _namespace: namespace,
            _config: config,
            _path: path,
            _root: root_guard,
            _env: env,
        };
        // Keep the isolated server alive while the tested sessions are replaced.
        let keeper = rig.raw(&["new-session", "-d", "-s", &keeper_name, "cat"]);
        assert!(
            keeper.status.success(),
            "tmux fixture keeper failed: status={} stderr={}",
            keeper.status,
            String::from_utf8_lossy(&keeper.stderr)
        );
        assert!(
            rig.raw(&["new-session", "-d", "-s", &old_name, "cat"])
                .status
                .success()
        );
        assert!(!observe_old_for_tests(id, &rig.old, channel));
        assert!(
            rig.raw(&["kill-session", "-t", &format!("={old_name}")])
                .status
                .success()
        );
        assert!(observe_old_for_tests(id, &rig.old, channel));
        let scope = RegistrationScope::enter(
            Some(&rig.pool),
            &rig.shared.token_hash,
            &ProviderKind::Claude,
            channel,
            Some(&rig.name),
            Some("new"),
            Some(false),
        )
        .unwrap();
        let prepared = PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: rig.name.clone(),
            channel_id: Some(channel),
            owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap();
        let marker = prepared
            .tmux_identity()
            .unwrap()
            .environment_assignment()
            .unwrap();
        let program = rig.root.path().join("synthetic-provider.py");
        std::fs::write(&program, r#"import json, os, pathlib
root = pathlib.Path(__file__).parent
fifo = root / "input.fifo"
os.mkfifo(fifo)
fd = os.open(fifo, os.O_RDWR)
(root / "provider.ready").write_text("ready")
with os.fdopen(fd) as stream:
    for line in stream:
        value = json.loads(line)
        if value.get("type") == "control_request" and value.get("request", {}).get("subtype") == "interrupt":
            (root / "interrupt.received").write_text("received")
            break
"#).unwrap();
        assert!(
            rig.raw(&[
                "new-session",
                "-d",
                "-s",
                &rig.name,
                "-e",
                &marker,
                "python3",
                program.to_str().unwrap(),
                "tmux-wrapper"
            ])
            .status
            .success()
        );
        crate::services::tmux_common::write_tmux_owner_marker(&rig.name).unwrap();
        crate::services::tmux_common::host_marker::record_tmux_host_marker(&rig.name);
        prepared
            .finish_spawn(
                crate::services::tmux_common::spawn_markers::stamp_spawn_markers(
                    &rig.name,
                    Some(&prepared),
                ),
            )
            .unwrap();
        drop(scope);
        let stored: (String, Option<String>) =
            sqlx::query_as("SELECT session_key, active_turn_nonce FROM sessions WHERE id = $1")
                .bind(id)
                .fetch_one(&rig.pool)
                .await
                .unwrap();
        assert_eq!(stored, (rig.key.clone(), Some("new".into())));
        assert!(rig.present());
        rig
    }
    pub(crate) fn raw(&self, args: &[&str]) -> Output {
        Command::new(&self.program)
            .args(args)
            .env_remove("AGENTDESK_IDENTITY")
            .output()
            .unwrap()
    }
    /// Starts one more session on the isolated server, with `marker` as its creation identity.
    pub(crate) fn start(&mut self, name: &str, marker: Option<&str>) {
        self._sessions.names.push(name.to_string());
        let mut args = vec!["new-session", "-d", "-s", name];
        args.extend(marker.iter().flat_map(|marker| ["-e", *marker]));
        args.push("cat");
        assert!(self.raw(&args).status.success());
    }
    /// The key to ask with: the current primary, or the alias the promotion kept for the row.
    pub(crate) fn asked(&self, alias: bool) -> &str {
        if alias { &self.old } else { &self.key }
    }
    /// Every session left on the isolated server besides the keeper.
    pub(crate) fn others(&self) -> Vec<String> {
        let listed = self.raw(&["list-sessions", "-F", "#{session_name}"]);
        let names = String::from_utf8_lossy(&listed.stdout).into_owned();
        let kept = |name: &&str| !name.starts_with("s2-keeper-");
        names.lines().filter(kept).map(String::from).collect()
    }
    pub(crate) async fn status(&self) -> String {
        sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
            .bind(self.id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
    pub(crate) fn app_state(&self) -> crate::app_state::AppState<HealthRegistry> {
        let mut config = crate::config::Config::default();
        config.policies.hot_reload = false;
        config.policies.dir = self.root.path().join("policies");
        std::fs::create_dir_all(&config.policies.dir).unwrap();
        let broadcast = crate::eventbus::new_broadcast();
        crate::app_state::AppState {
            pg_pool: Some(self.pool.clone()),
            engine: crate::engine::PolicyEngine::new_with_pg(
                &config,
                None,
                super::health::slot_row_host_refusal,
            )
            .unwrap(),
            config: Arc::new(config),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast.clone()),
            broadcast_tx: broadcast,
            health_registry: Some(self.registry.clone()),
            cluster_instance_id: None,
        }
    }
    pub(crate) fn present(&self) -> bool {
        self.raw(&["has-session", "-t", &format!("={}", self.name)])
            .status
            .success()
    }
    pub(super) fn pane_pid(&self) -> u32 {
        let pane = self.raw(&[
            "display-message",
            "-p",
            "-t",
            &format!("={}:", self.name),
            "#{pane_pid}",
        ]);
        assert!(pane.status.success());
        std::str::from_utf8(&pane.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    pub(crate) async fn queue(&self) -> Vec<u8> {
        let token =
            test_turn::start(&self.shared, self.channel, self.channel.get() + 1, "new").await;
        token.bind_claude_tmux_session(&self.name);
        let transcript = self.root.path().join("streaming.jsonl");
        std::fs::write(&transcript, "{\"type\":\"assistant\"}\n").unwrap();
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            &self.name,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind:
                    crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper,
                output_path: transcript.display().to_string(),
                relay_output_path: None,
                input_fifo_path: Some(self.root.path().join("input.fifo").display().to_string()),
                session_id: None,
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !self.root.path().join("provider.ready").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "synthetic wrapper ready"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        token.store_child_pid(self.pane_pid());
        let mut row = crate::services::discord::inflight::load_inflight_state(
            &ProviderKind::Claude,
            self.channel.get(),
        )
        .unwrap();
        row.tmux_session_name = Some(self.name.clone());
        row.session_key = Some(self.key.clone());
        row.runtime_kind =
            Some(crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper);
        crate::services::discord::inflight::save_inflight_state(&row).unwrap();
        test_queue::queue_original(&self.shared, self.channel).await;
        let mut queued: Vec<_> = self
            .shared
            .mailbox(self.channel)
            .snapshot()
            .await
            .intervention_queue
            .into_iter()
            .collect();
        for item in &mut queued {
            item.source_message_queued_generations = vec![
                crate::services::turn_orchestrator::SourceMessageQueuedGeneration::user_instruction(
                    item.message_id,
                    item.queued_generation,
                ),
            ];
        }
        self.shared
            .mailbox(self.channel)
            .replace_queue(
                queued,
                crate::services::discord::queue_persistence_context(
                    &self.shared,
                    &ProviderKind::Claude,
                    self.channel,
                ),
            )
            .await;
        self.queue_bytes()
    }
    fn queue_bytes(&self) -> Vec<u8> {
        std::fs::read(
            crate::services::discord::runtime_store::discord_pending_queue_root()
                .unwrap()
                .join("claude")
                .join(&self.shared.token_hash)
                .join(format!("{}.json", self.channel.get())),
        )
        .unwrap()
    }
    pub(crate) async fn assert_queue(&self, before: &[u8]) {
        assert_eq!(self.queue_bytes(), before);
        assert_eq!(
            test_queue::queued_texts(&self.shared, self.channel).await,
            [test_queue::ORIGINAL]
        );
    }
    pub(crate) async fn finish(self) {
        crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&self.name);
        let _ = self.raw(&["kill-session", "-t", &format!("={}", self.name)]);
        self.pool.close().await;
        self.db.drop().await;
    }
}
