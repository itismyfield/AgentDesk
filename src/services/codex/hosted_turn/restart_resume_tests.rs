use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner};
use crate::domain::host_observation::EffortResume;
use crate::services::codex::hosted_turn::*;
use crate::services::hosted_launch::HostedLaunchEndpoint;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use std::path::Path;

struct Owed(Result<Option<EffortResume>, String>);

impl CodexHostedPorts for Owed {
    fn attach(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: &SourceId,
        _: crate::services::claude::hosted_turn::Confirmed<'_>,
    ) -> Result<bool, String> {
        Err("no attach".into())
    }
    fn confirm_bound(
        &self,
        _: &HostedOwner,
        _: &HostedExecution,
        _: crate::services::claude::hosted_turn::Confirmed<'_>,
    ) -> Result<(), String> {
        Err("no bound".into())
    }
    fn owner_port(&self) -> crate::services::hosted_launch::OwnerPort {
        crate::services::chat::SESSION_OWNER_PORT
    }
    #[cfg(unix)]
    fn effort_resume(&self) -> Result<Option<EffortResume>, String> {
        self.0.clone()
    }
}

#[tokio::test]
async fn ordinary_codex_hosted_launch_stays_fresh_with_existing_native_selector() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1/unused")
        .unwrap();
    let owner = HostedOwner {
        provider: "codex".into(),
        discord_token_hash: "ordinary-token".into(),
        channel_id: "8128001".into(),
        logical_key: "ordinary-hosted-fresh".into(),
        owner_node: "test".into(),
        runtime_root: "/test".into(),
    };
    crate::services::tui_prompt_dedupe::register_provider_session(
        "codex",
        &owner.logical_key,
        "019e660d-4859-7522-9cee-8ba7c4e7c745",
    );
    let turn = CodexHostedTurn {
        session_id: Some("019e660d-4859-7522-9cee-8ba7c4e7c745"),
        pool: &pool,
        owner,
        channel_id: 8128001,
        endpoint: HostedLaunchEndpoint {
            execution_node: "test".into(),
            config_key: "test".into(),
            socket_addr: "/test/hosted.sock".into(),
            session_name: "test".into(),
        },
        row: None,
        prompt: "ordinary input",
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: None,
        fast_mode: None,
        compact_token_limit: None,
        cancel: None,
        bootstrap: false,
    };
    let launch = launch_of_for_test(
        &turn,
        Some(Path::new("/test")),
        &Owed(Ok(None)),
        crate::services::chat::SESSION_OWNER_PORT,
    )
    .unwrap();
    assert!(
        !launch.resume,
        "a selector alone does not prove that the execution ended"
    );
    assert!(launch.expected_native_session_id.is_none());
}

