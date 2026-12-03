use super::codex_submission::{Operation, Port as ActorPort, Prepared};
use super::*;
use crate::services::tui_o::store::codex_provenance::submit_floor::{
    PreparedLaunch, tests as native,
};
use crate::services::tui_o::store::{InitSource, Initialized, OStore, StoreConfig};
use crate::services::tui_o::writer::binding::ChannelBindingLog;
use crate::services::tui_o::writer::host::{
    Custody, HostIo, HostParts, ManagedWriterHandle, Readiness, start_managed,
};
use crate::services::tui_o::writer::owed::test_support::{Alarms, Lease, Port};
use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{BindingContext, PreparedIncarnation},
};
use dedupe::codex_verified::VerifiedSourceSnapshot;
use dedupe::codex_verified::provenance::decisions::PersistenceReason as P;
use std::{path::Path, sync::MutexGuard};

fn enabled(root: &Path) -> OStore {
    OStore::open_if_enabled(&StoreConfig { enabled: true }, root)
        .unwrap()
        .unwrap()
}
fn initialized(channel: u64, sources: Vec<InitSource>) -> Initialized {
    Initialized {
        policy_parent: None,
        channel,
        sources,
        initial_anchor: 1,
        build_digest: "test".into(),
        at: chrono::Utc::now(),
    }
}

struct Isolation {
    _state: MutexGuard<'static, ()>,
    _env: crate::config::test_env_lock::SharedTestEnvLockGuard,
}
struct Io {
    port: Arc<Port>,
    calls: std::sync::Mutex<Vec<&'static str>>,
}
impl HostIo for Io {
    type Port = Port;
    type Lease = Lease;
    type Alarms = Alarms;
    type Bindings = ChannelBindingLog;
    async fn port(&self) -> Arc<Port> {
        self.calls.lock().unwrap().push("port");
        self.port.clone()
    }
    fn lease(&self) -> Lease {
        self.calls.lock().unwrap().push("lease");
        Lease
    }
    fn alarms(&self) -> Alarms {
        Alarms::default()
    }
    fn bindings(&self, channel: u64, provider: ShadowProvider) -> Arc<ChannelBindingLog> {
        self.calls.lock().unwrap().push("bindings");
        Arc::new(ChannelBindingLog::new(channel, provider))
    }
    async fn activation_facts(
        &self,
        _: u64,
        _: ShadowProvider,
    ) -> Result<super::super::activation::ActivationFacts, String> {
        Ok(Default::default())
    }
    fn local_custody(&self, _: u64, _: ShadowProvider) -> Result<Custody, String> {
        Ok(Custody::Free)
    }
    fn legacy(&self) -> Arc<dyn super::super::adoption::LegacyView> {
        Arc::new(super::super::adoption::NoLegacy)
    }
    async fn legacy_busy(&self, _: u64) -> bool {
        false
    }
    fn relaying(&self, _: u64) -> bool {
        false
    }
}

