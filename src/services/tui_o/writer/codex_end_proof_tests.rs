use crate::services::session_host;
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
        owner_runtime_root: session_host::current_tmux_owner_marker(),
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

    fn restart_end(&self, open_after: u64) {
        use crate::services::tui_o::store::restart_end as store_end;

        let bytes = std::fs::read(&self.old_path).unwrap();
        let end = store_end::RestartEnd {
            end_id: uuid::Uuid::new_v4().simple().to_string(),
            channel: CHANNEL,
            provider: ShadowProvider::Codex,
            tmux_session: "tmux".into(),
            execution_nonce: self.old_context.execution_nonce.clone(),
            binding_seq: 1,
            source: self.old.clone(),
            cutoff: bytes.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&bytes)),
            open_after,
            native_turn_id: Some("t".into()),
            failure: None,
        };
        assert_eq!(
            store_end::append(self.harness._runtime.path(), &end),
            Ok(store_end::Appended::Durable)
        );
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
async fn hosted_codex_clear_drains_and_retires_only_its_old_cursor() {
    exercise_hosted_codex_clear(None, false).await;
}

#[tokio::test(start_paused = true)]
async fn hosted_codex_clear_retries_exact_evidence_and_drains_only_its_old_cursor() {
    use crate::services::tui_o::store::fault::Step;

    for step in [Step::Write, Step::ReplaceDirSync] {
        exercise_hosted_codex_clear(Some(step), false).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_second_hosted_codex_clear_revokes_its_predecessors_unused_ticket() {
    exercise_hosted_codex_clear(None, true).await;
}

async fn exercise_hosted_codex_clear(
    fault_step: Option<crate::services::tui_o::store::fault::Step>,
    revoke: bool,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState, SourceRef,
    };
    use crate::services::claude_tui::hook_server::{
        adoption_retry::DurableKind, observation_ingress::IngressOutcome,
    };
    use crate::services::codex::hosted_turn::restart_intent::live_source;
    use crate::services::codex_tui::execution_end::{attempt, hosted};
    use crate::services::hosted_launch::HostedLaunchEndpoint;
    use crate::services::tui_o::store::fault::{self, Step};
    use crate::services::tui_o::writer::binding::BindingLog;
    use crate::services::tui_prompt_dedupe::binding_context::{
        CapturedContext, HookBindingEnvelope,
    };
    use crate::services::tui_prompt_dedupe::binding_events::{self, BindingTarget, HookSignal};
    use crate::services::tui_prompt_dedupe::{
        install_hosted_execution, observe_codex_hosted_hook, register_codex_hosted_placeholder,
        release_hosted_execution,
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
    let dir = root.join(codex_end::DIR_NAME);
    let fail = || {
        fault_step.map(|step| fault::plant(&dir, step, std::io::ErrorKind::StorageFull, Some(1)))
    };
    let pressure_registry = || {
        for channel in 10_000..10_128 {
            let logical = format!("unrelated-{channel}");
            let _attempt = attempt::begin(Some(channel), Some(&logical));
        }
    };
    struct RestoreBindingRoot(Option<PathBuf>);
    impl Drop for RestoreBindingRoot {
        fn drop(&mut self) {
            binding_events::set_test_root(self.0.as_deref());
        }
    }
    let _binding_root = RestoreBindingRoot(binding_events::test_root());
    binding_events::set_test_root(Some(&root));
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
    let endpoint = HostedLaunchEndpoint {
        execution_node: owner.owner_node.clone(),
        config_key: "test-endpoint".into(),
        socket_addr: "/fixture/hosted.sock".into(),
        session_name: "test-session".into(),
    };
    let mut execution =
        HostedExecution::pending(owner.clone(), old.execution_nonce.clone(), source_ref);
    execution.state = HostedState::Bound;
    execution.location = Some(HostedLocation {
        host: "herdr_core".into(),
        execution_node: endpoint.execution_node.clone(),
        endpoint_config_key: endpoint.config_key.clone(),
        socket_addr: endpoint.socket_addr.clone(),
        named_session: endpoint.session_name.clone(),
        pane_id: "pane-test".into(),
    });
    let prepare_hook = |context: &BindingContext| {
        install_hosted_execution(&context.tmux_session, &context.execution_nonce);
        let marker = session_host::session_temp_path(&context.tmux_session, "spawn_nonce");
        std::fs::write(marker, &context.execution_nonce).unwrap();
        register_codex_hosted_placeholder(&context.tmux_session, CHANNEL);
        HookBindingEnvelope {
            context: CapturedContext::Captured(context.clone().into()),
            observed: Default::default(),
        }
    };
    let hook = |envelope: &HookBindingEnvelope, session: &str, path: &Path| {
        let hook = HookSignal {
            event: "session_start".into(),
            source: Some("startup".into()),
            transcript_path: Some(path.display().to_string()),
            received_at: Utc::now(),
            published_at: None,
        };
        observe_codex_hosted_hook(session, &hook, Some(envelope)).unwrap()
    };
    let resolve = |envelope: &HookBindingEnvelope, source: &SourceId| {
        let temporarily_unavailable = source.path.with_extension("waiting");
        std::fs::rename(&source.path, &temporarily_unavailable).unwrap();
        assert_eq!(
            hook(envelope, &source.session_id, &source.path),
            IngressOutcome::Durable(DurableKind::Pending)
        );
        std::fs::rename(temporarily_unavailable, &source.path).unwrap();
        assert_eq!(
            hook(envelope, &source.session_id, &source.path),
            IngressOutcome::Durable(DurableKind::Adopted)
        );
    };
    resolve(&prepare_hook(old), &fixture.old);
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
        "a bare Hosted pair does not grant verified tmux authority"
    );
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
            .expect("resolved Hosted cursor")
            .1,
        fixture.old
    );
    release_hosted_execution(&old.tmux_session, &old.execution_nonce);
    let _ = crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&old.tmux_session);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&fixture.old_path)
        .unwrap()
        .write_all(&answer("late", "old final"))
        .unwrap();
    let streaming = attempt::begin(Some(CHANNEL), Some(&owner.logical_key));
    streaming.finish_spawn();
    let fault = fail();
    let clear = hosted::record_clear(CHANNEL, &execution);
    drop(fault);
    drop(streaming);
    let mut successor = execution.clone();
    successor
        .execution_nonce
        .clone_from(&fixture.new_context.execution_nonce);
    successor
        .source_ref
        .execution_nonce
        .clone_from(&successor.execution_nonce);
    execution.state = HostedState::Retired;
    if fault_step.is_some() {
        assert!(clear.is_err());
        let before_retry = codex_end::read(&root, CHANNEL).unwrap();
        pressure_registry();
        wrong_execution.state = HostedState::Retired;
        hosted::clear_retired(CHANNEL, &wrong_execution).unwrap();
        assert_eq!(codex_end::read(&root, CHANNEL).unwrap(), before_retry);
        hosted::clear_retired(CHANNEL, &execution).unwrap();
        if let Some(previous) = before_retry.first() {
            assert_eq!(
                codex_end::read(&root, CHANNEL).unwrap()[0].end_id,
                previous.end_id
            );
        }
    } else {
        clear.unwrap();
    }
    if revoke {
        hosted::clear_retired(CHANNEL, &execution).unwrap();
    }
    let _attempt = attempt::begin(Some(CHANNEL), Some(&owner.logical_key));
    let successor_hook = prepare_hook(&fixture.new_context);
    resolve(&successor_hook, &fixture.new);
    let fault = fail();
    hosted::observe_successor(
        CHANNEL,
        &owner,
        &endpoint,
        Some(&HostedRecord::Known(Box::new(execution))),
        &fixture.new_context,
        &fixture.new,
    );
    drop(fault);
    if fault_step.is_some() {
        pressure_registry();
        if fault_step == Some(Step::Write) {
            hosted::retry_successor(CHANNEL, &owner, &old.execution_nonce);
            assert!(
                codex_end::read(&root, CHANNEL).unwrap()[0]
                    .successor
                    .is_none()
            );
        }
        hosted::retry_successor(CHANNEL, &owner, &successor.execution_nonce);
    }
    let ends = codex_end::read_durable(&root, CHANNEL).unwrap();
    assert_eq!(ends.len(), 1);
    if revoke {
        assert!(ends[0].successor.is_none());
        release_hosted_execution(&successor.owner.logical_key, &successor.execution_nonce);
        let _ = crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&owner.logical_key);
        return;
    }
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

    let (store, source) = live_source(CHANNEL, &successor).expect("live successor cursor");
    assert_eq!(source, fixture.new);
    let pending_session = uuid::Uuid::new_v4().to_string();
    let pending_path = fixture
        .new_path
        .with_file_name(format!("rollout-next-{pending_session}.jsonl"));
    assert_eq!(
        hook(&successor_hook, &pending_session, &pending_path),
        IngressOutcome::Durable(DurableKind::Pending)
    );
    let history = binding_events::binding_events_since(CHANNEL, 0).unwrap();
    let last = history.last().unwrap();
    assert_eq!(
        last.execution_nonce.as_deref(),
        Some(successor.execution_nonce.as_str())
    );
    assert!(
        matches!(&last.new, BindingTarget::Pending { payload_session_id, .. }
        if payload_session_id == &pending_session)
    );
    assert!(
        store
            .peek_cursors(CHANNEL)
            .unwrap()
            .iter()
            .any(|cursor| cursor.source == source && !cursor.retired)
    );
    assert!(
        live_source(CHANNEL, &successor).is_err(),
        "pending successor must block the still-live cursor"
    );
    release_hosted_execution(&successor.owner.logical_key, &successor.execution_nonce);
    let _ = crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(
        &successor.owner.logical_key,
    );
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

