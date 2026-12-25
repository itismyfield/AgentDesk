use super::*;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::binding_context::{
    CapturedContext, ObservedHookProcess, PreparedIncarnation,
};
use crate::test_support::wait::{WAIT_CAP, join_within, recv_within};
use serde_json::json;
use std::os::unix::fs::MetadataExt;

struct Fixture {
    _env: [crate::config::TestEnvVarGuard; 2],
    _root: tempfile::TempDir,
    context: BindingContext,
    source: binding_events::SourceId,
    offset: u64,
    _lock: std::sync::MutexGuard<'static, ()>,
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Fixture {
    fn new(resume: bool, intent: bool) -> Self {
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let lock = super::super::super::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (root, env) = binding_context::tests::fixture_after_shared_test_env_lock();
        reset_state_for_tests();
        binding_events::set_test_root(Some(root.path()));
        let id = uuid::Uuid::new_v4().to_string();
        let path = root
            .path()
            .join(format!("sessions/rollout-2026-11-13T10-00-00-{id}.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let header = json!({"type":"session_meta","payload":{
            "id":id,"source":"cli","cwd":root.path(),"originator":"codex_cli_rs"}});
        std::fs::write(&path, format!("{header}\n")).unwrap();
        let path = path.canonicalize().unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let offset = metadata.len();
        let source = binding_events::SourceId {
            session_id: id.clone(),
            path: path.clone(),
            dev: metadata.dev(),
            ino: metadata.ino(),
        };
        let context: BindingContext = serde_json::from_value(json!({
            "schema":1,"provider":"codex","created_at":chrono::Utc::now(),
            "execution_nonce":uuid::Uuid::new_v4().simple().to_string(),
            "tmux_session":"herdr-resume-hook","channel_id":812812,
            "owner_runtime_root":session_host::current_tmux_owner_marker(),
            "host":null,"expected_native_session_id":resume.then_some(id),
            "launch_mode":if resume {"resume"} else {"fresh"},
            "provider_root":root.path().join("sessions"),
            "resume_start":intent.then(|| json!({"operation":uuid::Uuid::new_v4().to_string(),
                "path":path,"dev":metadata.dev(),"ino":metadata.ino(),"offset":offset}))
        }))
        .unwrap();
        PreparedIncarnation::create(context.clone()).unwrap();
        std::fs::write(
            session_host::session_temp_path(&context.tmux_session, "spawn_nonce"),
            &context.execution_nonce,
        )
        .unwrap();
        let fixture = Self {
            _env: env,
            _root: root,
            context,
            source,
            offset,
            _lock: lock,
            _env_lock: env_lock,
        };
        fixture.restore_registry();
        fixture
    }

    fn restore_registry(&self) {
        reset_state_for_tests();
        install_herdr_execution(&self.context.tmux_session, &self.context.execution_nonce);
        register_codex_herdr_placeholder(&self.context.tmux_session, 812812);
    }

    fn hook(&self, source: &binding_events::SourceId) -> IngressOutcome {
        self.hook_reason(
            source,
            if self.context.launch_mode == "resume" {
                "resume"
            } else {
                "startup"
            },
        )
    }

    fn hook_reason(&self, source: &binding_events::SourceId, reason: &str) -> IngressOutcome {
        self.hook_event(source, "session_start", Some(reason))
    }

    fn hook_event(
        &self,
        source: &binding_events::SourceId,
        event: &str,
        reason: Option<&str>,
    ) -> IngressOutcome {
        // The seed's later process reads the immutable incarnation rather than the launch caller.
        let context =
            binding_context::execution_context("codex", &self.context.execution_nonce).unwrap();
        let envelope = HookBindingEnvelope {
            context: CapturedContext::Captured(context.into()),
            observed: ObservedHookProcess::default(),
        };
        let hook = HookSignal {
            event: event.into(),
            source: reason.map(str::to_owned),
            transcript_path: Some(source.path.display().to_string()),
            received_at: chrono::Utc::now(),
            published_at: None,
        };
        observe_codex_herdr_hook(&source.session_id, &hook, Some(&envelope)).unwrap()
    }

    fn binding(&self) -> TuiRuntimeBinding {
        super::super::super::runtime_binding_for_tmux_session(&self.context.tmux_session).unwrap()
    }

    fn marker(&self) -> Option<crate::services::codex_tui::session::CodexTuiRolloutMarker> {
        session::read_codex_tui_rollout_marker(&self.context.tmux_session)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        release_herdr_execution(&self.context.tmux_session, &self.context.execution_nonce);
        binding_events::set_test_root(None);
        reset_state_for_tests();
    }
}

