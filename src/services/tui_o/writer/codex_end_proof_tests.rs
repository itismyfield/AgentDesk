//! A durable Codex End plus its exact first fresh successor Seal proves only that applied hop.

use std::time::{Duration, SystemTime};

use super::*;
use crate::services::tui_o::store::codex_end::{
    self, Appended, CodexEnd, ContextSnapshot, EndBasis, SuccessorSeal,
};
use crate::services::tui_o::writer::ReaderConfig;
use crate::services::tui_o::writer::rotation::{RETIRE_QUIET, Sources, probe};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, PreparedIncarnation, stable_host_identity,
};

struct Contexts {
    _env: (tempfile::TempDir, [crate::config::TestEnvVarGuard; 2]),
    _host: crate::config::TestEnvVarGuard,
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn contexts() -> Contexts {
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let env =
        crate::services::tui_prompt_dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
    let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        std::ffi::OsStr::new("codex-end-proof-host"),
    );
    Contexts {
        _env: env,
        _host: host,
        _lock: lock,
    }
}

fn launched(root: &Path) -> BindingContext {
    launched_with_policy(root, Some("shadow"))
}

fn launched_with_policy(root: &Path, policy: Option<&str>) -> BindingContext {
    let context = BindingContext {
        schema: 1,
        provider: "codex".into(),
        created_at: Utc::now() - chrono::TimeDelta::seconds(5),
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        tmux_session: "tmux".into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
        host: stable_host_identity(),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: Some(root.canonicalize().unwrap()),
        first_prompt_digest: None,
        source_policy: policy.map(str::to_owned),
        resume_start: None,
    };
    PreparedIncarnation::create(context.clone()).unwrap();
    context
}

fn metadata(session: &str) -> Vec<u8> {
    let at = Utc::now().to_rfc3339();
    codex_line(serde_json::json!({"type": "session_meta", "timestamp": at,
        "payload": {"id": session, "timestamp": at, "cwd": "/",
            "source": "cli", "originator": "codex_cli_rs"}}))
}

fn answer(id: &str, text: &str) -> Vec<u8> {
    codex_line(serde_json::json!({"type": "response_item",
        "timestamp": Utc::now().to_rfc3339(), "payload": {
            "type": "message", "role": "assistant", "id": id,
            "content": [{"type": "output_text", "text": text}]}}))
}

fn native(root: &Path, label: &str, body: &[u8]) -> (PathBuf, SourceId) {
    let session = uuid::Uuid::new_v4().hyphenated().to_string();
    let path = root
        .canonicalize()
        .unwrap()
        .join(format!("rollout-{label}-{session}.jsonl"));
    std::fs::write(&path, [metadata(&session), body.to_vec()].concat()).unwrap();
    let source = source_id_for(&session, &path).unwrap();
    (path, source)
}

struct Fixture {
    harness: Harness,
    old_path: PathBuf,
    old: SourceId,
    old_context: BindingContext,
    new_path: PathBuf,
    new: SourceId,
    new_context: BindingContext,
    bindings: Arc<FakeBindings>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_harness(Harness::before_adoption(CHANNEL), Some("shadow"))
    }

    fn with_harness(harness: Harness, policy: Option<&str>) -> Self {
        let mut initial = None;
        let harness = harness.initialize(|root| {
            let (path, source) = native(root, "old", &answer("before", "before"));
            let bytes = std::fs::read(&path).unwrap();
            initial = Some((path, source.clone()));
            vec![InitSource {
                source_id: source,
                delivery_start: bytes.len() as u64,
                prefix_hash: hex::encode(Sha256::digest(&bytes)),
            }]
        });
        let (old_path, old) = initial.unwrap();
        let root = old_path.parent().unwrap();
        let old_context = launched_with_policy(root, policy);
        let new_context = launched_with_policy(root, policy);
        let (new_path, new) = native(root, "new", &answer("new", "new first"));
        let bindings = Arc::new(FakeBindings::new());
        bindings.commit(codex_hop(1, None, &old, &old_context));
        harness.gate.acquired();
        Self {
            harness,
            old_path,
            old,
            old_context,
            new_path,
            new,
            new_context,
            bindings,
        }
    }

    fn end(&self) -> CodexEnd {
        CodexEnd {
            end_id: uuid::Uuid::new_v4().simple().to_string(),
            channel: CHANNEL,
            provider: "codex".into(),
            tmux_session: "tmux".into(),
            execution_nonce: self.old_context.execution_nonce.clone(),
            host: self.old_context.host.clone().unwrap(),
            owner_runtime_root: self.old_context.owner_runtime_root.clone(),
            provider_root: self.old_path.parent().unwrap().to_path_buf(),
            source: self.old.clone(),
            binding_seq: 1,
            captured_at: Utc::now(),
            ended_at: Utc::now(),
            basis: EndBasis::ExplicitClear,
            context: ContextSnapshot::from(&self.old_context),
            successor: None,
        }
    }

    fn seal(&self, seq: u64) -> SuccessorSeal {
        SuccessorSeal {
            execution_nonce: self.new_context.execution_nonce.clone(),
            binding_seq: seq,
            source: self.new.clone(),
            context: ContextSnapshot::from(&self.new_context),
        }
    }

    fn publish(&self, end: &CodexEnd, seal: Option<&SuccessorSeal>) {
        let root = self.harness._runtime.path();
        assert_eq!(codex_end::append(root, end), Ok(Appended::Durable));
        if let Some(seal) = seal {
            assert_eq!(
                codex_end::seal(root, CHANNEL, &end.end_id, seal),
                Ok(Appended::Durable)
            );
        }
    }

    fn bind(&self) {
        self.bindings
            .commit(codex_hop(2, Some(&self.old), &self.new, &self.new_context));
    }

    fn engine(&self, configured: bool, at: SystemTime) -> ReaderEngine {
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Codex, self.bindings.clone());
        if configured {
            sources = sources.with_readers(ReaderConfig { dormant: true });
        }
        let mut writer = self.harness.writer();
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        sources
            .resume_at(&mut writer, &mut deriver, &mut owed, at)
            .unwrap();
        sources.follow(&mut writer).unwrap();
        (sources, writer, deriver, owed)
    }
}

