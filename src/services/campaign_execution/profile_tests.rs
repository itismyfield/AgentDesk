use crate::domain::campaign::definition::{
    AcceptanceCondition, DefinitionHashes, PROFILE_VERSION, VerificationKind, WORKFLOW_VERSION,
    profile_hash,
};
use crate::domain::campaign::model::{
    AttemptBinding, HostGate, Repository, Role, SessionIdentity, Stage,
};
use crate::domain::campaign::profile::*;
use chrono::{DateTime, Utc};

fn at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-28T04:00:00Z")
        .unwrap()
        .to_utc()
}

fn candidate(repository: Repository) -> Candidate {
    Candidate {
        repository,
        base_sha: "base".into(),
        head_sha: "candidate".into(),
    }
}

fn binding(candidate: &Candidate) -> AttemptBinding {
    AttemptBinding {
        campaign_id: "campaign".into(),
        run_id: "run".into(),
        node_id: "a".into(),
        series: 1,
        stage: Stage::Implementation,
        attempt_id: "attempt".into(),
        role: Role::Implementation,
        session: SessionIdentity {
            gate: HostGate {
                host: "fixture-host".into(),
                gate: "gate".into(),
                incarnation: "host-1".into(),
            },
            session: "implementation".into(),
            incarnation: "session-1".into(),
        },
        repository: candidate.repository,
        hashes: DefinitionHashes {
            requirements: "requirements".into(),
            acceptance: "acceptance".into(),
            profile: profile_hash(candidate.repository, PROFILE_VERSION).unwrap(),
        },
        workflow_version: WORKFLOW_VERSION.into(),
        base_sha: candidate.base_sha.clone(),
        candidate_sha: candidate.head_sha.clone(),
        control_version: 1,
    }
}

fn execution(repository: Repository) -> (VerificationPlan, AttemptBinding, TestEvidence) {
    let candidate = candidate(repository);
    let binding = binding(&candidate);
    let verification = Checkout {
        host: "fixture-host".into(),
        path: "/fixture/verification".into(),
        observed_sha: candidate.head_sha.clone(),
        observed_at: at(),
    };
    let plan = VerificationPlan {
        candidate,
        stage: binding.stage,
        acceptance: vec![AcceptanceCondition {
            id: "exact-candidate".into(),
            description: "Verify exact candidate".into(),
            verification: VerificationKind::Test,
        }],
        checks: vec![
            VerificationCheck {
                id: "targeted-tests".into(),
                kind: CheckKind::Test,
                required: true,
                acceptance_ids: vec!["exact-candidate".into()],
            },
            VerificationCheck {
                id: "required-ci".into(),
                kind: CheckKind::RequiredCi,
                required: true,
                acceptance_ids: vec![],
            },
        ],
        environment_requirements: RepositoryProfile::for_repository(repository)
            .unwrap()
            .environment_requirements,
    };
    let evidence = TestEvidence {
        execution_id: "fixture-execution".into(),
        binding: binding.clone(),
        environment: ExecutionEnvironment {
            os: "fixture-os".into(),
            checkout: verification,
            components: plan
                .environment_requirements
                .iter()
                .map(|component| ComponentObservation {
                    component: *component,
                    observation: Observation::Unknown {
                        reason: "No actual environment was observed".into(),
                        last_observed_at: None,
                    },
                })
                .collect(),
            allocations: vec![],
        },
        planned: vec![PlannedTest {
            id: "candidate-test".into(),
            check_id: "targeted-tests".into(),
            required: true,
        }],
        actual: vec![ExecutedTest {
            id: "candidate-test".into(),
            check_id: "targeted-tests".into(),
            outcome: TestOutcome::Passed,
            log_refs: vec!["fixture://test-log".into()],
        }],
        log_refs: vec!["fixture://execution-log".into()],
    };
    (plan, binding, evidence)
}

#[test]
fn both_profiles_reject_zero_missing_skipped_unknown_and_duplicate_required_tests() {
    for repository in [Repository::Adk, Repository::CookingHeart] {
        let (plan, binding, evidence) = execution(repository);
        evidence.validate_execution(&plan, &binding).unwrap();
        let mut changed = evidence.clone();
        changed.actual.clear();
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::ZeroTests)
        );
        changed.actual = evidence.actual.clone();
        changed.actual[0].id = "other-test".into();
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::RequiredTestMissing("candidate-test".into()))
        );
        {
            let mut changed = evidence.clone();
            changed.actual[0].check_id = "other-check".into();
            assert_eq!(
                changed.validate_execution(&plan, &binding),
                Err(ContractError::RequiredTestMissing("candidate-test".into())),
                "actual-check-id-drift"
            );
        }
        for outcome in [
            TestOutcome::Skipped {
                reason: "environment missing".into(),
            },
            TestOutcome::Unknown {
                reason: "log lost".into(),
            },
        ] {
            changed = evidence.clone();
            changed.actual[0].outcome = outcome;
            assert_eq!(
                changed.validate_execution(&plan, &binding),
                Err(ContractError::RequiredTestUnexecuted(
                    "candidate-test".into()
                ))
            );
        }
        changed = evidence.clone();
        changed.planned.clear();
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::RequiredTestMissing("targeted-tests".into()))
        );
        changed = evidence.clone();
        changed.planned[0].required = false;
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::RequiredTestMissing("targeted-tests".into()))
        );
        changed = evidence.clone();
        changed.actual.push(evidence.actual[0].clone());
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::DuplicateId("candidate-test".into()))
        );
        changed = evidence.clone();
        changed.planned.push(evidence.planned[0].clone());
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::DuplicateId("candidate-test".into()))
        );
        changed = evidence.clone();
        changed.planned[0].check_id = "required-ci".into();
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::UnknownCheck("required-ci".into()))
        );
        changed = evidence.clone();
        changed.execution_id.clear();
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::MissingExecutionIdentity)
        );
        changed = evidence;
        changed.log_refs.clear();
        assert_eq!(
            changed.validate_execution(&plan, &binding),
            Err(ContractError::MissingExecutionIdentity)
        );
    }
}