#[tokio::test(start_paused = true)]
async fn physical_end_seals_only_released_codex_body_once() {
    use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION, UnitKind};
    use crate::services::tui_o::store::spool::source_key;

    let _contexts = contexts();
    let started = |turn| {
        codex_line(serde_json::json!({
            "type": "event_msg", "payload": {"type": "task_started", "turn_id": turn}
        }))
    };
    let announced = |turn, id, text| {
        codex_line(serde_json::json!({
            "type": "event_msg", "payload": {"type": "item_completed", "turn_id": turn,
                "item": {"type": "AgentMessage", "id": id,
                    "content": [{"type": "Text", "text": text}]}}
        }))
    };
    let question = codex_line(serde_json::json!({
        "type": "event_msg", "payload": {"type": "item_completed", "turn_id": "t",
            "item": {"type": "AgentMessage", "id": "async_question", "delivery": "async",
                "questions": [{"title": "Which?", "options": ["First"]}],
                "content": [{"type": "Text", "text": "Which?\n- First"}]}}
    }));
    let append = |path: &Path, bytes: &[u8]| {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    };
    let text = "remaining body";
    for normal_first in [false, true] {
        let fixture = Fixture::new();
        let now = SystemTime::now();
        let (mut sources, mut writer, mut deriver, mut owed) = fixture.engine(false, now);
        let opener = started("t");
        let open_after = fixture.old_path.metadata().unwrap().len() + opener.len() as u64;
        append(&fixture.old_path, &opener);
        append(&fixture.old_path, &announced("t", "msg_k", text));
        append(&fixture.old_path, &question);
        if normal_first {
            append(&fixture.old_path, &answer("msg_k", text));
        }
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert_eq!(owed.len(), usize::from(normal_first));
        assert_eq!(deriver.sealed("msg_k", UnitKind::Body), normal_first);
        assert!(!deriver.knows("async_question", UnitKind::Body));
        deliver_all(&mut writer, &mut owed).await;

        let key = source_key(&fixture.new);
        let mut at = fixture.new_path.metadata().unwrap().len();
        for line in [
            started("other"),
            announced("other", "other_body", "another window"),
        ] {
            append(&fixture.new_path, &line);
            let record = CapturedRecord {
                start: at,
                end: at + line.len() as u64,
                line: line[..line.len() - 1].to_vec(),
            };
            at = record.end;
            assert!(
                deriver
                    .derive_owed(
                        (&fixture.new, &key),
                        &record,
                        IDENTITY_VERSION,
                        || { Err("not an input notice".into()) },
                        |_| None
                    )
                    .is_empty()
            );
        }

        fixture.restart_end(open_after);
        super::super::restart_end::refresh(
            &mut writer,
            &mut deriver,
            fixture.bindings.as_ref(),
            ShadowProvider::Codex,
        )
        .await
        .unwrap();
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        if normal_first {
            assert!(owed.is_empty());
        } else {
            assert!(matches!(owed.front(), Some(Derived::Piece(piece))
                if piece.unit_key.native_key == "msg_k" && piece.payload == text
                    && piece.notice_origin.is_none()));
            assert_eq!(owed.len(), 1);
        }
        assert!(deriver.sealed("msg_k", UnitKind::Body));
        assert!(deriver.knows("other_body", UnitKind::Body));
        assert!(!deriver.sealed("other_body", UnitKind::Body));
        deliver_all(&mut writer, &mut owed).await;
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert!(owed.is_empty());

        drop((sources, writer, deriver));
        let mut writer = fixture.harness.writer();
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Codex, fixture.bindings.clone());
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        super::super::restart_end::refresh(
            &mut writer,
            &mut deriver,
            fixture.bindings.as_ref(),
            ShadowProvider::Codex,
        )
        .await
        .unwrap();
        sources
            .resume_at(&mut writer, &mut deriver, &mut owed, now)
            .unwrap();
        sources.follow(&mut writer).unwrap();
        assert!(deriver.sealed("msg_k", UnitKind::Body));
        assert!(owed.is_empty());
        if !normal_first {
            append(&fixture.old_path, &answer("msg_k", text));
        }
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert!(owed.is_empty());
        assert_eq!(fixture.harness.port.posts(), [text]);
    }
}

