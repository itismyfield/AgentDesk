//! Terminal observations keep their exact Pending sequence through O projection.

use super::*;
use crate::config::TestEnvVarGuard;
use crate::services::tmux_common as tc;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{BindingContext, PreparedIncarnation},
};
use p5::codex::{Claim, ClaimEvidence, Decision, Fold};
use std::fs;
use std::path::Path;

const CHANNEL: u64 = 706_101;
const ID: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";

pub(crate) struct Fixture {
    context: BindingContext,
    pub(crate) source: SourceId,
    _root: tempfile::TempDir,
    _env: [TestEnvVarGuard; 2],
    _dedupe: std::sync::MutexGuard<'static, ()>,
    _shared: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let shared = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (root, env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        dedupe::reset_state_for_tests();
        p5::set_test_root(Some(root.path()));
        let sessions = root.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: format!("terminal-{}", uuid::Uuid::new_v4().simple()),
            channel_id: Some(CHANNEL),
            owner_runtime_root: tc::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some(ID.into()),
            launch_mode: "resume".into(),
            provider_root: Some(sessions.canonicalize().unwrap()),
            first_prompt_digest: None,
            source_policy: Some("verified".into()),
            resume_start: None,
        };
        let path = context
            .provider_root
            .as_ref()
            .unwrap()
            .join("rollout.jsonl");
        fs::write(&path, b"native source\n").unwrap();
        let source = source_id_for(ID, &path).unwrap();
        Self::install(&context);
        dedupe::register_tmux_channel(&context.tmux_session, CHANNEL);
        Self {
            context,
            source,
            _root: root,
            _env: env,
            _dedupe: lock,
            _shared: shared,
        }
    }

    fn install(context: &BindingContext) {
        PreparedIncarnation::create(context.clone()).unwrap();
        let marker = tc::session_temp_path(&context.tmux_session, "spawn_nonce");
        fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        fs::write(marker, &context.execution_nonce).unwrap();
    }

    fn native(&self, event: &str, source: Option<&str>) -> Claim {
        Claim {
            session_id: ID.into(),
            path: Some(self.source.path.clone()),
            evidence: ClaimEvidence::NativeHook {
                event: event.into(),
                source: source.map(str::to_owned),
                first_prompt_digest: None,
            },
        }
    }

    fn commit(&self, claim: &Claim, decision: Decision) -> Fold {
        tc::with_tmux_source_authority(&self.context.tmux_session, |_| {
            p5::codex::commit_claim(&self.context, claim, decision, || Ok(())).unwrap()
        })
    }

    fn pending(&self) -> (u64, u64) {
        self.commit(
            &self.native("session_start", Some("resume")),
            Decision::Pending,
        );
        let fold = self.commit(&self.native("user_prompt_submit", None), Decision::Pending);
        assert_eq!(fold.pending.len(), 2);
        assert!(fold.verified.is_none());
        (fold.pending[0].seq, fold.pending[1].seq)
    }

    pub(crate) fn settle(&self) -> (u64, u64) {
        let (anchor, ups) = self.pending();
        self.commit(
            &self.native("user_prompt_submit", None),
            Decision::Rejected("superseded_by_executed_resume".into()),
        );
        let claim = Claim {
            session_id: ID.into(),
            path: Some(self.source.path.clone()),
            evidence: ClaimEvidence::ExplicitResume {
                executed_session_id: ID.into(),
            },
        };
        let fold = tc::with_tmux_source_authority(&self.context.tmux_session, |_| {
            p5::codex::commit_executed_resume_published(
                &self.context,
                &claim,
                self.source.clone(),
                || Ok(()),
                |_| Ok(()),
            )
            .unwrap()
        });
        assert!(fold.pending.is_empty() && !fold.conflicted);
        assert_eq!(fold.verified.unwrap().ownership.pending_seq, Some(anchor));
        (anchor, ups)
    }

    pub(crate) fn events(&self) -> Vec<BindingEvent> {
        ChannelBindingLog::new(CHANNEL, ShadowProvider::Codex)
            .binding_events_since(CHANNEL, 0)
            .unwrap()
    }
    fn remove_marker(&self) {
        fs::remove_file(tc::session_temp_path(
            &self.context.tmux_session,
            "spawn_nonce",
        ))
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        p5::forget_channel_for_tests(CHANNEL);
        p5::set_test_root(None);
        dedupe::reset_state_for_tests();
    }
}

fn assert_terminal_events(events: &[BindingEvent], anchor: u64, ups: u64) {
    assert_eq!(events.len(), 4);
    assert!(
        matches!(events[2].record, BindingRecord::Rejected { closes: Some(seq), .. } if seq == ups)
    );
    assert!(
        matches!(events[3].record, BindingRecord::Rejected { closes: Some(seq), .. } if seq == anchor)
    );
}

#[test]
fn p5_rejected_projects_exact_typed_terminal_without_current_nonce() {
    let h = Fixture::new();
    let (anchor, ups) = h.settle();
    let current = h.events();
    assert!(
        matches!(current[2].record, BindingRecord::Rejected { closes: Some(seq), .. } if seq == ups)
    );
    assert!(
        matches!(current[3].record, BindingRecord::Resolved { resolves_seq, .. } if resolves_seq == anchor)
    );
    h.remove_marker();
    assert_terminal_events(&h.events(), anchor, ups);
}
