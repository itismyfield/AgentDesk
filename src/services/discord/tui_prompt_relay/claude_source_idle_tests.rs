//! Discovery through the idle entry while the real O host keeps reading its original source.
use super::*;
use crate::services::provider_teardown::test_support::FakeTmux;
use crate::services::session_host;
use crate::services::tmux_common as tc;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, binding_reader::source_id_for};
use crate::services::tui_o::store::{OStore, StoreConfig, rotation::Boundary};
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::{self, HostIo, HostParts, Readiness, test_io::*};
use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context::*, binding_events};

struct BindingRoot;
impl BindingRoot {
    fn at(root: &Path) -> Self {
        binding_events::set_test_root(Some(root));
        Self
    }
}
impl Drop for BindingRoot {
    fn drop(&mut self) {
        binding_events::set_test_root(None);
    }
}

// Reuse the gateway fixture, but let the running host read the production binding log.
struct LoggedHost(Arc<TestHost>);
impl HostIo for LoggedHost {
    type Port = Posts;
    type Lease = AnyLease;
    type Alarms = Alarms;
    type Bindings = ChannelBindingLog;
    async fn port(&self) -> Arc<Posts> {
        self.0.port().await
    }
    fn lease(&self) -> AnyLease {
        self.0.lease()
    }
    fn alarms(&self) -> Alarms {
        self.0.alarms()
    }
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        Arc::new(ChannelBindingLog::new(channel, provider))
    }
    async fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<crate::services::tui_o::writer::activation::ActivationFacts, String> {
        self.0.activation_facts(channel, provider).await
    }
    fn local_custody(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> Result<host::Custody, String> {
        self.0.local_custody(channel, provider)
    }
    fn legacy(&self) -> Arc<dyn crate::services::tui_o::writer::adoption::LegacyView> {
        self.0.legacy()
    }
    async fn legacy_busy(&self, channel: u64) -> bool {
        self.0.legacy_busy(channel).await
    }
    fn relaying(&self, channel: u64) -> bool {
        self.0.relaying(channel)
    }
}

struct Pane {
    tmux: String,
    channel: ChannelId,
    a: String,
    b: String,
    path: PathBuf,
    shared: Arc<SharedData>,
    _home: crate::config::TestEnvVarGuard,
}

fn modified(path: &Path, seconds_ago: u64) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(seconds_ago))
        .unwrap();
}

fn record(session: &str, key: &str, at: &str, body: &str, sdk: bool) -> String {
    let entrypoint = if sdk { "sdk-cli" } else { "cli" };
    format!(
        "{}\n",
        serde_json::json!({"type":"assistant", "sessionId":session, "uuid":key,
        "timestamp":at, "entrypoint":entrypoint, "apiBlockIndex":0, "message":{"id":key, "role":"assistant",
        "content":[{"type":"text", "text":body}], "stop_reason":"end_turn"}})
    )
}

