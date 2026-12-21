use super::*;
use crate::config::TestEnvVarGuard;
use crate::services::discord::commands::config::test_rt as runtime;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::*};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

struct Fixture {
    _root: tempfile::TempDir,
    _env: [TestEnvVarGuard; 2],
    context: BindingContext,
    canonical: PathBuf,
    files: Vec<(PathBuf, Vec<u8>)>,
    alive: Arc<AtomicBool>,
    _dedupe_lock: std::sync::MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Fixture {
    fn new(policy: &str) -> Self {
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dedupe_lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (root, env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        dedupe::reset_state_for_tests();
        dedupe::binding_events::set_test_root(Some(root.path()));
        let channel = 6_845_002;
        let name = format!("codex-clear-{}", uuid::Uuid::new_v4().simple());
        let tmux = ProviderKind::Codex.build_tmux_session_name(&name);
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux.clone(),
            channel_id: Some(channel),
            owner_runtime_root: session_host::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(root.path().to_owned()),
            first_prompt_digest: None,
            source_policy: Some(policy.into()),
            resume_start: None,
        };
        let prepared = PreparedIncarnation::create(context.clone()).unwrap();
        let tc = session_host::session_temp_path;
        let nonce = PathBuf::from(tc(&tmux, "spawn_nonce"));
        fs::create_dir_all(nonce.parent().unwrap()).unwrap();
        fs::write(&nonce, &context.execution_nonce).unwrap();
        dedupe::register_tmux_channel(&tmux, channel);
        dedupe::set_codex_delivery_permission_for_tests(
            &context,
            dedupe::CodexDeliveryPermissionForTests::Allowed,
        );
        let marker = PathBuf::from(tc(&tmux, session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT));
        fs::write(&marker, br#"{"output_path":"pre-hook","last_offset":12}"#).unwrap();
        let native = PathBuf::from(tc(&tmux, "out"));
        let relay = PathBuf::from(tc(&tmux, "jsonl"));
        fs::write(&native, b"pre-hook native output\n").unwrap();
        fs::write(&relay, b"pre-hook relay output\n").unwrap();
        let alive = Arc::new(AtomicBool::new(true));
        crate::services::session_backend::insert_process_session(
            tmux,
            crate::services::session_backend::SessionHandle::TestProcess {
                pid: 6_845_002,
                alive: alive.clone(),
            },
        );
        let files = [nonce, marker, native, relay, prepared.path.clone()]
            .into_iter()
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect();
        Self {
            _root: root,
            _env: env,
            context,
            canonical: prepared.path,
            files,
            alive,
            _dedupe_lock: dedupe_lock,
            _env_lock: env_lock,
        }
    }

    fn channel(&self) -> serenity::ChannelId {
        serenity::ChannelId::new(self.context.channel_id.unwrap())
    }

    async fn shared(&self) -> Arc<SharedData> {
        let shared = make_shared_data_for_tests();
        clear_persist_failure_tests::seed_session(&shared, self.channel()).await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&self.channel()).unwrap();
            session.channel_name = Some(
                self.context
                    .tmux_session
                    .strip_prefix("AgentDesk-codex-")
                    .unwrap()
                    .to_owned(),
            );
            session.history.push(crate::ui::ai_screen::HistoryItem {
                item_type: crate::ui::ai_screen::HistoryType::User,
                content: "history before reset".into(),
            });
        }
        shared
    }

    fn assert_files_and_process_unchanged(&self) {
        for (path, before) in &self.files {
            assert_eq!(fs::read(path).unwrap(), *before, "preserved {path:?}");
        }
        assert!(
            self.alive.load(Ordering::SeqCst),
            "the process is never killed"
        );

    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ =
            crate::services::session_backend::remove_process_session(&self.context.tmux_session);
        dedupe::reset_state_for_tests();
        dedupe::binding_events::set_test_root(None);
    }
}

#[test]
fn codex_verified_managed_reset_refuses_history_reset_and_recreation() {
    let fixture = Fixture::new("verified");
    runtime().block_on(async {
        let shared = fixture.shared().await;
        let http = Arc::new(serenity::Http::new(""));
        for (reset, history) in [(true, false), (false, true), (true, true)] {
            let result = reset_channel_provider_state(
                &http,
                &shared,
                &ProviderKind::Codex,
                fixture.channel(),
                reset,
                history,
                None,
            )
            .await;
            assert_eq!(
                result,
                ManagedReset::Refused(VERIFIED_CODEX_RESET_REFUSAL.into())
            );
            let core = shared.core.lock().await;
            let history = &core.sessions.get(&fixture.channel()).unwrap().history;
            assert_eq!(history.len(), 1);
            assert_eq!(history[0].content, "history before reset");
            drop(core);
            assert_eq!(
                clear_persist_failure_tests::session_state(&shared, fixture.channel()).await,
                (Some(clear_persist_failure_tests::SESSION_ID.into()), false)
            );
        }
    });
    fixture.assert_files_and_process_unchanged();
}

#[test]
fn codex_verified_low_level_reset_and_unavailable_context_preserve_evidence() {
    let fixture = Fixture::new("verified");
    assert!(!reset_managed_process_session(
        &fixture.context.tmux_session
    ));
    fixture.assert_files_and_process_unchanged();
    fs::write(&fixture.canonical, b"unreadable canonical context").unwrap();
    let marker = session_host::session_temp_path(
        &fixture.context.tmux_session,
        session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    );
    fs::write(marker, br#"{"codex_ownership":{"proof_seq":1}}"#).unwrap();
    runtime().block_on(async {
        let shared = fixture.shared().await;
        // The channel mirror keeps the gate even if its Discord session row was lost.
        shared.core.lock().await.sessions.remove(&fixture.channel());
        assert_eq!(
            verified_codex_reset_refusal(&shared, &ProviderKind::Codex, fixture.channel()).await,
            Some(VERIFIED_CODEX_RESET_REFUSAL)
        );
    });
    assert!(!reset_managed_process_session(
        &fixture.context.tmux_session
    ));
    assert!(fixture.alive.load(Ordering::SeqCst));
}
