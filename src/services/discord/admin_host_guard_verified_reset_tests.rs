use super::*;
use crate::config::TestEnvVarGuard;
use crate::services::discord::{mailbox_try_start_turn, make_shared_data_for_tests};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::provider_teardown::test_support::FakeTmux;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::*};
use crate::services::turn_orchestrator::{Intervention, InterventionMode, QueuePersistenceContext};
use poise::serenity_prelude::{MessageId, UserId};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn prepare_execution(
    tmux: &str,
    channel: u64,
    provider_root: &Path,
    policy: &str,
) -> BindingContext {
    let context = BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: chrono::Utc::now(),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: tmux.to_owned(),
        channel_id: Some(channel),
        owner_runtime_root: session_host::current_tmux_owner_marker(),
        host: None,
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(provider_root.to_owned()),
        first_prompt_digest: None,
        source_policy: Some(policy.into()),
        resume_start: None,
    };
    PreparedIncarnation::create(context.clone()).unwrap();
    let marker = session_host::session_temp_path(tmux, "spawn_nonce");
    fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
    fs::write(marker, &context.execution_nonce).unwrap();
    dedupe::register_tmux_channel(tmux, channel);
    context
}

pub(crate) async fn seed_accepted_queue(shared: &Arc<SharedData>, channel: ChannelId) {
    let item = Intervention {
        author_id: UserId::new(1),
        author_is_bot: false,
        message_id: MessageId::new(6_845_014),
        queued_generation: super::super::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(6_845_014)],
        source_message_queued_generations: vec![],
        source_text_segments: vec![],
        text: "retained accepted queue".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: vec![],
    };
    let persistence = QueuePersistenceContext::new(&ProviderKind::Codex, &shared.token_hash, None);
    assert!(
        shared
            .mailbox(channel)
            .enqueue(item.clone(), persistence)
            .await
            .enqueued
    );
    crate::services::turn_orchestrator::save_channel_pending_dispatch_marker(
        &ProviderKind::Codex,
        &shared.token_hash,
        channel,
        &item,
        None,
    )
    .unwrap();
}

pub(crate) async fn use_codex_settings_for_reset(shared: &SharedData) {
    shared.settings.write().await.provider = ProviderKind::Codex;
}