pub(crate) struct Fixture {
    pub root: tempfile::TempDir,
    pub source: VerifiedSourceSnapshot,
    pub launch: PreparedLaunch,
    pub ready: Arc<Readiness>,
    pub handles: Vec<ManagedWriterHandle>,
    io: Arc<Io>,
    _selection: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    _fake: crate::services::provider_teardown::test_support::FakeTmux,
    _guards: [crate::config::TestEnvVarGuard; 2],
    _env_root: tempfile::TempDir,
    _isolation: Isolation,
}
impl Fixture {
    pub(crate) async fn new(current_proof: bool) -> Self {
        use crate::services::claude_tui::hook_server::observation_ingress::observe_binding_hook;
        use dedupe::binding_context::{
            BINDING_HEADER, CapturedContext, HookBindingEnvelope, ObservedHookProcess,
        };
        let env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let state = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let isolation = Isolation {
            _state: state,
            _env: env,
        };
        let (env_root, guards) =
            dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        dedupe::reset_state_for_tests();
        let root = tempfile::tempdir().unwrap();
        // Hook claims and verified proofs must both sit under the root, so resolve macOS `/var`.
        let base = root.path().canonicalize().unwrap();
        let channel = 584_502_101;
        let id = "019e660d-4859-7522-9cee-8ba7c4e7c743";
        let tmux = format!("p5a2-{}", uuid::Uuid::new_v4().simple());
        let path = base.join(format!("rollout-{id}.jsonl"));
        let mut context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: chrono::Utc::now() - chrono::Duration::seconds(60),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux.clone(),
            channel_id: Some(channel),
            owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(base.clone()),
            first_prompt_digest: Some(format!("sha256:{}", "a".repeat(64))),
            source_policy: Some("verified".into()),
            resume_start: None,
        };
        PreparedIncarnation::create(context.clone()).unwrap();
        let marker = crate::services::tmux_common::session_temp_path(&tmux, "spawn_nonce");
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(&marker, &context.execution_nonce).unwrap();
        dedupe::register_tmux_channel(&tmux, channel);
        dedupe::binding_events::set_test_root(Some(root.path()));
        let fake = crate::services::provider_teardown::test_support::FakeTmux::install(&tmux);
        let at = chrono::Utc::now().to_rfc3339();
        let meta = serde_json::json!({"type":"session_meta","timestamp":at,"payload":{
            "id":id,"timestamp":at,"cwd":root.path(),"source":"cli","originator":"codex_cli_rs"}});
        std::fs::write(&path, format!("{meta}\n")).unwrap();
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.clone().into()),
            observed: ObservedHookProcess::default(),
        };
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(BINDING_HEADER, envelope.encode().unwrap().parse().unwrap());
        let claim = serde_json::json!({"session_id":id,"transcript_path":path,"source":"startup","prompt":null});
        let _observed = observe_binding_hook(
            "codex",
            "session-start",
            Some(id),
            Some(id),
            &claim,
            &headers,
        );
        let source = crate::services::tmux_common::with_tmux_source_authority(
            &tmux,
            VerifiedSourceSnapshot::capture,
        )
        .unwrap();
        if !current_proof {
            context.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
            PreparedIncarnation::create(context.clone()).unwrap();
            std::fs::write(&marker, &context.execution_nonce).unwrap();
            assert!(
                dedupe::binding_events::codex::read_ownership(&context)
                    .unwrap()
                    .verified
                    .is_none()
            );
        }
        let owner = enabled(root.path());
        let bytes = std::fs::read(&path).unwrap();
        use sha2::{Digest, Sha256};
        owner
            .begin_fixture_era(&[channel], chrono::Utc::now(), |c| {
                Ok(initialized(
                    c,
                    vec![crate::services::tui_o::store::InitSource {
                        source_id: source.execution().source.clone(),
                        delivery_start: bytes.len() as u64,
                        prefix_hash: hex::encode(Sha256::digest(&bytes)),
                    }],
                ))
            })
            .unwrap();
        let selection = crate::services::tui_o::cutover::test_override::force_candidates(&[(
            channel,
            crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        )]);
        let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
        gate.acquired();
        let ready = Arc::new(Readiness::default());
        let io = Arc::new(Io {
            port: Arc::new(Port::default()),
            calls: Default::default(),
        });
        let handles = start_managed(
            ShadowProvider::Codex,
            true,
            crate::services::tui_o::cutover::boot_ownership(),
            || HostParts {
                io: io.clone(),
                runtime_root: Some(root.path().into()),
                gate: gate.clone(),
                readiness: ready.clone(),
            },
        );
        assert_eq!(handles.len(), 1);
        tokio::time::sleep(POLL_INTERVAL * 3).await;
        if current_proof {
            assert!(ready.accepts(channel));
        } else {
            assert!(ready.is_hosted(channel));
            assert!(!ready.accepts(channel));
        }
        let launch = PreparedLaunch {
            context,
            episode: native::launch(channel, &source.execution().source).episode,
        };
        Self {
            root,
            source,
            launch,
            ready,
            handles,
            io,
            _selection: selection,
            _fake: fake,
            _guards: guards,
            _env_root: env_root,
            _isolation: isolation,
        }
    }
    pub(crate) fn port(&self) -> ActorPort {
        self.ready
            .submission(self.launch.episode.channel_id)
            .unwrap()
    }
    pub(crate) async fn prepare(&self) -> Prepared {
        let reply = self
            .port()
            .request(Operation::Capture(Box::new((
                self.launch.clone(),
                self.source.execution().clone(),
            ))))
            .await
            .unwrap();
        self.ready
            .prepared_reply(self.launch.episode.channel_id, reply)
            .unwrap()
    }
    pub(crate) fn append(&self, kind: &str, turn: &str) -> u64 {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.source.execution().source.path)
            .unwrap();
        let record = serde_json::json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}});
        writeln!(file, "{record}").unwrap();
        file.metadata().unwrap().len()
    }
    pub(crate) async fn stop(mut self) {
        for handle in self.handles.drain(..) {
            handle.stop_and_join().await.unwrap();
        }
        dedupe::binding_events::set_test_root(None);
        dedupe::reset_state_for_tests();
    }
}

#[tokio::test(start_paused = true)]
async fn p5a2_actor_deny_records_exact_evidence_without_post_or_closed_permission() {
    let f = Fixture::new(true).await;
    let prepared = f.prepare().await;
    let token = crate::services::provider::CancelToken::new();
    token.publish_cancel("independent cancel");
    let deny = dedupe::codex_verified::provenance::CodexEpisodeDeny {
        execution: f.source.execution().clone(),
        episode: f.launch.episode.clone(),
    };
    let reply = f
        .port()
        .request_evidence(Operation::Deny(Box::new(deny.clone())))
        .await
        .unwrap();
    let recorded = f
        .ready
        .with_deny_reply(f.launch.episode.channel_id, reply, |recorded| {
            recorded.deny().clone()
        })
        .unwrap();
    assert_eq!(recorded, deny);
    let read = f
        .ready
        .read_back_original(&f.source, |read| read.projection().clone())
        .await
        .unwrap();
    assert_eq!(read.evidence().denies(), std::slice::from_ref(&deny));
    assert_eq!(
        read.evidence().floors(),
        &[
            crate::services::tui_o::store::codex_provenance::submit_floor::SubmitFloor::NativeFloor(
                Box::new(prepared.floor().clone())
            )
        ]
    );
    let reply = f
        .port()
        .request_evidence(Operation::Deny(Box::new(deny)))
        .await
        .unwrap();
    assert!(f.port().take_closed(reply).is_err());
    assert!(token.cancelled.load(std::sync::atomic::Ordering::Acquire));
    assert!(f.io.port.posts().is_empty());
    f.stop().await;
}