impl Pane {
    fn new(root: &Path, channel: u64) -> Self {
        Self::with_tmux(root, channel, format!("scope-source-{channel}"))
    }
    fn with_tmux(root: &Path, channel: u64, tmux: String) -> Self {
        let (a, b) = (
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        );
        let home = root.join("claude-home");
        let cwd = root.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let home_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CLAUDE_CONFIG_DIR",
            &home,
        );
        let path =
            crate::services::claude_tui::transcript_tail::claude_transcript_path(&cwd, &a, None)
                .unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux.clone(),
            channel_id: Some(channel),
            owner_runtime_root: root.display().to_string(),
            host: None,
            expected_native_session_id: Some(a.clone()),
            launch_mode: "fresh".into(),
            provider_root: Some(home),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        let prepared = PreparedIncarnation::create(context).unwrap();
        let script = session_host::session_temp_path(&tmux, tc::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT);
        std::fs::write(
            &script,
            format!(
                "{}cd '{}'\nexec 'claude' '--session-id' '{a}'\n",
                prepared.env_lines(),
                cwd.display()
            ),
        )
        .unwrap();
        std::fs::write(
            session_host::session_temp_path(&tmux, "spawn_nonce"),
            &prepared.context.execution_nonce,
        )
        .unwrap();
        std::fs::write(session_host::session_temp_path(&tmux, tc::CLAUDE_TUI_HOOK_SETTINGS_TEMP_EXT),
            serde_json::json!({"hooks":{"SessionStart":[{"hooks":[{"command":format!("adk hook --session-id {a}")}]}]}}).to_string()).unwrap();
        modified(Path::new(&script), 1800);
        std::fs::write(
            &path,
            record(&a, "a1", "2026-10-01T01:00:00Z", "A_BODY", false),
        )
        .unwrap();
        modified(&path, 1200);
        let binding = super::super::launch_script::claude_tui_rehydrated_binding(&a, &path);
        dedupe::register_tmux_channel(&tmux, channel);
        assert!(dedupe::register_rehydrated_tmux_runtime_binding(
            "claude", &tmux, channel, binding
        ));
        let shared = crate::services::discord::make_shared_data_for_tests();
        shared
            .tmux_watchers
            .restore_owner_channel_for_tmux_session(&tmux, ChannelId::new(channel));
        Self {
            tmux,
            channel: ChannelId::new(channel),
            a,
            b,
            path,
            shared,
            _home: home_env,
        }
    }
    fn b_path(&self) -> PathBuf {
        self.path.with_file_name(format!("{}.jsonl", self.b))
    }
    fn row(&self) -> super::super::super::inflight::InflightTurnState {
        super::super::super::inflight::InflightTurnState::new(
            ProviderKind::Claude,
            self.channel.get(),
            None,
            1,
            991,
            992,
            "running A".into(),
            None,
            Some(self.tmux.clone()),
            Some(self.path.display().to_string()),
            None,
            17,
        )
    }
    fn replace(&self) {
        std::fs::write(
            self.b_path(),
            record(&self.b, "b1", "2026-10-01T02:00:00Z", "B_BODY", false),
        )
        .unwrap();
    }
    fn grow(&self) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(self.b_path())
            .unwrap()
            .write_all(
                record(&self.b, "b2", "2026-10-01T02:01:00Z", "B_NEW_BODY", false).as_bytes(),
            )
            .unwrap();
    }
    async fn idle(&self) {
        relay_idle_claude_bindings(&self.shared).await;
    }
}

async fn polls() {
    tokio::time::sleep(Duration::from_secs(4)).await;
}