fn codex_hop(
    seq: u64,
    old: Option<&SourceId>,
    new: &SourceId,
    context: &BindingContext,
) -> BindingEvent {
    let mut event = hop_at(seq, "tmux", old, new, BindingCause::Startup, "");
    event.provider = ShadowProvider::Codex;
    event.execution_nonce = context.execution_nonce.clone();
    event
}

#[tokio::test(start_paused = true)]
async fn herdr_codex_clear_drains_and_retires_only_its_old_cursor() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState, SourceRef,
    };
    use crate::services::claude_tui::hook_server::{
        adoption_retry::DurableKind, observation_ingress::IngressOutcome,
    };
    use crate::services::codex::herdr_turn::restart_intent::live_source;
    use crate::services::codex_tui::execution_end::{attempt, herdr};
    use crate::services::codex_tui::session::source_observation::{
        CodexHookSourceClaim, CodexRolloutSource, verify_codex_hook_source,
    };
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::tui_o::writer::binding::BindingLog;
    use crate::services::tui_prompt_dedupe::binding_context::{
        CapturedContext, HookBindingEnvelope,
    };
    use crate::services::tui_prompt_dedupe::binding_events::{self, BindingTarget, HookSignal};
    use crate::services::tui_prompt_dedupe::{
        install_herdr_execution, observe_codex_herdr_hook, register_codex_herdr_placeholder,
        release_herdr_execution,
    };
    use std::io::Write;

    let _contexts = contexts();
    let harness = Harness::before_adoption(CHANNEL);
    let _runtime = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        harness._runtime.path(),
    );
    let fixture = Fixture::with_harness(harness, None);
    let root = crate::config::runtime_root().unwrap();
    struct RestoreBindingRoot(Option<PathBuf>);
    impl Drop for RestoreBindingRoot {
        fn drop(&mut self) {
            binding_events::set_test_root(self.0.as_deref());
        }
    }
    let _binding_root = RestoreBindingRoot(binding_events::test_root());
    binding_events::set_test_root(Some(&root));
    let bind = |context: &BindingContext, source: &SourceId| {
        let verified = verify_codex_hook_source(
            context.provider_root.as_deref().unwrap(),
            &CodexHookSourceClaim {
                session_id: &source.session_id,
                transcript_path: Some(&source.path),
                expected_source: CodexRolloutSource::Cli,
            },
        )
        .unwrap();
        let hook = HookSignal {
            event: "session_start".into(),
            source: Some("startup".into()),
            transcript_path: Some(source.path.display().to_string()),
            received_at: Utc::now(),
            published_at: None,
        };
        assert!(
            binding_events::codex::record(context, &source.session_id, &hook, Some(&verified))
                .unwrap()
        );
    };
    let old = &fixture.old_context;
    let owner = HostedOwner {
        provider: old.provider.clone(),
        channel_id: CHANNEL.to_string(),
        logical_key: old.tmux_session.clone(),
        owner_node: "local".into(),
        discord_token_hash: "test-token".into(),
        runtime_root: old.owner_runtime_root.clone(),
    };
    let source_ref = SourceRef {
        runtime_root: owner.runtime_root.clone(),
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        execution_nonce: old.execution_nonce.clone(),
        initial_source: None,
        baseline_event_seq: None,
    };
    let endpoint = HerdrLaunchEndpoint {
        execution_node: owner.owner_node.clone(),
        config_key: "test-endpoint".into(),
        socket_addr: "/fixture/herdr.sock".into(),
        herdr_session: "test-session".into(),
    };
    let mut execution =
        HostedExecution::pending(owner.clone(), old.execution_nonce.clone(), source_ref);
    execution.state = HostedState::Bound;
    execution.location = Some(HostedLocation {
        host: "herdr".into(),
        execution_node: endpoint.execution_node.clone(),
        endpoint_config_key: endpoint.config_key.clone(),
        socket_addr: endpoint.socket_addr.clone(),
        named_session: endpoint.herdr_session.clone(),
        pane_id: "pane-test".into(),
    });
    install_herdr_execution(&old.tmux_session, &old.execution_nonce);
    let marker = crate::services::tmux_common::session_temp_path(&old.tmux_session, "spawn_nonce");
    std::fs::write(&marker, &old.execution_nonce).unwrap();
    register_codex_herdr_placeholder(&old.tmux_session, CHANNEL);
    let envelope = HookBindingEnvelope {
        context: CapturedContext::Captured(old.clone().into()),
        observed: Default::default(),
    };
    let hook = |path: &Path| {
        let hook = HookSignal {
            event: "session_start".into(),
            source: Some("startup".into()),
            transcript_path: Some(path.display().to_string()),
            received_at: Utc::now(),
            published_at: None,
        };
        observe_codex_herdr_hook(&fixture.old.session_id, &hook, Some(&envelope)).unwrap()
    };
    let temporarily_unavailable = fixture.old_path.with_extension("waiting");
    std::fs::rename(&fixture.old_path, &temporarily_unavailable).unwrap();
    assert_eq!(
        hook(&fixture.old_path),
        IngressOutcome::Durable(DurableKind::Pending)
    );
    assert!(live_source(CHANNEL, &execution).is_err());
    std::fs::rename(temporarily_unavailable, &fixture.old_path).unwrap();
    assert_eq!(
        hook(&fixture.old_path),
        IngressOutcome::Durable(DurableKind::Adopted)
    );
    let events = binding_events::binding_events_since(CHANNEL, 0).unwrap();
    assert!(matches!(
        &events[..],
        [pending, resolved] if matches!(pending.new, BindingTarget::Pending { .. })
            && matches!(&resolved.new, BindingTarget::Resolved { pending_seq, source }
                if *pending_seq == pending.seq && *source == fixture.old)
    ));
    assert!(
        binding_events::codex::settled::read(CHANNEL, &old.tmux_session)
            .unwrap()
            .is_none(),
        "a bare Herdr pair does not grant verified tmux authority"
    );
    // Capture an ordinary metadata row so the live cursor is durable before the clear.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&fixture.old_path)
        .unwrap()
        .write_all(&codex_line(
            serde_json::json!({"type": "turn_context", "payload": {}}),
        ))
        .unwrap();
    let now = SystemTime::now();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Codex, Arc::new(BindingLog));
    let mut writer = fixture.harness.writer();
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
    let mut owed = VecDeque::new();
    sources
        .resume_at(&mut writer, &mut deriver, &mut owed, now)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    let mut wrong_execution = execution.clone();
    wrong_execution.execution_nonce = fixture.new_context.execution_nonce.clone();
    assert!(live_source(CHANNEL, &wrong_execution).is_err());
    assert_eq!(
        live_source(CHANNEL, &execution)
            .expect("resolved Herdr cursor")
            .1,
        fixture.old
    );
    release_herdr_execution(&old.tmux_session, &old.execution_nonce);
    let _ = crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&old.tmux_session);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&fixture.old_path)
        .unwrap()
        .write_all(&answer("late", "old final"))
        .unwrap();
    let streaming = attempt::begin(Some(CHANNEL), Some(&owner.logical_key));
    streaming.finish_spawn();
    herdr::record_clear(CHANNEL, &execution).unwrap();
    drop(streaming);
    execution.state = HostedState::Retired;
    let _attempt = attempt::begin(Some(CHANNEL), Some(&owner.logical_key));
    let claim = herdr::Claim::take(
        CHANNEL,
        &owner,
        &endpoint,
        Some(&HostedRecord::Known(execution)),
    )
    .expect("the first attempt claims the exact clear");
    bind(&fixture.new_context, &fixture.new);
    claim.seal(&fixture.new_context, &fixture.new);
    let ends = codex_end::read_durable(&root, CHANNEL).unwrap();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].successor.as_ref().unwrap().source, fixture.new);
    sources.follow(&mut writer).unwrap();
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    deliver_all(&mut writer, &mut owed).await;
    let mut posts = fixture.harness.port.posts();
    posts.sort();
    assert_eq!(posts, ["new first", "old final"]);
    sources.tend_at(&mut writer, now).unwrap();
    tokio::time::advance(RETIRE_QUIET).await;
    sources.tend_at(&mut writer, now + RETIRE_QUIET).unwrap();
    assert!(retired(&fixture.harness, &fixture.old));
    assert!(!retired(&fixture.harness, &fixture.new));
}