struct Fixture {
    _fake: FakeTmux,
    root: tempfile::TempDir,
    _env: [TestEnvVarGuard; 2],
    channel: ChannelId,
    name: String,
    tmux: String,
    _dedupe_lock: std::sync::MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Fixture {
    fn new() -> Self {
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dedupe_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (root, env) = binding_context_fixture();
        dedupe::reset_state_for_tests();
        dedupe::binding_events::set_test_root(Some(root.path()));
        let channel = ChannelId::new(6_845_012);
        let name = format!("reset-late-{}", uuid::Uuid::new_v4().simple());
        let tmux = ProviderKind::Codex.build_tmux_session_name(&name);
        let nonce_path = session_host::session_temp_path(&tmux, "spawn_nonce");
        fs::create_dir_all(Path::new(&nonce_path).parent().unwrap()).unwrap();
        for extension in [
            "out",
            "jsonl",
            session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
        ] {
            let path = PathBuf::from(session_host::session_temp_path(&tmux, extension));
            fs::write(path, format!("retained-{extension}\n")).unwrap();
        }
        let upload = root
            .path()
            .join("runtime/discord_uploads")
            .join(channel.get().to_string())
            .join("retained.txt");
        fs::create_dir_all(upload.parent().unwrap()).unwrap();
        fs::write(&upload, b"retained upload artifact").unwrap();
        let fake = FakeTmux::install(&tmux);
        crate::services::session_backend::insert_process_session(
            tmux.clone(),
            crate::services::session_backend::SessionHandle::TestProcess {
                pid: 6_845_012,
                alive: Arc::new(AtomicBool::new(true)),
            },
        );
        Self {
            _fake: fake,
            root,
            _env: env,
            channel,
            name,
            tmux,
            _dedupe_lock: dedupe_lock,
            _env_lock: env_lock,
        }
    }

    async fn runtime(
        &self,
    ) -> (
        Arc<SharedData>,
        super::super::health::HealthRegistry,
        Arc<CancelToken>,
    ) {
        let shared = make_shared_data_for_tests();
        use_codex_settings_for_reset(&shared).await;
        shared.core.lock().await.sessions.insert(
            self.channel,
            super::super::DiscordSession {
                session_id: Some("retained-session".into()),
                memento_context_loaded: false,
                selector_generation: 0,
                memento_reflected: false,
                current_path: None,
                history: vec![crate::ui::ai_screen::HistoryItem {
                    item_type: crate::ui::ai_screen::HistoryType::User,
                    content: "retained history".into(),
                }],
                pending_uploads: vec![
                    self.root
                        .path()
                        .join("runtime/discord_uploads")
                        .join(self.channel.get().to_string())
                        .join("retained.txt")
                        .to_string_lossy()
                        .into_owned()
                        .into(),
                ],
                cleared: false,
                channel_id: Some(self.channel.get()),
                channel_name: Some(self.name.clone()),
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: shared.restart.current_generation,
            },
        );
        let token = Arc::new(CancelToken::new());
        token.bind_unmanaged_session_name(&self.tmux);
        assert!(
            mailbox_try_start_turn(
                &shared,
                self.channel,
                token.clone(),
                UserId::new(1),
                MessageId::new(6_845_013)
            )
            .await
        );
        seed_accepted_queue(&shared, self.channel).await;
        let registry = super::super::health::HealthRegistry::new();
        registry.register("codex".into(), shared.clone()).await;
        (shared, registry, token)
    }
}

fn binding_context_fixture() -> (tempfile::TempDir, [TestEnvVarGuard; 2]) {
    dedupe::binding_context::tests::fixture_after_shared_test_env_lock()
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = crate::services::session_backend::remove_process_session(&self.tmux);
        dedupe::reset_state_for_tests();
        dedupe::binding_events::set_test_root(None);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn verified_startup_reset_hold_is_limited_to_the_exact_trial_target() {
    use crate::services::codex_tui::canary::{CANARY_CHANNEL, CANARY_TMUX};
    use crate::services::codex_tui::session::source_observation::{
        CodexSourceMode, SOURCE_MODE_TEST,
    };
    struct ModeRestore(Option<CodexSourceMode>);
    impl Drop for ModeRestore {
        fn drop(&mut self) {
            SOURCE_MODE_TEST.with(|mode| mode.set(self.0));
        }
    }
    let fixture = Fixture::new();
    let _mode =
        ModeRestore(SOURCE_MODE_TEST.with(|mode| mode.replace(Some(CodexSourceMode::Verified))));
    runtime().block_on(async {
        let (shared, _, _) = fixture.runtime().await;
        let channel = ChannelId::new(CANARY_CHANNEL);
        {
            let mut core = shared.core.lock().await;
            let mut session = core.sessions.remove(&fixture.channel).unwrap();
            session.channel_id = Some(CANARY_CHANNEL);
            session.channel_name = Some("adk-codex-tui-e2e".into());
            core.sessions.insert(channel, session);
        }
        let guard = super::super::commands::control::verified_codex_reset_refusal_for_target;
        assert!(
            guard(&shared, &ProviderKind::Codex, channel, None)
                .await
                .is_some(),
            "hold the actual trial target before its first pin"
        );
        prepare_execution(CANARY_TMUX, CANARY_CHANNEL, fixture.root.path(), "legacy");
        assert!(
            guard(&shared, &ProviderKind::Codex, channel, None)
                .await
                .is_some(),
            "startup verified intentionally holds even a legacy-pinned exact trial target"
        );
        assert_eq!(
            guard(
                &shared,
                &ProviderKind::Codex,
                fixture.channel,
                Some(CANARY_TMUX)
            )
            .await,
            None,
            "the same tmux name on a different channel retains legacy admission"
        );
        shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .channel_name = Some(fixture.name.clone());
        dedupe::register_tmux_channel(&fixture.tmux, CANARY_CHANNEL);
        assert_eq!(
            guard(&shared, &ProviderKind::Codex, channel, None).await,
            None,
            "an alternate legacy tmux on the trial channel remains admitted"
        );
        shared.core.lock().await.sessions.remove(&channel);
        dedupe::reset_state_for_tests();
        dedupe::register_tmux_channel(CANARY_TMUX, CANARY_CHANNEL);
        assert_eq!(
            crate::services::tmux_common::read_tmux_channel_binding(CANARY_TMUX),
            None
        );
        assert!(
            guard(&shared, &ProviderKind::Codex, channel, None)
                .await
                .is_some(),
            "a registered normal channel holds the legacy trial after its session row is lost"
        );
        dedupe::reset_state_for_tests();
        assert!(
            guard(&shared, &ProviderKind::Codex, channel, Some(CANARY_TMUX))
                .await
                .is_some(),
            "an explicitly judged target holds with no runtime row or owner mirror"
        );
        crate::services::tmux_common::write_tmux_channel_binding(CANARY_TMUX, CANARY_CHANNEL)
            .unwrap();
        assert!(
            guard(&shared, &ProviderKind::Codex, channel, None)
                .await
                .is_some(),
            "a durable exact channel witness covers the lost session row"
        );
        SOURCE_MODE_TEST.with(|mode| mode.set(Some(CodexSourceMode::Legacy)));
        assert_eq!(
            guard(&shared, &ProviderKind::Codex, channel, Some(CANARY_TMUX)).await,
            None,
            "legacy startup mode preserves the prior admission"
        );
    });
}