#[test]
fn idle_keeps_source_and_queued_original_without_reposting_legacy_partial() {
    use crate::services::discord::{
        inflight::{self, RelayOwnerKind},
        queue_io::input_owner::admission::{self, Admission, AdmissionState, AdmissionTicket},
        queue_persistence_context,
        recovery_engine::extract_response_from_output_pub,
        shared_state::test_rest,
        tui_prompt_relay::synthetic_start::build_tui_direct_synthetic_inflight_state,
    };
    use crate::services::turn_orchestrator::{PendingQueueItem, queued_head::v2_queue};

    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (root, _env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    dedupe::reset_state_for_tests();
    let _bindings = BindingRoot::at(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let pane = Pane::new(root.path(), 7_572);
            let tmux = FakeTmux::install(&pane.tmux);
            tmux.set_fixture_screen("Ready for input (type message + Enter)\n");
            let provider = ProviderKind::Claude;
            let fallback = |kind| {
                crate::services::provider::tmux_session_fallback_ready_for_input(
                    &pane.tmux,
                    &provider,
                    Some(kind),
                )
            };
            assert!(fallback(RuntimeHandoffKind::LegacyTmuxWrapper).is_some_and(|r| r.is_ready()));
            assert!(fallback(RuntimeHandoffKind::ClaudeTui).is_none());
            let anchor = MessageId::new(10_572);
            let mut lease = dedupe::ExternalInputRelayLease::unassigned(Some(pane.channel.get()));
            lease.turn_id = Some("dormant-legacy-partial".into());
            lease.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
            let mut row = build_tui_direct_synthetic_inflight_state(
                provider.clone(),
                pane.channel,
                MessageId::new(9_572),
                Some(anchor),
                "earlier input",
                &pane.tmux,
                Some(&pane.path),
                0,
                &lease,
                RelayOwnerKind::None,
            );
            row.turn_nonce = Some("dormant-legacy-nonce".into());
            row.turn_start_offset = Some(0);
            row.last_offset = std::fs::metadata(&pane.path).unwrap().len();
            row.full_response = extract_response_from_output_pub(&pane.path.to_string_lossy(), 0);
            assert!(
                row.full_response.contains("A_BODY") && !row.requires_pinned_terminal_recovery()
            );
            inflight::save_inflight_state(&row).unwrap();

            let persistence = queue_persistence_context(&pane.shared, &provider, pane.channel);
            let (queue_path, _) = v2_queue(&persistence, pane.channel).unwrap();
            let mailbox = pane.shared.mailbox(pane.channel);
            mailbox
                .v2_ensure_channel(&persistence, pane.channel)
                .await
                .unwrap();
            let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
                "author_id": 7, "message_id": 11_572, "channel_id": pane.channel.get(),
                "source_message_ids": [11_572], "queued_generation": 1, "text": "next original",
            }))
            .unwrap();
            let ticket = AdmissionTicket::new();
            assert_eq!(
                admission::admit(&mailbox, &original, ticket.clone()).await,
                Admission::Accepted(ticket.clone())
            );
            let queue_before = std::fs::read(&queue_path).unwrap();
            let (requests, _http) = test_rest::recording_mock(20_572, pane.channel.get()).await;

            pane.idle().await;

            let writes: Vec<_> = requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(method, _)| matches!(method.as_str(), "PATCH" | "POST"))
                .cloned()
                .collect();
            assert!(
                writes.is_empty(),
                "legacy partial made Discord requests: {writes:?}"
            );
            let source = source_id_for(&pane.a, &pane.path).unwrap();
            let events = binding_events::binding_events_since(pane.channel.get(), 0).unwrap();
            assert_eq!(
                events.last().unwrap().new,
                binding_events::BindingTarget::Source(source)
            );
            let retained =
                inflight::load_inflight_state_read_only(&provider, pane.channel.get()).unwrap();
            assert_eq!(retained.full_response, row.full_response);
            assert!(!retained.terminal_delivery_completed());
            assert_eq!(std::fs::read(queue_path).unwrap(), queue_before);
            let restarted = crate::services::discord::make_shared_data_for_tests();
            let restored = restarted.mailbox(pane.channel);
            assert!(
                restored
                    .v2_adopt_kept_file(&persistence, pane.channel)
                    .await
                    .unwrap()
            );
            assert_eq!(
                admission::status(&restored, &ticket).await.unwrap(),
                AdmissionState::Committed
            );
            assert!(restored.v2_holds_source(original.message_id).await.unwrap());
            dedupe::reset_state_for_tests();
        });
}