#[tokio::test(start_paused = true)]
async fn an_upgrade_finishes_only_the_async_body_a_restart_end_started_posting() {
    use super::super::recovery_tests::{header_version, payloads, segments};
    use crate::services::tui_o::shadow::CODEX_ASYNC_MESSAGE_VERSION;
    use crate::services::tui_o::writer::pieces::owed_coord_key;

    let _contexts = contexts();
    for (length, pieces) in [(2001, 2), (4001, 3)] {
        let fixture = Fixture::new();
        let now = SystemTime::now();
        let (mut sources, mut writer, mut deriver, mut owed) = fixture.engine(false, now);
        let opener = codex_line(serde_json::json!({
            "type": "event_msg", "payload": {"type": "task_started", "turn_id": "t"}
        }));
        let open_after = fixture.old_path.metadata().unwrap().len() + opener.len() as u64;
        append(&fixture.old_path, &opener);
        for (id, text) in [
            ("call_started", "a".repeat(length)),
            ("call_waiting", "never sent".into()),
        ] {
            let message = codex_line(serde_json::json!({
                "type": "event_msg", "payload": {"type": "item_completed", "turn_id": "t",
                    "item": {"type": "AgentMessage", "id": id, "delivery": "async",
                        "content": [{"type": "Text", "text": text}]}}
            }));
            append(&fixture.old_path, &message);
        }
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        let planned = payloads(&owed);
        assert_eq!(planned.len(), pieces + 1);
        assert_eq!(writer.deliver(&owed.pop_front().unwrap()).await, Step::Done);
        drop((sources, writer, deriver));
        for segment in segments(&fixture.harness) {
            header_version(&segment, Some(CODEX_ASYNC_MESSAGE_VERSION - 1));
        }
        fixture.restart_end(open_after);

        for settled in [false, true] {
            let mut writer = fixture.harness.writer();
            let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
            super::super::restart_end::refresh(
                &mut writer,
                &mut deriver,
                fixture.bindings.as_ref(),
                ShadowProvider::Codex,
            )
            .await
            .unwrap();
            let mut sources =
                Sources::new(CHANNEL, ShadowProvider::Codex, fixture.bindings.clone());
            let mut owed = VecDeque::new();
            sources
                .resume_at(&mut writer, &mut deriver, &mut owed, now)
                .unwrap();
            let mut left: Vec<_> = (1..pieces as u32)
                .map(|index| ("call_started", Some(index)))
                .chain([("call_waiting", None)])
                .collect();
            if settled {
                left.clear();
            }
            let found: Vec<_> = owed
                .iter()
                .filter_map(owed_coord_key)
                .map(|(key, index)| (key.native_key.as_str(), index))
                .collect();
            assert_eq!(found, left);
            assert!(!deriver.has_unsealed());
            deliver_all(&mut writer, &mut owed).await;
        }
        assert_eq!(fixture.harness.port.posts(), planned[..pieces]);
    }
}