#[tokio::test(start_paused = true)]
async fn a_codex_seal_never_proves_an_edge_that_a_later_binding_replaced() {
    let _contexts = contexts();
    let fixture = Fixture::new();
    fixture.bind();
    fixture.publish(&fixture.end(), Some(&fixture.seal(2)));
    let context = launched(fixture.old_path.parent().unwrap());
    let (_, third) = native(fixture.old_path.parent().unwrap(), "replacement", b"");
    fixture
        .bindings
        .commit(codex_hop(3, Some(&fixture.old), &third, &context));
    let (_sources, _writer, ..) = fixture.engine(false, SystemTime::now());
    let next = successor(&fixture.harness, &fixture.old);
    assert_eq!(next.source, third);
    assert_eq!(next.seq, Some(3));
    assert_eq!(
        next.proof, None,
        "the seal only names the superseded A to B hop"
    );
}

#[tokio::test(start_paused = true)]
async fn codex_end_only_and_mismatched_identity_evidence_never_prove_a_hop() {
    let _contexts = contexts();
    for case in [
        "end_only",
        "binding_nonce",
        "binding_pane",
        "end_source",
        "seal_source",
        "end_inode",
        "seal_inode",
        "old_snapshot",
        "new_snapshot",
        "host",
        "root",
        "seal_sequence",
        "replaced_native_file",
        "non_cli_native_source",
    ] {
        let fixture = Fixture::new();
        let mut hop = codex_hop(2, Some(&fixture.old), &fixture.new, &fixture.new_context);
        match case {
            "binding_nonce" => hop.execution_nonce = uuid::Uuid::new_v4().simple().to_string(),
            "binding_pane" => hop.tmux_session = "other-pane".into(),
            _ => {}
        }
        fixture.bindings.commit(hop);
        let (mut sources, mut writer, ..) = fixture.engine(false, SystemTime::now());
        assert_eq!(successor(&fixture.harness, &fixture.old).proof, None);
        let mut end = fixture.end();
        let mut seal = fixture.seal(2);
        match case {
            "end_source" => {
                end.source = native(fixture.old_path.parent().unwrap(), "other-old", b"").1
            }
            "seal_source" => {
                seal.source = native(fixture.old_path.parent().unwrap(), "other-new", b"").1
            }
            "end_inode" => end.source.ino += 1,
            "seal_inode" => seal.source.ino += 1,
            "old_snapshot" => end.context.created_at += chrono::TimeDelta::nanoseconds(1),
            "new_snapshot" => seal.context.created_at += chrono::TimeDelta::nanoseconds(1),
            "host" => {
                end.host = "another-host".into();
                end.context.host = Some(end.host.clone());
                seal.context.host = Some(end.host.clone());
            }
            "root" => end.provider_root = end.provider_root.parent().unwrap().to_path_buf(),
            "seal_sequence" => seal.binding_seq = 3,
            _ => {}
        }
        fixture.publish(&end, (case != "end_only").then_some(&seal));
        if case == "replaced_native_file" {
            let saved = fixture.new_path.with_extension("saved");
            std::fs::rename(&fixture.new_path, &saved).unwrap();
            std::fs::copy(&saved, &fixture.new_path).unwrap();
            let replacement = source_id_for(&fixture.new.session_id, &fixture.new_path).unwrap();
            assert_ne!(
                replacement.ino, fixture.new.ino,
                "fixture replaces the inode"
            );
        }
        if case == "non_cli_native_source" {
            let bytes = std::fs::read(&fixture.new_path).unwrap();
            let mut rows = bytes.split_inclusive(|byte| *byte == b'\n');
            let mut meta: serde_json::Value = serde_json::from_slice(rows.next().unwrap()).unwrap();
            meta["payload"]["source"] = "exec".into();
            let rewritten = [codex_line(meta), rows.flatten().copied().collect()].concat();
            std::fs::write(&fixture.new_path, rewritten).unwrap();
        }
        sources.follow(&mut writer).unwrap();
        assert_eq!(
            successor(&fixture.harness, &fixture.old).proof,
            None,
            "{case} must not supply rotation proof"
        );
        assert!(!retired(&fixture.harness, &fixture.old), "{case}");
    }
}

async fn deliver_all(writer: &mut Writer, owed: &mut VecDeque<Derived>) {
    while let Some(item) = owed.pop_front() {
        writer.deliver(&item).await;
    }
}

async fn validated(sources: &Sources<FakeBindings>) {
    for _ in 0..1000 {
        if probe::ready(sources) {
            return;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("prefix validation did not finish");
}
