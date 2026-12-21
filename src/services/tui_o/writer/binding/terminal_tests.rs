//! Terminal observations keep their exact Pending sequence through O projection.

use super::*;
use crate::config::TestEnvVarGuard;
use crate::services::session_host;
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
const OTHER: &str = "019e660d-4859-7522-9cee-8ba7c4e7c744";

pub(crate) struct Fixture {
    pub(crate) context: BindingContext,
    pub(crate) source: SourceId,
    root: tempfile::TempDir,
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
            owner_runtime_root: session_host::current_tmux_owner_marker(),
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
            root,
            _env: env,
            _dedupe: lock,
            _shared: shared,
        }
    }

    fn install(context: &BindingContext) {
        PreparedIncarnation::create(context.clone()).unwrap();
        let marker = session_host::session_temp_path(&context.tmux_session, "spawn_nonce");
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
        session_host::with_tmux_source_authority(&self.context.tmux_session, |_| {
            p5::codex::commit_claim(&self.context, claim, decision, || Ok(())).unwrap()
        })
    }

    pub(crate) fn pending(&self) -> (u64, u64) {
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
        let fold = session_host::with_tmux_source_authority(&self.context.tmux_session, |_| {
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

    fn log_path(&self) -> PathBuf {
        self.root
            .path()
            .join(p5::BINDING_EVENTS_DIR)
            .join(format!("{CHANNEL}.log"))
    }

    fn next_incarnation(&self) -> SourceId {
        let context = BindingContext {
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            ..self.context.clone()
        };
        Self::install(&context);
        let path = context.provider_root.as_ref().unwrap().join("next.jsonl");
        fs::write(&path, b"next native source\n").unwrap();
        let source = source_id_for(OTHER, &path).unwrap();
        let claim = Claim {
            session_id: OTHER.into(),
            path: Some(source.path.clone()),
            evidence: ClaimEvidence::NativeHook {
                event: "session_start".into(),
                source: Some("startup".into()),
                first_prompt_digest: None,
            },
        };
        let fold = session_host::with_tmux_source_authority(&context.tmux_session, |_| {
            p5::codex::commit_claim(&context, &claim, Decision::Verified(source.clone()), || {
                Ok(())
            })
            .unwrap()
        });
        assert_eq!(fold.verified.unwrap().source, source);
        source
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        p5::forget_channel_for_tests(CHANNEL);
        p5::set_test_root(None);
        dedupe::reset_state_for_tests();
    }
}

#[test]
fn codex_rollout_accepts_the_verified_resume_origin() {
    let f = Fixture::new();
    let (anchor, _) = f.settle();
    ChannelBindingLog::new(CHANNEL, ShadowProvider::Codex)
        .verify_native_origin(
            CHANNEL,
            (
                anchor,
                &f.context.tmux_session,
                &f.context.execution_nonce,
                &f.source,
            ),
        )
        .unwrap();
}

#[test]
fn codex_native_index_reuse_does_not_bypass_current_launch_authority() {
    let f = Fixture::new();
    let (anchor, _) = f.settle();
    let bindings = ChannelBindingLog::new(CHANNEL, ShadowProvider::Codex);
    let origin = (
        anchor,
        f.context.tmux_session.as_str(),
        f.context.execution_nonce.as_str(),
        &f.source,
    );
    bindings.verify_native_origin(CHANNEL, origin).unwrap();
    let first = bindings.native_bindings(CHANNEL).unwrap();
    let second = bindings.native_bindings(CHANNEL).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(bindings.native_bindings(CHANNEL + 1).is_err());
    assert!(
        ChannelBindingLog::new(CHANNEL, ShadowProvider::Claude)
            .native_bindings(CHANNEL)
            .is_err()
    );

    let before = fs::read(f.log_path()).unwrap();
    Fixture::install(&BindingContext {
        execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
        launch_mode: "fresh".into(),
        expected_native_session_id: None,
        ..f.context.clone()
    });
    assert_eq!(fs::read(f.log_path()).unwrap(), before);
    assert!(bindings.verify_native_origin(CHANNEL, origin).is_err());
}

#[test]
fn native_index_keeps_the_first_original_for_each_execution_and_first_resolution() {
    let source = SourceId {
        session_id: "original".into(),
        path: "source.jsonl".into(),
        dev: 7,
        ino: 9,
    };
    let unrelated = SourceId {
        ino: 99,
        ..source.clone()
    };
    let refreshed = SourceId {
        dev: 12,
        ..source.clone()
    };
    let event = |seq, channel_id, nonce: &str, record| BindingEvent {
        seq,
        channel_id,
        provider: ShadowProvider::Claude,
        tmux_session: "owner".into(),
        execution_nonce: nonce.into(),
        record,
        committed_at: Utc::now(),
    };
    let bound = |new, cause| BindingRecord::Bound {
        old: None,
        new,
        cause,
        parent_hint: None,
        evidence: BindingEvidence {
            hook_event: "user_prompt_submit".into(),
            received_at: Utc::now(),
            reclaims: false,
        },
    };
    let resolved = |source| BindingRecord::Resolved {
        resolves_seq: 1,
        source,
    };
    let rows = vec![
        event(
            1,
            CHANNEL,
            "first",
            bound(
                BindingTarget::Pending {
                    payload_session_id: "pending".into(),
                    payload_transcript_path: "source.jsonl".into(),
                },
                BindingCause::Startup,
            ),
        ),
        event(
            2,
            CHANNEL,
            "second",
            bound(BindingTarget::Source(source.clone()), BindingCause::Resume),
        ),
        event(3, CHANNEL + 1, "first", resolved(unrelated.clone())),
        event(4, CHANNEL, "first", resolved(source.clone())),
        event(
            5,
            CHANNEL,
            "second",
            bound(
                BindingTarget::Source(refreshed.clone()),
                BindingCause::SameSessionVerified,
            ),
        ),
    ];
    let index = NativeBindings::new(CHANNEL, rows, None);
    let target = |nonce| serde_json::json!({ "owner": "owner", "execution_nonce": nonce });
    assert_eq!(index.for_source(&source, None).unwrap().seq, 1);
    assert_eq!(
        index
            .for_source(&source, Some(&target("first")))
            .unwrap()
            .seq,
        1
    );
    assert_eq!(
        index
            .for_source(&source, Some(&target("second")))
            .unwrap()
            .seq,
        2
    );
    assert!(index.for_source(&source, Some(&target("other"))).is_none());
    assert!(index.for_source(&unrelated, None).is_none());
    assert_eq!(index.first_resolution(1), Some(&unrelated));
    assert_eq!(index.latest_bound().map(|event| event.seq), Some(5));
    assert_eq!(index.refreshed_after("owner", &source, 2), Some(&refreshed));
    assert_eq!(index.refreshed_after("owner", &source, 5), None);
}