#[test]
fn first_resumed_herdr_startup_hook_cannot_publish_the_resume_source() {
    let fixture = Fixture::new(true, true);
    assert_eq!(
        fixture.hook_event(&fixture.source, "session_start", Some("startup")),
        IngressOutcome::NotApplicable(NotApplicableReason::CodexSourceRejected)
    );
    assert!(
        fixture.marker().is_none(),
        "refusal writes no rollout marker"
    );
    let unpublished = fixture.binding();
    assert!(unpublished.output_path.is_empty());
    assert!(unpublished.session_id.is_none());
    assert_eq!(unpublished.last_offset, 0);
    assert!(
        binding_events::binding_events_since(812812, 0)
            .unwrap()
            .is_empty(),
        "the rejected hook cannot become the first Source event"
    );

    assert_eq!(
        fixture.hook(&fixture.source),
        IngressOutcome::Durable(DurableKind::Adopted)
    );
    let events = binding_events::binding_events_since(812812, 0).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].cause, binding_events::BindingCause::Resume);
    assert_eq!(
        events[0].execution_nonce.as_deref(),
        Some(fixture.context.execution_nonce.as_str())
    );
    assert!(
        matches!(&events[0].new, binding_events::BindingTarget::Source(source) if source == &fixture.source)
    );
    assert_eq!(
        fixture.marker().unwrap().rollout_start_offset,
        Some(fixture.offset)
    );
    assert_eq!(fixture.binding().last_offset, fixture.offset);
    assert_eq!(fixture.binding().relay_last_offset, Some(fixture.offset));
}

#[test]
fn a_first_turn_binds_its_late_rollout_without_another_hook() {
    use binding_events::BindingTarget;

    let fixture = Fixture::new(false, false);
    let events = || binding_events::binding_events_since(812812, 0).unwrap();
    let unwritten = fixture.source.path.with_extension("unwritten");
    std::fs::rename(&fixture.source.path, &unwritten).unwrap();
    assert_eq!(
        fixture.hook(&fixture.source),
        IngressOutcome::Durable(DurableKind::Pending)
    );
    resolve_pending_codex_sources();
    assert_eq!(events().len(), 1, "an unwritten rollout stays pending");

    std::fs::rename(&unwritten, &fixture.source.path).unwrap();
    resolve_pending_codex_sources();
    resolve_pending_codex_sources();
    let bound = events();
    assert_eq!(bound.len(), 2);
    assert!(
        matches!(&bound[1].new, BindingTarget::Resolved { pending_seq: 1, source }
        if *source == fixture.source)
    );
    assert_eq!(bound[1].cause, binding_events::BindingCause::Startup);
    assert_eq!(
        fixture.binding().output_path,
        fixture.source.path.display().to_string()
    );
}

#[test]
fn replaced_execution_cannot_publish_a_late_rollout() {
    let fixture = Fixture::new(false, false);
    let unwritten = fixture.source.path.with_extension("unwritten");
    std::fs::rename(&fixture.source.path, &unwritten).unwrap();
    assert_eq!(
        fixture.hook(&fixture.source),
        IngressOutcome::Durable(DurableKind::Pending)
    );
    let pending = binding_events::binding_events_since(812812, 0).unwrap();
    let logical = &fixture.context.tmux_session;
    install_herdr_execution(logical, "later-nonce");
    std::fs::rename(unwritten, &fixture.source.path).unwrap();
    resolve_pending_codex_sources();
    release_herdr_execution(logical, "later-nonce");
    assert_eq!(
        binding_events::binding_events_since(812812, 0).unwrap(),
        pending
    );
    assert!(fixture.marker().is_none());
    assert!(fixture.binding().output_path.is_empty());
}

/// Another test thread holding STATE or REVISIONS is not marker IO under this thread's binding
/// publication; marker IO inside this thread's publication is rejected.
#[test]
fn marker_io_guard_rejects_only_this_threads_binding_publication() {
    use crate::services::cluster::stream_relay::source_read_proof::tests::hold_revisions_for_tests;
    let _dedupe_lock = super::super::super::TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _state = super::super::super::STATE
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _revisions = hold_revisions_for_tests();
        held_tx.send(()).unwrap();
        recv_within(&release_rx, WAIT_CAP);
    });
    recv_within(&held_rx, WAIT_CAP);
    crate::services::tui_prompt_dedupe::assert_marker_publication_unlocked_for_tests();
    release_tx.send(()).unwrap();
    join_within(holder, WAIT_CAP);

    // Catching inside the publication keeps the unwind from poisoning STATE for other tests.
    let panic = super::super::with_runtime_binding_authority("marker-guard-same-thread", |_| {
        std::panic::catch_unwind(
            crate::services::tui_prompt_dedupe::assert_marker_publication_unlocked_for_tests,
        )
    })
    .expect_err("marker IO inside this thread's binding publication must be rejected");
    let message = panic
        .downcast_ref::<&str>()
        .map(|message| message.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned());
    assert_eq!(
        message.as_deref(),
        Some("binding cache mutex must not cover marker IO")
    );
}