#[test]
fn inflight_idle_discovers_a_growing_replacement_and_keeps_its_boundary_pending() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (root, _env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    let _dedupe = dedupe::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    dedupe::reset_state_for_tests();
    let _bindings = BindingRoot::at(root.path());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::pause();
            let pane = Pane::new(root.path(), 7_571);
            assert_eq!(
                binding_events::binding_events_since(pane.channel.get(), 0)
                    .unwrap()
                    .len(),
                1,
                "the production registration must publish A before the host starts"
            );
            let _tmux = FakeTmux::install(&pane.tmux);
            // The host initializes the empty A itself, then reads A before B exists.
            std::fs::write(&pane.path, b"").unwrap();
            let _selected = crate::services::tui_o::cutover::test_override::force_candidates(&[(
                pane.channel.get(),
                RuntimeHandoffKind::ClaudeTui,
            )]);
            let source = source_id_for(&pane.a, &pane.path).unwrap();
            let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
                .unwrap()
                .unwrap();
            let io = TestHost::new([]);
            let gate = Arc::new(OwnershipGate::default());
            gate.acquired();
            let ready = Arc::new(Readiness::default());
            let hosts = host::start(ShadowProvider::Claude, true, || HostParts {
                io: Arc::new(LoggedHost(io.clone())),
                runtime_root: Some(root.path().into()),
                gate,
                readiness: ready.clone(),
            });
            assert_eq!(hosts.len(), 1, "the real host must start A's channel");
            polls().await;
            assert!(
                ready.is_ready(pane.channel.get()),
                "O host is already reading A: {:?}",
                io.alarms.0.lock().unwrap()
            );
            std::fs::write(
                &pane.path,
                record(&pane.a, "a1", "2026-10-01T01:00:00Z", "A_BODY", false),
            )
            .unwrap();
            modified(&pane.path, 1200);
            polls().await;
            assert_eq!(io.posts.to(pane.channel.get()), ["A_BODY"]);
            let era = store.read_era().unwrap().unwrap();
            let before = store
                .open_channel(&era, pane.channel.get())
                .unwrap()
                .unwrap()
                .cursor(&source)
                .cloned();
            let binding_before = dedupe::runtime_binding_for_tmux_session(&pane.tmux).unwrap();
            let row = pane.row();
            super::super::super::inflight::save_inflight_state(&row).unwrap();
            pane.replace();
            pane.idle().await;
            assert_eq!(
                dedupe::runtime_binding_for_tmux_session(&pane.tmux)
                    .unwrap()
                    .output_path,
                binding_before.output_path,
                "one sample does not prove growth"
            );
            pane.grow();
            // Overlapping callers share the existing source authority and append only one event.
            tokio::join!(pane.idle(), pane.idle());
            let replacement = source_id_for(&pane.b, &pane.b_path()).unwrap();
            let events = binding_events::binding_events_since(pane.channel.get(), 0).unwrap();
            let new: Vec<_> = events
                .iter()
                .filter(|event| {
                    event.new == binding_events::BindingTarget::Source(replacement.clone())
                })
                .collect();
            assert_eq!(new.len(), 1, "inflight idle must publish B without a hook");
            let bound = dedupe::runtime_binding_for_tmux_session(&pane.tmux).unwrap();
            assert_eq!(bound.output_path, pane.b_path().display().to_string());
            assert_eq!(
                bound.last_offset,
                std::fs::metadata(pane.b_path()).unwrap().len(),
                "registration preserves the existing EOF cursor policy for B"
            );
            polls().await;
            let channel = store
                .open_channel(&era, pane.channel.get())
                .unwrap()
                .unwrap();
            assert_eq!(
                channel.cursor(&source).cloned(),
                before,
                "discovery cannot move A's body cursor"
            );
            let link = channel
                .rotation()
                .unwrap()
                .links
                .into_values()
                .find(|link| link.source == replacement)
                .unwrap();
            assert!(
                matches!(link.boundary, Boundary::Pending { .. }),
                "B waits for its start proof: {:?}",
                link.boundary
            );
            assert_eq!(new[0].cause, binding_events::BindingCause::Unknown);
            assert_eq!(
                io.posts.to(pane.channel.get()),
                ["A_BODY"],
                "B has zero POSTs"
            );
            let retained = super::super::super::inflight::load_inflight_state_read_only(
                &ProviderKind::Claude,
                pane.channel.get(),
            )
            .unwrap();
            assert_eq!(
                (retained.output_path, retained.last_offset),
                (row.output_path, row.last_offset)
            );
            for task in hosts {
                task.abort();
                let _ = task.await;
            }
            dedupe::reset_state_for_tests();
        });
}
