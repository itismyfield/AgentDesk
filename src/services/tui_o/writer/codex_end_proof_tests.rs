use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::Utc;
use sha2::{Digest, Sha256};

use super::{codex_line, successor};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::codex_end::{
    self, Appended, CodexEnd, ContextSnapshot, EndBasis, SuccessorSeal,
};
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvent};
use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::test_support::transition::hop_at;
use crate::services::tui_o::writer::test_support::{FakeBindings, Harness, Writer};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, PreparedIncarnation, stable_host_identity,
};

const CHANNEL: u64 = 960_125_807;

type ReaderEngine = (
    Sources<FakeBindings>,
    Writer,
    UnitDeriver,
    VecDeque<Derived>,
);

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
        source_policy: Some("shadow".into()),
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
    new: SourceId,
    new_context: BindingContext,
    bindings: Arc<FakeBindings>,
}

impl Fixture {
    fn new() -> Self {
        let mut initial = None;
        let harness = Harness::build_channel(CHANNEL, |root| {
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
        let old_context = launched(root);
        let new_context = launched(root);
        let (_, new) = native(root, "new", &answer("new", "new first"));
        let bindings = Arc::new(FakeBindings::new());
        bindings.commit(codex_hop(1, None, &old, &old_context));
        harness.gate.acquired();
        Self {
            harness,
            old_path,
            old,
            old_context,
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

    fn engine(&self, at: SystemTime) -> ReaderEngine {
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Codex, self.bindings.clone());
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
    event.channel_id = CHANNEL;
    event.provider = ShadowProvider::Codex;
    event.execution_nonce = context.execution_nonce.clone();
    event
}

#[tokio::test(start_paused = true)]
async fn codex_sealed_direct_successor_proves_a_startup_hop_without_a_provider_clear() {
    let _contexts = contexts();
    for basis in [EndBasis::ExplicitClear, EndBasis::DirectReplacement] {
        let fixture = Fixture::new();
        fixture.bind();
        let mut end = fixture.end();
        end.basis = basis;
        fixture.publish(&end, Some(&fixture.seal(2)));
        let (_sources, _writer, ..) = fixture.engine(SystemTime::now());
        assert_eq!(
            successor(&fixture.harness, &fixture.old).proof,
            Some(2),
            "a Startup hop has no provider proof; its exact durable End and Seal supply it"
        );
    }
}
