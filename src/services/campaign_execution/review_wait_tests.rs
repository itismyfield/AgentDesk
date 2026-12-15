use super::*;
use crate::domain::campaign::profile::ReviewRange;
use crate::services::campaign_execution::stage_fsm::test_support as fsm;

fn fixture() -> (CampaignState, String, ReviewRequest) {
    let (mut state, work, review, seal) = fsm::handed_over();
    let v = fsm::execution(&state, &work.attempt_id).finish_executions[0].clone();
    fsm::run_v(&mut state, &v, &seal, 0);
    let run = state.run.as_mut().unwrap();
    run.seals.insert(work.attempt_id.clone(), seal.clone());
    let action = run
        .actions
        .values()
        .find(|a| a.binding == review)
        .unwrap()
        .clone();
    let actor = |binding: &AttemptBinding| ActorIdentity {
        attempt_id: binding.attempt_id.clone(),
        session: binding.session.clone(),
        native_conversation: format!("native-{}", binding.attempt_id),
    };
    let job = ReviewRequest {
        range: ReviewRange {
            extent: ReviewExtent::Full,
            base_sha: action.binding.base_sha.clone(),
            head_sha: action.binding.candidate_sha.clone(),
        },
        pin_hash: seal.pin_hash,
        profile_hash: "profile".into(),
        implementer: actor(&work),
        reviewer: actor(&review),
        required_scopes: ["pg".into()].into_iter().collect(),
    };
    (state, action.id, job)
}

fn answer_for(request: &ReviewRequest, findings: Vec<Finding>) -> ReviewEvidence {
    ReviewEvidence {
        range: request.range.clone(),
        verdict: ReviewVerdict::Clean,
        findings,
        unverified: vec!["pg".into()],
        inherited: Vec::new(),
    }
}

fn test_fact(request: &ReviewRequest, selected: u32) -> ReviewFact {
    ReviewFact::Scope(ScopeTest {
        scope: "pg".into(),
        head_sha: request.range.head_sha.clone(),
        selected,
        executed: selected,
        failed: 0,
        result_ref: "runner/test".into(),
        outcome: ScopeOutcome::Passed,
    })
}

#[test]
fn review_requires_its_receipt_and_verified_scope_before_landing() {
    let (mut state, action_id, request) = fixture();
    let now = Utc::now();
    let mut evidence = Vec::new();
    let mut apply =
        |state: &mut CampaignState, fact| decide(state, &action_id, &fact, now, &mut evidence);
    apply(&mut state, ReviewFact::Prepare(Box::new(request.clone()))).unwrap();
    state
        .run
        .as_mut()
        .unwrap()
        .actions
        .get_mut(&action_id)
        .unwrap()
        .state = ActionState::StartPending;
    apply(
        &mut state,
        ReviewFact::Sent {
            receipt: "receipt".into(),
            deadline: now + chrono::TimeDelta::seconds(1),
        },
    )
    .unwrap();
    let review = Box::new(answer_for(&request, Vec::new()));
    assert!(
        apply(
            &mut state,
            ReviewFact::Reply {
                receipt: "wrong".into(),
                review: review.clone(),
            },
        )
        .is_err()
    );
    apply(
        &mut state,
        ReviewFact::Reply {
            receipt: "receipt".into(),
            review,
        },
    )
    .unwrap();
    assert!(apply(&mut state, ReviewFact::Finalize).unwrap().is_none());
    assert_eq!(state.nodes["a"].stage, Stage::Review);
    let ReviewFact::Scope(mut stale_scope) = test_fact(&request, 1) else {
        unreachable!();
    };
    stale_scope.head_sha = request.range.base_sha.clone();
    assert!(apply(&mut state, ReviewFact::Scope(stale_scope)).is_err());
    assert!(apply(&mut state, test_fact(&request, 0)).is_err());
    apply(&mut state, test_fact(&request, 1)).unwrap();
    apply(&mut state, ReviewFact::Finalize).unwrap();
    assert_eq!(state.nodes["a"].stage, Stage::Landing);
    assert_eq!(evidence.len(), 2);
}
