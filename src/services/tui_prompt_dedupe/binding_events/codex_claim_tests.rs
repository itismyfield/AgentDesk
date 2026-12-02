#![cfg(unix)]

use super::*;
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
use codex::{Claim, ClaimEvidence, Decision, Fold};

const PARENT: &str = "019e660d-4859-7522-9cee-8ba7c4e7c743";
const OTHER: &str = "019e660d-4859-7522-9cee-8ba7c4e7c744";

struct Fixture {
    root: tempfile::TempDir,
    context: BindingContext,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        set_test_root(Some(root.path()));
        let sessions = root.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let context = BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: Utc::now(),
            execution_nonce: "a".repeat(32),
            tmux_session: format!("claim-fixture-{}", uuid::Uuid::new_v4()),
            channel_id: Some(584_503),
            owner_runtime_root: root.path().display().to_string(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some(sessions),
            first_prompt_digest: Some(format!("sha256:{}", "a".repeat(64))),
            source_policy: Some("verified".into()),
            resume_start: None,
        };
        Self { root, context }
    }

    fn source(&self, session: &str) -> SourceId {
        let path = self
            .context
            .provider_root
            .as_ref()
            .unwrap()
            .join(format!("rollout-{session}.jsonl"));
        fs::write(&path, format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session}\",\"source\":\"cli\"}}}}\n")).unwrap();
        source_id(
            Some(session),
            path.to_str().unwrap(),
            file_identity(&fs::metadata(&path).unwrap()),
        )
    }

    fn claim(&self, source: &SourceId) -> Claim {
        Claim {
            session_id: source.session_id.clone(),
            path: Some(source.path.clone()),
            evidence: ClaimEvidence::NativeHook {
                event: "session_start".into(),
                source: Some("startup".into()),
                first_prompt_digest: None,
            },
        }
    }

    fn commit(&self, claim: &Claim, decision: Decision) -> Fold {
        crate::services::tmux_common::with_tmux_source_authority(&self.context.tmux_session, |_| {
            codex::commit_claim(&self.context, claim, decision, || Ok(())).unwrap()
        })
    }

    fn path(&self) -> PathBuf {
        self.root.path().join(BINDING_EVENTS_DIR).join("584503.log")
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.path()).unwrap_or_default()
    }

    fn generic(&self, source: &SourceId, nonce: &str, old: Option<SourceId>, cause: BindingCause) {
        commit_with(584_503, |writer| {
            Planned::Append(
                BindingEvent {
                    seq: writer.last_seq + 1,
                    channel_id: 584_503,
                    provider: "codex".into(),
                    tmux_session: self.context.tmux_session.clone(),
                    execution_nonce: Some(nonce.into()),
                    old,
                    new: BindingTarget::Source(source.clone()),
                    cause,
                    parent_hint: None,
                    evidence: BindingEvidence {
                        hook_event: None,
                        received_at: Utc::now(),
                    },
                    committed_at: Utc::now(),
                },
                false,
                None,
            )
        })
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        APPEND_FAULT.with(|fault| fault.set(None));
        forget_channel_for_tests(584_503);
        set_test_root(None);
    }
}

#[test]
fn pending_survives_restart_and_child_rejection_unblocks_the_parent() {
    for child_first in [false, true] {
        let fixture = Fixture::new();
        let parent = fixture.source(PARENT);
        let child = fixture.source(OTHER);
        let parent_claim = fixture.claim(&parent);
        let child_claim = fixture.claim(&child);
        let claims = if child_first {
            [&child_claim, &parent_claim]
        } else {
            [&parent_claim, &child_claim]
        };
        for claim in claims {
            fixture.commit(claim, Decision::Pending);
        }
        let original = fixture.bytes();
        fixture.commit(&parent_claim, Decision::Pending);
        assert_eq!(fixture.bytes(), original);
        forget_channel_for_tests(584_503);
        let conflict = codex::read_ownership(&fixture.context).unwrap();
        assert!(conflict.conflicted);
        assert_eq!(conflict.pending.len(), 2);
        let held = fixture.commit(&parent_claim, Decision::Verified(parent.clone()));
        assert!(held.verified.is_none());
        let remaining = fixture.commit(&child_claim, Decision::Rejected("subagent".into()));
        assert!(!remaining.conflicted);
        assert_eq!(remaining.pending.len(), 1);
        assert_eq!(remaining.pending[0].claim, parent_claim);
        let resolved = fixture.commit(&parent_claim, Decision::Verified(parent.clone()));
        assert!(resolved.pending.is_empty());
        assert_eq!(resolved.verified.unwrap().source, parent);
    }
}

#[test]
fn failed_durable_append_never_publishes_proof_or_watch_notification() {
    let fixture = Fixture::new();
    let source = fixture.source(PARENT);
    let claim = fixture.claim(&source);
    let mut watch = subscribe_binding_events(584_503).unwrap();
    watch.borrow_and_update();
    for fault in ["write", "sync"] {
        APPEND_FAULT.with(|slot| slot.set(Some(fault)));
        let result = codex::commit_claim(
            &fixture.context,
            &claim,
            Decision::Verified(source.clone()),
            || Ok(()),
        );
        APPEND_FAULT.with(|slot| slot.set(None));
        assert!(result.is_err(), "{fault} must fail");
        assert!(fixture.bytes().is_empty());
        assert!(!watch.has_changed().unwrap());
        assert!(
            codex::read_ownership(&fixture.context)
                .unwrap()
                .verified
                .is_none()
        );
    }
    assert!(
        fixture
            .commit(&claim, Decision::Verified(source))
            .verified
            .is_some()
    );
    assert!(watch.has_changed().unwrap());
}