#[tokio::test(start_paused = true)]
async fn retired_restart_end_replays_across_a_positive_delivery_start() {
    use crate::services::tui_o::shadow::{
        CaptureOutcome, CaptureSource, UnitKind, capture::SourceCapture,
    };
    use crate::services::tui_o::store::restart_end as store_end;
    use sha2::{Digest, Sha256};
    use std::io::Write;

    let guards = contexts();
    let fixture = Fixture::new();
    let base = std::fs::read(&fixture.old_path).unwrap();
    let mut capture = SourceCapture::reopen(
        fixture.old.clone(),
        base.len() as u64,
        &hex::encode(Sha256::digest(&base)),
    )
    .unwrap();
    let mut source = std::fs::OpenOptions::new()
        .append(true)
        .open(&fixture.old_path)
        .unwrap();
    let opener = codex_line(serde_json::json!({
        "type": "event_msg", "payload": {"type": "task_started", "turn_id": "t"}
    }));
    let body = codex_line(serde_json::json!({
        "type": "event_msg", "payload": {"type": "item_completed", "turn_id": "t",
            "item": {"type": "AgentMessage", "id": "end-body",
                "content": [{"type": "Text", "text": "stored before cutoff"}]}}
    }));
    let open_after = base.len() + opener.len();
    source.write_all(&opener).unwrap();
    source.write_all(&body).unwrap();
    let through = [base.as_slice(), opener.as_slice(), body.as_slice()].concat();
    let end = store_end::RestartEnd {
        end_id: uuid::Uuid::new_v4().simple().to_string(),
        channel: CHANNEL,
        provider: ShadowProvider::Codex,
        tmux_session: "tmux".into(),
        execution_nonce: fixture.old_context.execution_nonce.clone(),
        binding_seq: 1,
        source: fixture.old.clone(),
        cutoff: through.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(&through)),
        open_after: open_after as u64,
        native_turn_id: Some("t".into()),
        failure: None,
    };
    assert_eq!(
        store_end::append(fixture.harness._runtime.path(), &end),
        Ok(store_end::Appended::Durable)
    );
    source
        .write_all(&answer("after-end", "stored after cutoff"))
        .unwrap();
    drop(source);
    let CaptureOutcome::Batch(batch) = capture.poll(1 << 20) else {
        panic!("restart spool was not captured");
    };
    assert!(batch.captured_through > end.cutoff);
    let mut writer = fixture.harness.writer();
    writer.store().attach_source(&fixture.old).unwrap();
    writer
        .store()
        .append_spool(&batch, &capture.prefix_hash())
        .unwrap();
    writer.store().set_retired(&fixture.old, true).unwrap();
    drop(writer);
    fixture.bind();
    let mut writer = fixture.harness.writer();
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
    super::super::restart_end::refresh(
        &mut writer,
        &mut deriver,
        fixture.bindings.as_ref(),
        ShadowProvider::Codex,
    )
    .await
    .unwrap();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Codex, fixture.bindings.clone());
    let mut owed = VecDeque::new();
    sources
        .resume_at(&mut writer, &mut deriver, &mut owed, SystemTime::now())
        .unwrap();
    assert!(deriver.sealed("end-body", UnitKind::Body));
    assert!(owed.iter().any(|item| matches!(item, Derived::Piece(piece)
        if piece.payload == "stored before cutoff")));
    drop(guards);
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

