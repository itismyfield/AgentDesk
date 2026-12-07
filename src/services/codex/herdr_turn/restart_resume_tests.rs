use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner};
use crate::services::codex::herdr_turn::*;
use crate::services::herdr_launch::{HerdrLaunchEndpoint, HerdrLaunchHost};
use crate::services::session_host::HerdrTarget;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use std::path::Path;
use std::sync::Arc;

/// Ports that launch nothing; `0` is the effort resume the channel's owner holds.
pub(super) struct Owed(pub(super) Option<restart_intent::EffortResume>);

impl CodexHerdrPorts for Owed {
    fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
        None
    }
    fn attach(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &SourceId,
        _: &HerdrTarget,
    ) -> Result<bool, String> {
        Err("no attach".into())
    }
    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &HerdrTarget,
    ) -> Result<(), String> {
        Err("no bound".into())
    }
    fn owner_port(&self) -> crate::services::herdr_launch::OwnerPort {
        crate::services::discord::HERDR_OWNER_PORT
    }
    #[cfg(unix)]
    fn effort_resume(&self) -> Option<restart_intent::EffortResume> {
        self.0.clone()
    }
}

#[tokio::test]
async fn ordinary_codex_herdr_launch_stays_fresh_with_existing_native_selector() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1/unused")
        .unwrap();
    let owner = HostedOwner {
        provider: "codex".into(),
        discord_token_hash: "ordinary-token".into(),
        channel_id: "8128001".into(),
        logical_key: "ordinary-herdr-fresh".into(),
        owner_node: "test".into(),
        runtime_root: "/test".into(),
    };
    crate::services::tui_prompt_dedupe::register_provider_session(
        "codex",
        &owner.logical_key,
        "019e660d-4859-7522-9cee-8ba7c4e7c745",
    );
    let turn = CodexHerdrTurn {
        pool: &pool,
        owner,
        channel_id: 8128001,
        endpoint: HerdrLaunchEndpoint {
            execution_node: "test".into(),
            config_key: "test".into(),
            socket_addr: "/test/herdr.sock".into(),
            herdr_session: "test".into(),
        },
        row: None,
        prompt: "ordinary input",
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: None,
        fast_mode: None,
        goals: None,
        compact_token_limit: None,
        cancel: None,
        bootstrap: false,
    };
    let launch = launch_of_for_test(
        &turn,
        Some(Path::new("/test")),
        &Owed(None),
        crate::services::discord::HERDR_OWNER_PORT,
    )
    .unwrap();
    assert!(
        !launch.resume,
        "only explicit restart intent can request resume"
    );
    assert!(launch.expected_native_session_id.is_none());
}