#[cfg(unix)]
mod greeting {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedOwner, HostedRecord, HostedState, SourceRef,
    };
    use crate::domain::host_observation::EffortResume;
    use crate::services::claude_tui::hook_server::{
        adoption_retry::DurableKind, observation_ingress::IngressOutcome,
    };
    use crate::services::codex::hosted_turn::*;
    use crate::services::hosted_launch::{HostedLaunchEndpoint, HostedLaunchRequest};
    use crate::services::tui_o::shadow::{CaptureBatch, CapturedRecord};
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    use crate::services::tui_prompt_dedupe as dedupe;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, CapturedContext, HookBindingEnvelope, PreparedIncarnation,
    };
    use crate::services::tui_prompt_dedupe::binding_events::{self, HookSignal, SourceId};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::path::PathBuf;

    const CHANNEL: u64 = 8_128_002;
    const ENDED_NONCE: &str = "00112233445566778899aabbccddeeff";

    struct BindingRoot(Option<PathBuf>);

    impl BindingRoot {
        fn enter(root: &Path) -> Self {
            let restore = Self(binding_events::test_root());
            binding_events::set_test_root(Some(root));
            restore
        }
    }

    impl Drop for BindingRoot {
        fn drop(&mut self) {
            binding_events::set_test_root(self.0.as_deref());
        }
    }

    pub(super) fn owner() -> HostedOwner {
        HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "greeting-token".into(),
            channel_id: CHANNEL.to_string(),
            logical_key: "greeting-hosted-resume".into(),
            owner_node: "test".into(),
            runtime_root: crate::services::session_host::current_tmux_owner_marker(),
        }
    }

    pub(super) fn retired() -> HostedRecord {
        let owner = owner();
        let source_ref = SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: ENDED_NONCE.into(),
            initial_source: None,
            baseline_event_seq: None,
        };
        let nonce = source_ref.execution_nonce.clone();
        let mut record = HostedExecution::pending(owner, nonce, source_ref);
        record.state = HostedState::Retired;
        HostedRecord::Known(Box::new(record))
    }

    pub(super) fn ended_source(captured: bool, older_draining: bool) -> SourceId {
        ended_source_with(captured, older_draining, None, |_| None)
    }

    fn ended_source_with(
        captured: bool,
        older_draining: bool,
        parent: Option<u64>,
        pending_path: impl FnOnce(&SourceId) -> Option<PathBuf>,
    ) -> SourceId {
        let runtime = crate::config::runtime_root().unwrap();
        let _bindings = BindingRoot::enter(&runtime);
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &runtime)
            .unwrap()
            .unwrap();
        store
            .begin_fixture_era(&[CHANNEL], chrono::Utc::now(), |channel| {
                Ok(Initialized {
                    initial_binding_seq: None,
                    channel,
                    sources: Vec::new(),
                    initial_anchor: 0,
                    build_digest: "restart".into(),
                    at: chrono::Utc::now(),
                    policy_parent: None,
                })
            })
            .unwrap();
        let mut channel = store
            .open_channel(&store.read_era().unwrap().unwrap(), CHANNEL)
            .unwrap()
            .unwrap();
        if older_draining {
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let (old, _) = record_source(&runtime, &nonce, None, |_| None);
            channel.attach_source(&old).unwrap();
        }
        let (source, line) = record_source(&runtime, ENDED_NONCE, parent, pending_path);
        channel.attach_source(&source).unwrap();
        if captured {
            let end = line.len() as u64 + 1;
            let hash = hex::encode(Sha256::digest([line.as_slice(), b"\n"].concat()));
            channel
                .append_spool(
                    &CaptureBatch {
                        source: source.clone(),
                        records: vec![CapturedRecord {
                            start: 0,
                            end,
                            line,
                        }],
                        captured_through: end,
                    },
                    &hash,
                )
                .unwrap();
        }
        source
    }

    fn record_source(
        runtime: &Path,
        nonce: &str,
        parent: Option<u64>,
        pending_path: impl FnOnce(&SourceId) -> Option<PathBuf>,
    ) -> (SourceId, Vec<u8>) {
        let native = uuid::Uuid::new_v4().to_string();
        let root = runtime.join("codex/sessions");
        let day = root.join("2026/12/18");
        std::fs::create_dir_all(&day).unwrap();
        let path = day.join(format!("rollout-{native}.jsonl"));
        let now = chrono::Utc::now();
        let line = serde_json::to_vec(&serde_json::json!({
            "type":"session_meta","timestamp":now,"payload":{
                "id":native,"timestamp":now,"source":"cli","cwd":"/tmp","originator":"codex_cli_rs"
            }
        }))
        .unwrap();
        std::fs::write(&path, [line.as_slice(), b"\n"].concat()).unwrap();
        let path = path.canonicalize().unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: now,
            execution_nonce: nonce.into(),
            tmux_session: owner().logical_key,
            channel_id: Some(CHANNEL),
            owner_runtime_root: crate::services::session_host::current_tmux_owner_marker(),
            host: dedupe::binding_context::stable_host_identity(),
            launch_mode: "fresh".into(),
            expected_native_session_id: None,
            provider_root: Some(root),
            first_prompt_digest: None,
            source_policy: parent.map(|id| format!("codex_thread_writer:{id}")),
            resume_start: None,
        };
        let prepared = PreparedIncarnation::create(context.clone()).unwrap();
        let logical = context.tmux_session.clone();
        crate::services::tmux_common::spawn_markers::stamp_spawn_markers(&logical, Some(&prepared))
            .unwrap();
        dedupe::install_hosted_execution(&logical, nonce);
        dedupe::register_codex_hosted_placeholder(&logical, CHANNEL);
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.into()),
            observed: Default::default(),
        };
        let hook = HookSignal {
            event: "session_start".into(),
            source: Some("startup".into()),
            transcript_path: Some(path.display().to_string()),
            received_at: now,
            published_at: None,
        };
        let source = SourceId {
            session_id: native,
            path,
            dev: meta.dev(),
            ino: meta.ino(),
        };
        let observe = |hook: &HookSignal| {
            dedupe::observe_codex_hosted_hook(&source.session_id, hook, Some(&envelope))
        };
        if let Some(pending_path) = pending_path(&source) {
            let pending = HookSignal {
                transcript_path: Some(pending_path.display().to_string()),
                ..hook.clone()
            };
            let waiting = source.path.with_extension("waiting");
            std::fs::rename(&source.path, &waiting).unwrap();
            assert_eq!(
                observe(&pending),
                Some(IngressOutcome::Durable(DurableKind::Pending))
            );
            std::fs::rename(waiting, &source.path).unwrap();
        }
        assert_eq!(
            observe(&hook),
            Some(IngressOutcome::Durable(DurableKind::Adopted))
        );
        dedupe::release_hosted_execution(&logical, nonce);
        let _ = dedupe::clear_tmux_runtime_binding(&logical);
        (source, line)
    }

    enum Read {
        Never,
        First,
        Retired,
        Otherwise,
    }

    #[test]
    fn a_handed_over_conversation_resumes_only_past_proven_lines() {
        use crate::services::session_host::terminal_choice::{Range, install_ranges};
        use crate::services::tui_o::store::spool::Cursor;
        use dedupe::binding_context::ResumeStart;

        const HANDED: u64 = 8_834_300;
        const OFFICIAL: (&str, bool) = ("task_complete", true);
        const SCREEN: (&str, bool) = ("task_complete", false);
        const SETTINGS: (&str, bool) = ("thread_settings_applied", false);
        let runtime = crate::config::runtime_root().unwrap();
        let cursors = runtime.join(format!("o_store/{HANDED}/cursor"));
        std::fs::create_dir_all(&cursors).unwrap();
        let store = OStore::existing(&runtime).unwrap();
        let path = runtime.canonicalize().unwrap().join("rollout.jsonl");
        let resumed = |read: Read, said: &[(&str, bool)]| {
            let (mut body, mut ranges, mut first) = (String::new(), Vec::new(), 0);
            for (kind, official) in said {
                let from = body.len() as u64;
                let row = serde_json::json!({"type": "event_msg", "payload": {"type": kind}});
                body += &format!("{row}\n");
                let to = Some(body.len() as u64);
                if *official {
                    ranges.push(Range {
                        provider: "codex".into(),
                        conversation: "s1".into(),
                        file: Some(path.clone()),
                        from,
                        to,
                    });
                }
                if from == 0 {
                    first = body.len();
                }
            }
            std::fs::write(&path, &body).unwrap();
            install_ranges(HANDED, ranges);
            let meta = std::fs::metadata(&path).unwrap();
            let source = SourceId {
                session_id: "s1".into(),
                path: path.clone(),
                dev: meta.dev(),
                ino: meta.ino(),
            };
            let kept = cursors.join("source.json");
            let hashed = match read {
                Read::Otherwise => "another prefix",
                _ => &body[..first],
            };
            let cursor = Cursor {
                source: source.clone(),
                captured_through: first as u64,
                prefix_hash: hex::encode(Sha256::digest(hashed)),
                retired: matches!(read, Read::Retired),
                transition_cleanup: None,
            };
            match read {
                Read::Never => drop(std::fs::remove_file(kept)),
                _ => std::fs::write(kept, serde_json::to_vec(&cursor).unwrap()).unwrap(),
            }
            let start = ResumeStart::capture_for_test("on".into(), HANDED, &source, &store);
            start.map(|start| start.offset == meta.len())
        };
        assert_eq!(resumed(Read::Never, &[OFFICIAL, SETTINGS]), Ok(true));
        let twice = [OFFICIAL, SETTINGS, OFFICIAL, SETTINGS];
        assert_eq!(resumed(Read::Never, &twice), Ok(true));
        let carried = [SCREEN, OFFICIAL, SETTINGS];
        assert_eq!(resumed(Read::First, &carried), Ok(true));
        assert_eq!(resumed(Read::First, &[OFFICIAL, SETTINGS]), Ok(true));

        let refused = [
            ("retired", resumed(Read::Retired, &carried)),
            ("another prefix", resumed(Read::Otherwise, &carried)),
            (
                "a turn after the settings",
                resumed(Read::Never, &[OFFICIAL, SETTINGS, SCREEN]),
            ),
            (
                "a turn between official ranges",
                resumed(Read::Never, &[OFFICIAL, SCREEN, OFFICIAL]),
            ),
            (
                "an unknown line",
                resumed(Read::Never, &[OFFICIAL, ("unheard", false)]),
            ),
        ];
        let accepted: Vec<_> = refused.iter().filter(|(_, it)| it.is_ok()).collect();
        assert!(accepted.is_empty(), "{accepted:?}");
        assert_eq!(resumed(Read::Never, &[OFFICIAL, OFFICIAL]), Ok(true));
        let metadata = std::fs::metadata(&path).unwrap();
        let source = SourceId {
            session_id: "s1".into(),
            path: path.clone(),
            dev: metadata.dev(),
            ino: metadata.ino(),
        };
        use std::io::Write;
        let boundary = ResumeStart::capture_for_test("on".into(), HANDED, &source, &store).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(
                format!(
                    "{}\n",
                    serde_json::json!({"type": "event_msg", "payload": {"type": "task_complete"}})
                )
                .as_bytes(),
            )
            .unwrap();
        let after_append = ResumeStart::capture_for_test("on".into(), HANDED, &source, &store);
        assert_eq!(
            after_append.unwrap_err(),
            "codex hosted resume: a turn follows the official range"
        );
        let shorter = boundary.offset / 2;
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(shorter)
            .unwrap();
        let after_truncate = ResumeStart::capture_for_test("on".into(), HANDED, &source, &store);
        assert!(after_truncate.is_err());
        install_ranges(HANDED, Vec::new());
    }

    #[test]
    fn fresh_start_selects_its_hook_source_not_a_newer_direct_rollout() {
        let runtime = crate::config::runtime_root().unwrap();
        let _bindings = BindingRoot::enter(&runtime);
        let nonce = "223344556677889900aabbccddeeff11";
        let (source, _) = record_source(&runtime, nonce, None, |_| None);
        let other_id = uuid::Uuid::new_v4().to_string();
        let other = source
            .path
            .with_file_name(format!("rollout-{other_id}.jsonl"));
        let now = chrono::Utc::now() + chrono::Duration::seconds(1);
        let header = serde_json::json!({
            "type":"session_meta", "timestamp":now, "payload":{
                "id":other_id,"timestamp":now,"source":"cli","cwd":"/tmp","originator":"codex_cli_rs"
            }
        });
        std::fs::write(&other, format!("{header}\n")).unwrap();
        assert_ne!(source.path, other);
        let current = verified_start(CHANNEL, &owner().logical_key, nonce).unwrap();
        assert_eq!(current, (source, 0));
        assert!(verified_start(CHANNEL, &owner().logical_key, ENDED_NONCE).is_err());
        assert!(verified_start(CHANNEL, "foreign-logical-key", nonce).is_err());

        use crate::services::codex_tui::session::{
            prove_codex_rollout_by_session_id,
            source_observation::{
                CodexHookSourceClaim, CodexRolloutSource, verify_codex_hook_source,
            },
        };
        let workspace = runtime.join(format!("codex-worktree-{}", uuid::Uuid::new_v4()));
        let first = workspace.join("first");
        let second = workspace.join("second");
        let linked = workspace.join("linked");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::os::unix::fs::symlink(&first, &linked).unwrap();

        let native = uuid::Uuid::new_v4().to_string();
        let home = crate::config::test_instance::environment::provider_home("codex")
            .unwrap()
            .unwrap_or_else(|| workspace.join("codex"));
        let sessions = home.join("sessions");
        let day = sessions.join("2026/12/18");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join(format!("rollout-{native}.jsonl"));
        let header = serde_json::json!({
            "type":"session_meta", "timestamp":now, "payload":{
                "id":native,"timestamp":now,"source":"cli","cwd":first,"originator":"codex_cli_rs"
            }
        });
        std::fs::write(&rollout, format!("{header}\n")).unwrap();
        let official = verify_codex_hook_source(
            &sessions,
            &CodexHookSourceClaim {
                session_id: &native,
                transcript_path: None,
                expected_source: CodexRolloutSource::Cli,
            },
        )
        .unwrap();
        let screen = |cwd: &Path| {
            prove_codex_rollout_by_session_id(Some(&native), cwd.to_str(), Some(&sessions))
        };
        for cwd in [&first, &linked] {
            assert_eq!(
                screen(cwd).unwrap().canonicalize().unwrap(),
                official.rollout_path
            );
        }
        assert_eq!(official.rollout_path, rollout.canonicalize().unwrap());
        assert_eq!(
            crate::services::codex_tui::rollout_tail::find_rollout_by_session_id_under(
                &sessions, &native,
            )
            .unwrap()
            .canonicalize()
            .unwrap(),
            official.rollout_path
        );

        let replacement = workspace.join("replacement");
        std::os::unix::fs::symlink(&second, &replacement).unwrap();
        std::fs::rename(replacement, &linked).unwrap();
        assert_eq!(screen(&linked).unwrap_err()["matching_rollouts"], 0);
        assert_eq!(
            screen(&first).unwrap().canonicalize().unwrap(),
            official.rollout_path
        );
    }

    fn launch(row: &HostedRecord, greeting: bool) -> HostedLaunchRequest {
        launch_owing(row, greeting, None).unwrap()
    }

    fn turn_with_row<'a>(pool: &'a sqlx::PgPool, row: &'a HostedRecord) -> CodexHostedTurn<'a> {
        CodexHostedTurn {
            session_id: None,
            pool,
            owner: owner(),
            channel_id: CHANNEL,
            endpoint: HostedLaunchEndpoint {
                execution_node: "test".into(),
                config_key: "test".into(),
                socket_addr: "/test/hosted.sock".into(),
                session_name: "test".into(),
            },
            row: Some(row),
            prompt: "안녕하세요. 세션 재시작 완료.",
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            compact_token_limit: None,
            cancel: None,
            bootstrap: false,
        }
    }

    pub(super) fn launch_owing(
        row: &HostedRecord,
        greeting: bool,
        effort: Option<EffortResume>,
    ) -> Result<HostedLaunchRequest, String> {
        let _bindings = BindingRoot::enter(&crate::config::runtime_root().unwrap());
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1/unused")
            .unwrap();
        let turn = turn_with_row(&pool, row);
        let operation = greeting.then(|| "restart-operation".to_string());
        let ports = super::Owed(Ok(effort));
        restart_intent::scope(operation, || {
            launch_of_for_test(
                &turn,
                Some(Path::new("/test")),
                &ports,
                crate::services::chat::SESSION_OWNER_PORT,
            )
        })
    }

    #[tokio::test]
    async fn only_a_restart_greeting_resumes_the_ended_native_session_at_its_o_boundary() {
        let source = ended_source_with(true, false, None, |source| Some(source.path.clone()));
        let row = retired();
        let ordinary = launch(&row, false);
        assert!(
            !ordinary.resume && ordinary.resume_start.is_none(),
            "a retired predecessor alone cannot select the next session"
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
        let original = std::fs::read(&source.path).unwrap();
        let appended = [
            original.as_slice(),
            b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        ]
        .concat();
        for changed in [appended.as_slice(), &original[..original.len() - 1]] {
            std::fs::write(&source.path, changed).unwrap();
            let fresh = launch(&row, true);
            assert!(!fresh.resume && fresh.resume_start.is_none());
            assert!(fresh.expected_native_session_id.is_none());
        }
        std::fs::write(&source.path, &original).unwrap();
        let after = launch(&row, false);
        assert!(
            !after.resume,
            "the intent ends with the greeting's own turn"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn codex_restart_fresh_injects_verified_previous() -> anyhow::Result<()> {
        for parent in [None, Some(CHANNEL - 1)] {
            restart_with_previous(parent, false).await?;
            restart_with_previous(parent, true).await?;
        }
        Ok(())
    }

    async fn restart_with_previous(parent: Option<u64>, after_clear: bool) -> anyhow::Result<()> {
        use crate::db::prompt_manifests::fetch_prompt_manifest;
        use crate::db::session_transcripts::{
            RecentContextBoundary, RecentContextBoundaryKind, record_recent_context_boundary,
        };
        use crate::domain::ids::ChannelId;
        use crate::domain::provider::ProviderKind;
        use crate::services::chat::prompt::{
            DispatchProfile, PromptProfiles, build_system_prompt_with_manifest,
            load_channel_recent_context,
        };
        use crate::services::provider::{CancelToken, session_prompt};
        use dedupe::binding_context;
        use std::io::Write;
        use std::sync::Arc;

        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let (root, env) = binding_context::tests::fixture_after_shared_test_env_lock();
        crate::services::chat::prompt::runtime_guide::template_fixtures::install_prompt_templates(
            root.path(),
        );
        let host_id = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            "test".as_ref(),
        );
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool: sqlx::PgPool = db.connect_and_migrate().await;
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        let channel = ChannelId::new(CHANNEL);
        sqlx::raw_sql("CREATE FUNCTION report_layer() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN PERFORM pg_notify('manifest_8452', (SELECT turn_id FROM prompt_manifests WHERE id = NEW.manifest_id) || ':' || NEW.enabled::text); RETURN NEW; END; $$;
            CREATE TRIGGER saved_layer AFTER INSERT ON prompt_manifest_layers FOR EACH ROW
            WHEN (NEW.layer_name = 'channel_recent_context') EXECUTE FUNCTION report_layer()").execute(&pool).await?;
        let mut signals = sqlx::postgres::PgListener::connect_with(&pool).await?;
        signals.listen("manifest_8452").await?;
        let clear = RecentContextBoundary {
            kind: RecentContextBoundaryKind::Cleared,
            previous_session: None,
        };
        let channel_key = CHANNEL.to_string();
        if after_clear {
            record_recent_context_boundary(Some(&pool), &channel_key, &clear).await?;
        }
        let binding = BindingRoot::enter(root.path());
        let source = ended_source_with(true, false, parent, |_| None);
        let home = root.path().join("codex");
        let binary = crate::services::codex::CodexHostedLaunchable::for_tests("/usr/bin/true");
        let overlay = crate::services::provider_auth_profile::ProviderAuthOverlay::default_for(
            ProviderKind::Codex,
        );
        let cases: &[&str] = if after_clear {
            &["vacant", "idle", "cleared"]
        } else {
            &[
                "empty",
                "vacant",
                "resume",
                "mismatch",
                "expired",
                "idle",
                "behind",
                "ordinary",
                "owner",
                "nonce",
                "snapshot",
                "unplanned",
                "missing",
                "pruned",
                "replaced",
            ]
        };
        for &case in cases {
            if case == "vacant" {
                sqlx::query("INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message) VALUES ('history', $1, 'previous question 8452', 'previous answer 8452')")
                    .bind(CHANNEL.to_string()).execute(&pool).await?;
            }
            if case == "cleared" {
                record_recent_context_boundary(Some(&pool), &channel_key, &clear).await?;
            }
            if matches!(case, "expired" | "idle") {
                let now = std::time::SystemTime::now();
                let age = if case == "expired" { 49 } else { 47 };
                std::fs::File::open(&source.path)?
                    .set_modified(now - std::time::Duration::from_secs(age * 3600))?;
            }
            if case == "behind" {
                writeln!(
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(&source.path)?,
                    "{{}}"
                )?;
            }
            if case == "missing" {
                std::fs::rename(&source.path, source.path.with_extension("held"))?;
            }
            if case == "pruned" {
                std::fs::rename(source.path.parent().unwrap(), home.join("held-day"))?;
            }
            if case == "replaced" {
                std::fs::rename(home.join("held-day"), source.path.parent().unwrap())?;
                std::fs::copy(source.path.with_extension("held"), &source.path)?;
            }
            let mut row = retired();
            if case == "owner"
                && let HostedRecord::Known(record) = &mut row
            {
                record.owner.owner_node = "another-owner".into();
            }
            if case == "nonce"
                && let HostedRecord::Known(record) = &mut row
            {
                record.execution_nonce = "12341234123412341234123412341234".into();
            }
            let session_id = match case {
                "unplanned" | "vacant" | "empty" => None,
                "mismatch" => Some("019e660d-4859-7522-9cee-8ba7c4e7c745"),
                _ => Some(source.session_id.as_str()),
            };
            let recent = load_channel_recent_context(
                Some(&pool),
                channel,
                session_id,
                false,
                false,
                case == "snapshot",
                DispatchProfile::Full,
                true,
            )
            .await
            .unwrap();
            let token = Arc::new(CancelToken::new());
            let built = build_system_prompt_with_manifest(
                "restart fixture",
                None,
                root.path().to_str().unwrap(),
                channel,
                channel,
                "test",
                None,
                PromptProfiles::foreground(DispatchProfile::Full),
                None,
                None,
                None,
                false,
                false,
                Some(&recent),
                Some(case),
            );
            let composed_bytes = built.manifest.as_ref().map(|m| m.total_input_bytes);
            let system = built.for_launch(
                (&shared, &ProviderKind::Codex, channel, case),
                Some((&token, None)),
                Some(recent),
            );
            let turn = CodexHostedTurn {
                session_id,
                working_dir: root.path().to_str().unwrap(),
                system_prompt: Some(&system),
                cancel: Some(token.clone()),
                row: (!matches!(case, "vacant" | "empty")).then_some(&row),
                ..turn_with_row(&pool, &row)
            };
            let scope = session_prompt::Scope::enter(&token);
            let restart = !matches!(
                case,
                "idle" | "mismatch" | "expired" | "cleared" | "ordinary"
            );
            let launch_turn = || {
                let _endpoint_lock = crate::services::claude_tui::hook_server::ENDPOINT_TEST_LOCK
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let _hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(
                    "http://127.0.0.1:9".into(),
                );
                let effort = match case {
                    "behind" | "missing" => Ok(super::effort_resume::owed(
                        &source.session_id,
                        ENDED_NONCE,
                        false,
                    )),
                    "pruned" => Err("mailbox unavailable".into()),
                    _ => Ok(None),
                };
                let launch = launch_of_for_test(
                    &turn,
                    Some(&home),
                    &super::Owed(effort),
                    crate::services::chat::SESSION_OWNER_PORT,
                )
                .unwrap();
                let resumed = matches!(case, "resume" | "idle");
                assert_eq!(launch.resume, resumed, "{case}");
                if resumed {
                    assert_eq!(launch.expected_native_session_id.as_deref(), session_id);
                    assert_eq!(
                        launch.resume_start.as_ref().unwrap().offset,
                        std::fs::metadata(&source.path).unwrap().len()
                    );
                }
                let mut prepared = PreparedIncarnation::prepare_at(
                    "codex",
                    &turn.owner.logical_key,
                    Some(CHANNEL),
                    launch.expected_native_session_id.as_deref(),
                    launch.resume,
                    launch.provider_root,
                )
                .unwrap();
                prepared.context.resume_start = launch.resume_start;
                pane_command_for_test(&turn, &prepared, (&binary, &overlay, &home)).unwrap();
                prepared.context.execution_nonce
            };
            let nonce = tokio::task::block_in_place(|| {
                restart_intent::scope(restart.then(|| "restart-operation".into()), launch_turn)
            });
            let script = std::fs::read_to_string(
                crate::services::session_host::session_temp_path(&turn.owner.logical_key, "sh"),
            )?;
            let argv = script
                .lines()
                .find(|line| line.starts_with("exec "))
                .unwrap();
            let fallback = matches!(
                case,
                "mismatch"
                    | "expired"
                    | "cleared"
                    | "behind"
                    | "ordinary"
                    | "unplanned"
                    | "missing"
                    | "pruned"
            );
            if case == "idle" {
                assert!(argv.contains("resume") && argv.contains(&source.session_id));
            }
            let history = fallback || case == "vacant";
            assert_eq!(argv.contains("[직전 세션"), fallback, "{case}");
            assert_eq!(
                argv.matches("previous question 8452").count(),
                usize::from(history),
                "{case}"
            );
            assert_eq!(
                argv.matches("previous answer 8452").count(),
                usize::from(history),
                "{case}"
            );
            if fallback {
                assert!(argv.contains(&source.session_id));
                assert_eq!(
                    argv.contains(source.path.to_str().unwrap()),
                    !matches!(case, "missing" | "pruned")
                );
                if !matches!(case, "missing" | "pruned") {
                    assert!(argv.contains("provider=codex"));
                }
            }
            options_kept_for_test(&turn, &nonce).unwrap();
            let (send, confirmed) = std::sync::mpsc::channel();
            session_prompt::on_fresh_launch_with_recovery(&token, move |_, pairs| {
                let _ = send.send(pairs);
            });
            session_prompt::observe(&token, "new-turn-session");
            assert_eq!(
                confirmed.try_recv().ok().flatten(),
                match case {
                    "empty" => None,
                    _ => history.then_some(1),
                },
                "{case}"
            );
            drop(scope);
            let expected = format!("{case}:{history}");
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                for _ in 0..1 + usize::from(case == "empty") {
                    while signals.recv().await?.payload() != expected {}
                }
                Ok::<_, sqlx::Error>(())
            })
            .await??;
            let manifest = fetch_prompt_manifest(Some(&pool), case).await?.unwrap();
            let layer = manifest
                .layers
                .iter()
                .find(|l| l.layer_name == "channel_recent_context")
                .unwrap();
            assert_eq!(layer.enabled, history, "{case}");
            if case == "empty" {
                assert_eq!(
                    layer.reason.as_deref(),
                    Some("fresh_session;pairs=0;previous_session=false")
                );
                assert_eq!(Some(manifest.total_input_bytes), composed_bytes);
            }
            if case == "vacant" {
                assert_eq!(
                    layer.reason.as_deref(),
                    Some("fresh_session;pairs=1;previous_session=false")
                );
            }
            if fallback {
                assert_eq!(
                    layer.reason.as_deref(),
                    Some("resume_failed;pairs=1;previous_session=true")
                );
                let preview = layer.redacted_preview.as_deref().unwrap_or_default();
                assert!(
                    !preview.contains(&source.session_id)
                        && !preview.contains(source.path.to_str().unwrap())
                );
                assert!(layer.full_content.is_none());
            }
        }
        drop((signals, shared));
        pool.close().await;
        db.drop().await;
        drop((binding, host_id, env, root, env_lock));
        Ok(())
    }

    #[tokio::test]
    async fn restart_refuses_a_resolution_to_another_rollout_path() {
        ended_source_with(true, false, None, |source| {
            Some(
                source
                    .path
                    .with_file_name(format!("rollout-other-{}.jsonl", source.session_id)),
            )
        });
        assert!(!launch(&retired(), true).resume);
    }

    #[tokio::test]
    async fn a_greeting_without_a_verified_boundary_launches_fresh() {
        let row = retired();
        let bare = launch(&row, true);
        assert!(
            !bare.resume && bare.resume_start.is_none(),
            "no O cursor names an ended session"
        );
        assert!(bare.expected_native_session_id.is_none());
        ended_source(false, false);
        let behind = launch(&row, true);
        assert!(
            !behind.resume && behind.resume_start.is_none(),
            "a cursor behind the ended EOF is never resumed from"
        );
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