#[tokio::test(start_paused = true)]
async fn pending_seal_reuses_verified_source_until_successor_returns() {
    let _contexts = contexts();
    let f = Fixture::new();
    f.bind();
    let (mut sources, mut writer, ..) = f.engine(false, SystemTime::now());
    use crate::services::tui_o::store::fault::{self, Step};
    let mut foreign = f.end();
    let mut seal = f.seal(2);
    foreign.host = "another-host".into();
    foreign.context.host = Some(foreign.host.clone());
    seal.context.host = Some(foreign.host.clone());
    f.publish(&foreign, Some(&seal));
    let watch = crate::services::codex::source_io::Watch::start(&f.old_path);
    for _ in 0..2 {
        sources.follow(&mut writer).unwrap();
        assert_eq!(successor(&f.harness, &f.old).proof, None);
        assert_eq!(watch.stats().read_bytes, 0);
    }
    f.publish(&f.end(), Some(&f.seal(2)));
    let dir = f.harness._runtime.path().join(codex_end::DIR_NAME);
    let fail = || fault::plant(&dir, Step::ReplaceDirSync, std::io::ErrorKind::Other, None);
    let sync = fail();
    sources.follow(&mut writer).unwrap();
    assert_eq!(successor(&f.harness, &f.old).proof, None);
    assert_eq!(watch.stats().read_bytes, 0);
    drop(sync);
    let saved = f.new_path.with_extension("saved");
    std::fs::rename(&f.new_path, &saved).unwrap();
    sources.follow(&mut writer).unwrap();
    let bytes = watch.stats().read_bytes;
    assert!(bytes >= std::fs::metadata(&f.old_path).unwrap().len());
    let _sync = fail();
    sources.follow(&mut writer).unwrap();
    assert_eq!(successor(&f.harness, &f.old).proof, None);
    assert_eq!(watch.stats().read_bytes, bytes);
    std::fs::rename(saved, &f.new_path).unwrap();
    sources.follow(&mut writer).unwrap();
    assert_eq!(successor(&f.harness, &f.old).proof, Some(2));
}