#[cfg(unix)]
mod greeting {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedOwner, HostedRecord, HostedState, SourceRef,
    };
    use crate::services::codex::herdr_turn::*;
    use crate::services::herdr_launch::{HerdrLaunch, HerdrLaunchEndpoint};
    use crate::services::tui_o::store::spool::Cursor;
    use crate::services::tui_prompt_dedupe::binding_events::{
        self, BindingCause, BindingEvent, BindingEvidence, BindingTarget, SourceId,
    };
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::path::PathBuf;

    const CHANNEL: u64 = 8_128_002;

    fn with_binding_log<T>(run: impl FnOnce() -> T) -> T {
        struct Restore(Option<PathBuf>);
        impl Drop for Restore {
            fn drop(&mut self) {
                binding_events::set_test_root(self.0.as_deref());
            }
        }
        let _restore = Restore(binding_events::test_root());
        let runtime = crate::config::runtime_root().unwrap();
        binding_events::set_test_root(Some(&runtime));
        run()
    }

    pub(super) fn owner() -> HostedOwner {
        HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "greeting-token".into(),
            channel_id: CHANNEL.to_string(),
            logical_key: "greeting-herdr-resume".into(),
            owner_node: "test".into(),
            runtime_root: "/test".into(),
        }
    }

    pub(super) fn retired() -> HostedRecord {
        let owner = owner();
        let source_ref = SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: "00112233445566778899aabbccddeeff".into(),
            initial_source: None,
            baseline_event_seq: None,
        };
        let nonce = source_ref.execution_nonce.clone();
        let mut record = HostedExecution::pending(owner, nonce, source_ref);
        record.state = HostedState::Retired;
        HostedRecord::Known(record)
    }

    /// The ended rollout and the O cursor at `behind` bytes before its EOF.
    pub(super) fn ended_source(behind: u64) -> (SourceId, PathBuf) {
        ended_source_with(behind, |source| {
            with_binding_log(|| record_fixture_source(source));
        })
    }

    fn ended_source_with(behind: u64, bind: impl FnOnce(&SourceId)) -> (SourceId, PathBuf) {
        let runtime = crate::config::runtime_root().unwrap();
        let native = uuid::Uuid::new_v4().to_string();
        let root = runtime.join("codex/sessions");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("rollout-{native}.jsonl"));
        let line = serde_json::json!({"type":"session_meta","payload":{
            "id":native,"source":"cli","cwd":"/tmp","originator":"codex_cli_rs"}});
        let bytes = format!("{line}\n").into_bytes();
        std::fs::write(&path, &bytes).unwrap();
        let path = path.canonicalize().unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let source = SourceId {
            session_id: native,
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        };
        let dir = runtime
            .join("o_store")
            .join(CHANNEL.to_string())
            .join("cursor");
        std::fs::create_dir_all(&dir).unwrap();
        let cursor = Cursor {
            source: source.clone(),
            captured_through: meta.len() - behind,
            prefix_hash: hex::encode(Sha256::digest(&bytes)),
            retired: false,
            transition_cleanup: None,
        };
        let file = dir.join(format!("{}.json", source.session_id));
        std::fs::write(&file, serde_json::to_vec(&cursor).unwrap()).unwrap();
        bind(&source);
        (source, file)
    }

    fn record_fixture_source(source: &SourceId) {
        let path = binding_events::log_path(CHANNEL).unwrap().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let prior = binding_events::binding_events_since(CHANNEL, 0).unwrap();
        let now = chrono::Utc::now();
        let event = BindingEvent {
            seq: prior.last().map_or(1, |last| last.seq + 1),
            channel_id: CHANNEL,
            provider: "codex".into(),
            tmux_session: owner().logical_key,
            execution_nonce: Some("00112233445566778899aabbccddeeff".into()),
            old: prior.last().and_then(|last| match &last.new {
                BindingTarget::Source(source) => Some(source.clone()),
                _ => None,
            }),
            new: BindingTarget::Source(source.clone()),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: now,
            },
            committed_at: now,
        };
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(log, "{}", serde_json::to_string(&event).unwrap()).unwrap();
    }

    fn bind_through_herdr_hook(source: &SourceId, pending_path: &Path) {
        use crate::services::claude_tui::hook_server::{
            adoption_retry::DurableKind, observation_ingress::IngressOutcome,
        };
        use crate::services::tui_prompt_dedupe::{
            self as dedupe,
            binding_context::{BindingContext, CapturedContext, HookBindingEnvelope},
            binding_events::HookSignal,
        };
        let HostedRecord::Known(row) = retired() else {
            unreachable!()
        };
        let context: BindingContext = serde_json::from_value(serde_json::json!({
            "schema": 1, "provider": "codex", "created_at": chrono::Utc::now(),
            "execution_nonce": row.execution_nonce, "tmux_session": row.owner.logical_key,
            "channel_id": CHANNEL,
            "owner_runtime_root": crate::services::tmux_common::current_tmux_owner_marker(),
            "launch_mode": "fresh", "provider_root": source.path.parent().unwrap(),
        }))
        .unwrap();
        let logical = &context.tmux_session;
        let nonce = &context.execution_nonce;
        let marker = crate::services::tmux_common::session_temp_path(logical, "spawn_nonce");
        std::fs::write(&marker, nonce).unwrap();
        dedupe::install_herdr_execution(logical, nonce);
        dedupe::register_codex_herdr_placeholder(logical, CHANNEL);
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.clone().into()),
            observed: Default::default(),
        };
        let hook = HookSignal {
            event: "session_start".into(),
            source: Some("startup".into()),
            transcript_path: Some(source.path.display().to_string()),
            received_at: chrono::Utc::now(),
            published_at: None,
        };
        let pending = HookSignal {
            transcript_path: Some(pending_path.display().to_string()),
            ..hook.clone()
        };
        let observe =
            |hook| dedupe::observe_codex_herdr_hook(&source.session_id, hook, Some(&envelope));
        let waiting = source.path.with_extension("waiting");
        with_binding_log(|| {
            std::fs::rename(&source.path, &waiting).unwrap();
            assert_eq!(
                observe(&pending),
                Some(IngressOutcome::Durable(DurableKind::Pending))
            );
            std::fs::rename(waiting, &source.path).unwrap();
            assert_eq!(
                observe(&hook),
                Some(IngressOutcome::Durable(DurableKind::Adopted))
            );
        });
        dedupe::release_herdr_execution(logical, nonce);
        dedupe::clear_tmux_runtime_binding(logical);
    }

    fn launch(row: &HostedRecord, greeting: bool) -> HerdrLaunch {
        launch_owing(row, greeting, None).unwrap()
    }

    pub(super) fn launch_owing(
        row: &HostedRecord,
        greeting: bool,
        effort: Option<restart_intent::EffortResume>,
    ) -> Result<HerdrLaunch, String> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1/unused")
            .unwrap();
        let turn = CodexHerdrTurn {
            pool: &pool,
            owner: owner(),
            channel_id: CHANNEL,
            endpoint: HerdrLaunchEndpoint {
                execution_node: "test".into(),
                config_key: "test".into(),
                socket_addr: "/test/herdr.sock".into(),
                herdr_session: "test".into(),
            },
            row: Some(row),
            prompt: "안녕하세요. 세션 재시작 완료.",
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            goals: None,
            compact_token_limit: None,
            cancel: None,
            bootstrap: false,
        };
        let operation = greeting.then(|| "restart-operation".to_string());
        let ports = super::Owed(effort);
        with_binding_log(|| {
            restart_intent::scope(operation, || {
                launch_of_for_test(
                    &turn,
                    Some(Path::new("/test")),
                    &ports,
                    crate::services::discord::HERDR_OWNER_PORT,
                )
            })
        })
    }

    #[tokio::test]
    async fn only_a_restart_greeting_resumes_the_ended_native_session_at_its_o_boundary() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (source, _) =
            ended_source_with(0, |source| bind_through_herdr_hook(source, &source.path));
        let row = retired();
        let ordinary = launch(&row, false);
        assert!(
            !ordinary.resume && ordinary.resume_start.is_none(),
            "the same selector and predecessor never resume an ordinary input"
        );
        assert!(ordinary.expected_native_session_id.is_none());
        let greeting = launch(&row, true);
        assert!(greeting.resume, "the restart's greeting asks for a resume");
        assert_eq!(
            greeting.expected_native_session_id.as_deref(),
            Some(source.session_id.as_str())
        );
        let start = greeting.resume_start.expect("a captured boundary");
        let eof = std::fs::metadata(&source.path).unwrap().len();
        assert_eq!(
            (start.operation.as_str(), &start.path, start.offset),
            ("restart-operation", &source.path, eof)
        );
        assert_eq!((start.dev, start.ino), (source.dev, source.ino));
        let after = launch(&row, false);
        assert!(
            !after.resume,
            "the intent ends with the greeting's own turn"
        );
    }

    #[tokio::test]
    async fn restart_refuses_a_resolution_to_another_rollout_path() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        ended_source_with(0, |source| {
            let other = source
                .path
                .with_file_name(format!("rollout-other-{}.jsonl", source.session_id));
            bind_through_herdr_hook(source, &other);
        });
        let row = retired();
        assert!(!launch(&row, true).resume);
    }

    #[tokio::test]
    async fn a_greeting_without_a_verified_boundary_launches_fresh() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let row = retired();
        let bare = launch(&row, true);
        assert!(
            !bare.resume && bare.resume_start.is_none(),
            "no O cursor names an ended session"
        );
        assert!(bare.expected_native_session_id.is_none());
        let (_, cursor) = ended_source(1);
        let behind = launch(&row, true);
        assert!(
            !behind.resume && behind.resume_start.is_none(),
            "a cursor behind the ended EOF is never resumed from"
        );
        std::fs::remove_file(cursor).unwrap();
        ended_source(0);
        let mut live = retired();
        if let HostedRecord::Known(record) = &mut live {
            record.state = HostedState::Bound;
        }
        let unretired = launch(&live, true);
        assert!(
            !unretired.resume,
            "a predecessor that is not retired is never resumed over"
        );
    }
}

#[cfg(unix)]
#[path = "effort_resume_tests.rs"]
mod effort_resume;
