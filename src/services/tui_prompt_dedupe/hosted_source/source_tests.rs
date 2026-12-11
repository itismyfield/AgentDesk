use std::path::PathBuf;
use std::sync::MutexGuard;

use super::*;
use crate::config::TestEnvVarGuard;
use crate::services::tui_prompt_dedupe as dedupe;
use dedupe::binding_events::{CauseSource, Proposal};

pub const CHANNEL: u64 = 7_186_401;
pub const LOGICAL: &str = "AgentDesk-claude-source-carrier";
pub const N1: &str = "0123456789abcdef0123456789abcdef";
pub const N2: &str = "1123456789abcdef0123456789abcdef";

pub struct BindingRoot(Option<PathBuf>);

impl BindingRoot {
    pub fn at(root: &Path) -> Self {
        let previous = binding_events::test_root();
        binding_events::set_test_root(Some(root));
        Self(previous)
    }
}

impl Drop for BindingRoot {
    fn drop(&mut self) {
        binding_events::set_test_root(self.0.as_deref());
    }
}

pub struct Fixture {
    _state: MutexGuard<'static, ()>,
    _env: TestEnvVarGuard,
    pub root: tempfile::TempDir,
    previous: Option<PathBuf>,
}

impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}

impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let state = dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        dedupe::reset_state_for_tests();
        let previous = binding_events::test_root();
        binding_events::set_test_root(Some(root.path()));
        dedupe::register_tmux_channel(LOGICAL, CHANNEL);
        Self {
            _state: state,
            _env: env,
            root,
            previous,
        }
    }

    pub fn source(&self, nonce: &str, session: &str) -> SourceId {
        let path = self.root.path().join(format!("{session}.jsonl"));
        std::fs::write(
            &path,
            format!("{{\"type\":\"user\",\"sessionId\":\"{session}\"}}\n"),
        )
        .unwrap();
        let source = source_id_for(session, &path).unwrap();
        let marker = crate::services::tmux_common::session_temp_path(LOGICAL, "spawn_nonce");
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(marker, nonce).unwrap();
        let proposal = Proposal {
            channel_id: CHANNEL,
            provider: "claude",
            tmux_session: LOGICAL,
            session_id: Some(session),
            path: path.to_str().unwrap(),
            replaced: None,
            cause: CauseSource::Observed,
            hook: None,
        };
        binding_events::record_verified(&proposal, &source).unwrap();
        source
    }

    fn context(&self, nonce: &str, session: &str) -> binding_context::BindingContext {
        let context = binding_context::BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: nonce.into(),
            tmux_session: LOGICAL.into(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some(session.into()),
            launch_mode: "resume".into(),
            provider_root: Some(self.root.path().into()),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        binding_context::PreparedIncarnation::create(context.clone()).unwrap();
        context
    }

    fn recorded_execution_source(&self, nonce: &str, source: &SourceId) {
        use std::io::Write;
        let now = chrono::Utc::now();
        let seq = binding_events::records_strict(CHANNEL)
            .unwrap()
            .unwrap()
            .len() as u64
            + 1;
        let event = binding_events::BindingEvent {
            seq,
            channel_id: CHANNEL,
            provider: "claude".into(),
            tmux_session: LOGICAL.into(),
            execution_nonce: Some(nonce.into()),
            old: None,
            new: BindingTarget::Source(source.clone()),
            cause: binding_events::BindingCause::Resume,
            parent_hint: None,
            evidence: binding_events::BindingEvidence {
                hook_event: Some("session_start".into()),
                received_at: now,
            },
            committed_at: now,
        };
        let path = self
            .root
            .path()
            .join(binding_events::BINDING_EVENTS_DIR)
            .join(format!("{CHANNEL}.log"));
        let mut log = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        writeln!(log, "{}", serde_json::to_string(&event).unwrap()).unwrap();
        log.sync_all().unwrap();
        std::fs::write(
            crate::services::tmux_common::session_temp_path(LOGICAL, "spawn_nonce"),
            nonce,
        )
        .unwrap();
        assert_eq!(
            binding_events::records_strict(CHANNEL)
                .unwrap()
                .unwrap()
                .last()
                .unwrap()
                .execution_nonce
                .as_deref(),
            Some(nonce)
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        binding_events::set_test_root(self.previous.as_deref());
        dedupe::reset_state_for_tests();
    }
}

#[test]
fn a_source_reused_by_two_executions_does_not_choose_the_latest_nonce() {
    let fx = Fixture::new();
    let source = fx.source(N1, "native-one");
    let original = capture("claude", LOGICAL, CHANNEL, &source.path, None).unwrap();
    fx.recorded_execution_source(N2, &source);
    assert!(capture("claude", LOGICAL, CHANNEL, &source.path, None).is_none());
    assert_eq!(
        restore(
            "claude",
            LOGICAL,
            CHANNEL,
            &(source.path.display().to_string(), 0),
            ("native-one", N1),
        ),
        Some(original.clone())
    );
    assert!(
        restore(
            "claude",
            LOGICAL,
            CHANNEL,
            &(source.path.display().to_string(), 0),
            ("native-one", "unrecorded-execution"),
        )
        .is_none()
    );
    assert_eq!(original.execution_nonce, N1);
}

#[test]
fn a_parked_observation_retains_its_source_until_the_handoff_drains() {
    let fx = Fixture::new();
    let source = fx.source(N1, "native-one");
    let payload =
        serde_json::json!({"session_id": source.session_id, "transcript_path": source.path});
    let reservation = dedupe::reserve_discord_handoff("claude", LOGICAL, "discord origin");
    let mut observed = dedupe::subscribe_observed_prompts();
    let answer = observe_hook_at(
        "claude",
        LOGICAL,
        "parked input",
        (None, None),
        chrono::Utc::now(),
        &payload,
        None,
    );
    assert_eq!(answer, dedupe::PromptObservation::ParkedForHandoff);
    assert!(observed.try_recv().is_err());
    fx.source(N2, "native-two");
    drop(reservation);
    let prompt = observed
        .try_recv()
        .expect("the real handoff drained its parked input");
    let pin = prompt.hosted_source.unwrap();
    assert_eq!(pin.execution_nonce, N1);
    assert_eq!(pin.source, source);
}
