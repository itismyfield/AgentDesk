use crate::domain::campaign::review_gate::*;
use crate::domain::campaign::{
    evidence_gate::{GateReason, StageAssessment, Verdict},
    model::{ActionState, AttemptBinding, Role, Stage},
    profile::{ReviewExtent, ReviewRange, TestOutcome},
    verification_run::VerificationCollection,
};
use crate::services::campaign_execution::{
    control::test_support as domain,
    evidence_gate::tests::{OUTPUT, actions, collected, registered, seal},
};
use std::collections::BTreeSet;

fn actor(attempt: &str, session: &str, native: &str) -> ActorIdentity {
    let mut identity = domain::binding(&domain::running()).session;
    identity.session = session.into();
    ActorIdentity {
        attempt_id: attempt.into(),
        session: identity,
        native_conversation: native.into(),
    }
}

fn implementer() -> ActorIdentity {
    actor("attempt", "worker", "native-work")
}

fn record(id: &str, extent: ReviewExtent, base: &str, head: &str) -> ReviewRecord {
    ReviewRecord {
        evidence_id: id.into(),
        reviewer: actor("review", "reviewer", "native-review"),
        review: ReviewEvidence {
            range: ReviewRange {
                base_sha: base.into(),
                head_sha: head.into(),
                extent,
            },
            verdict: ReviewVerdict::Clean,
            findings: Vec::new(),
            unverified: Vec::new(),
            inherited: Vec::new(),
        },
    }
}

fn full() -> ReviewRecord {
    record("full", ReviewExtent::Full, "base", OUTPUT)
}

fn gate(records: &[ReviewRecord]) -> StageAssessment {
    let sealed = seal(&domain::binding(&domain::running()));
    let accepted = BTreeSet::from(["accepted".to_string()]);
    evaluate_review(&sealed, &implementer(), records, &accepted, &["pg".into()])
}

fn review_binding() -> AttemptBinding {
    let mut binding = domain::binding(&domain::running());
    binding.attempt_id = "review".into();
    binding.role = Role::Review;
    binding.stage = Stage::Review;
    binding
}

#[test]
fn review_evidence_rejects_extra_transport_fields() {
    let review = full().review;
    let mut payload = serde_json::to_value(&review).unwrap();
    assert_eq!(payload.as_object().unwrap().len(), 5);
    assert_eq!(
        serde_json::from_value::<ReviewEvidence>(payload.clone()).unwrap(),
        review
    );
    payload["transport_receipt"] = serde_json::json!("untrusted");
    assert!(serde_json::from_value::<ReviewEvidence>(payload).is_err());
}

#[test]
fn reviewer_independence_compares_native_conversation_and_session_not_names() {
    assert_eq!(gate(&[full()]).verdict, Verdict::Pass);
    let dependent = [
        actor("review", "renamed", "native-work"),
        actor("review", "worker", "fresh-native"),
        actor("attempt", "reviewer", "native-review"),
    ];
    for reviewer in dependent {
        let mut same = full();
        same.reviewer = reviewer;
        let assessment = gate(&[same]);
        assert_eq!(assessment.verdict, Verdict::Reject);
        assert_eq!(
            assessment.reasons,
            vec![
                GateReason::NotIndependent("full".into()),
                GateReason::MissingFullReview
            ]
        );
    }
}

#[test]
fn only_the_adopted_chain_may_resolve_a_finding_an_earlier_review_opened() {
    let finding = |open, resolution: Option<&str>| Finding {
        id: "F1".into(),
        severity: None,
        open,
        resolution: resolution.map(Into::into),
    };
    let mut first = record("full", ReviewExtent::Full, "base", "mid");
    first.review.verdict = ReviewVerdict::Issues;
    first.review.findings.push(finding(true, None));
    let delta = record("delta", ReviewExtent::Delta, "mid", OUTPUT);
    // An independent record outside the chain claims the finding resolved; it has no authority over this seal.
    let mut unrelated = record("unrelated", ReviewExtent::Delta, "elsewhere", "other");
    unrelated
        .review
        .findings
        .push(finding(false, Some("fixed somewhere else")));
    let outside = gate(&[first.clone(), delta.clone(), unrelated]);
    assert_eq!(outside.verdict, Verdict::QualityFail, "{outside:?}");
    assert_eq!(outside.reasons, vec![GateReason::OpenFinding("F1".into())]);
    let mut fix = delta;
    fix.review
        .findings
        .push(finding(false, Some("mid..out removes the race")));
    assert_eq!(gate(&[first, fix]).verdict, Verdict::Pass);
}

#[test]
fn prerequisite_pins_the_sealed_subject_not_just_the_seal_id() {
    let work = domain::binding(&domain::running());
    let sealed = seal(&work);
    let review = review_binding();
    let unbound = registered(&work, 0);
    let prerequisite = StagePrerequisite::bind(&unbound, &sealed, &review, 2, 1).unwrap();
    // Same owner and seal ID but a different output filled the slot later.
    let mut swapped = unbound.clone();
    let mut other = sealed.bound_subject();
    other.output_sha = "output-h2".into();
    swapped.subject.bind(other).unwrap();
    assert_eq!(
        prerequisite.consumes(&review, &swapped),
        Err(PrerequisiteError::OriginMismatch("subject".into()))
    );
    assert_eq!(
        StagePrerequisite::bind(&swapped, &sealed, &review, 2, 1),
        Err(PrerequisiteError::OriginMismatch("subject".into()))
    );
    let mut filled = unbound.clone();
    filled.subject.bind(sealed.bound_subject()).unwrap();
    prerequisite.consumes(&review, &filled).unwrap();
    let mut repinned = sealed.clone();
    repinned.pin_hash = "other-pin".into();
    assert_eq!(
        StagePrerequisite::bind(&unbound, &repinned, &review, 2, 1),
        Err(PrerequisiteError::OriginMismatch("pin".into()))
    );
}

#[test]
fn resume_replaces_collected_interruptions_and_unclassified_preparation_failures() {
    let work = domain::binding(&domain::running());
    let sealed = seal(&work);
    let mut state = domain::running();
    let run = state.run.as_mut().unwrap();
    let mut interrupted = registered(&work, 0);
    interrupted.subject.bind(sealed.bound_subject()).unwrap();
    interrupted.collection = Some(VerificationCollection::Interrupted {
        phase_id: "test".into(),
        evidence: "Immediate; process tree gone".into(),
    });
    run.actions = actions(&interrupted, ActionState::Reconciled);
    assert_eq!(
        resume_disposition(&interrupted, &sealed, run),
        Ok(ResumeDisposition::Replace)
    );
    run.actions = actions(&interrupted, ActionState::Started);
    assert_eq!(
        resume_disposition(&interrupted, &sealed, run),
        Ok(ResumeDisposition::Blocked)
    );
    let mut prepared = interrupted.clone();
    prepared.collection = Some(VerificationCollection::PreparationFailed {
        phase_id: "plan".into(),
        record: crate::services::campaign_execution::verification_run::test_support::result(
            "plan",
            1,
            crate::domain::campaign::verification_run::PhaseOutput::None,
        )
        .record,
    });
    run.actions = actions(&prepared, ActionState::Reconciled);
    assert_eq!(
        resume_disposition(&prepared, &sealed, run),
        Ok(ResumeDisposition::Replace)
    );
    let failed = collected(&work, &sealed, &[("t1", TestOutcome::Failed)], Some(1));
    assert_eq!(
        resume_disposition(&failed, &sealed, run),
        Ok(ResumeDisposition::Reuse)
    );
}
