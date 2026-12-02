use std::collections::BTreeMap;

use super::test_support::{REPO, a1_finish, claim, workspace};
use crate::domain::campaign::evidence_gate::*;
use crate::domain::campaign::{
    candidate_seal::CandidateSeal,
    model::*,
    profile::*,
    verification_run::*,
};
use crate::services::campaign_execution::{
    control::test_support as domain, verification_run::test_support as a1,
};

pub(crate) use super::test_support::{OUTPUT, seal};

const CHECK: &str = "targeted-tests";

pub(crate) fn registered(binding: &AttemptBinding, cycle: u32) -> VerificationRun {
    let execution_id = execution_id(binding, cycle, CHECK);
    let phases: Vec<_> = [("archive", PhaseKind::Archive), ("test", PhaseKind::Test)]
        .into_iter()
        .map(|(id, kind)| VerificationPhase {
            id: id.into(),
            action_id: phase_action_id(&binding.run_id, &execution_id, id),
            kind,
            target: binding.session.gate.clone(),
            requires: Vec::new(),
            input: Slot::Unbound,
            initiations: Vec::new(),
            result: None,
        })
        .collect();
    VerificationRun {
        origin: VerificationOrigin {
            execution_id,
            campaign_id: binding.campaign_id.clone(),
            run_id: binding.run_id.clone(),
            node_id: binding.node_id.clone(),
            series: binding.series,
            repair_cycle: cycle,
            owner_attempt: binding.attempt_id.clone(),
            owner_binding: binding.clone(),
            binding_digest: digest_of(binding).unwrap(),
            registered_node_epoch: 1,
            stage: binding.stage,
            pin_hash: "pin".into(),
            spec_hash: "spec".into(),
            check_id: CHECK.into(),
            gate: binding.session.gate.clone(),
            phase_ids: phases.iter().map(|p| p.id.clone()).collect(),
            registered_at: domain::now(),
        },
        subject: Slot::Unbound,
        plan: Slot::Unbound,
        phases,
        collection: None,
        cancellation: None,
    }
}

pub(crate) fn actions(run: &VerificationRun, state: ActionState) -> BTreeMap<String, Action> {
    run.phases
        .iter()
        .map(|p| {
            let action = Action {
                id: p.action_id.clone(),
                binding: run.origin.owner_binding.clone(),
                kind: ActionKind::VerificationPhase,
                target: p.target.clone(),
                state,
                initiation_receipt: None,
                reconciliation: None,
            };
            (p.action_id.clone(), action)
        })
        .collect()
}

fn planned() -> Vec<PlannedTest> {
    [("t1", true), ("t2", false)]
        .map(|(id, required)| PlannedTest {
            id: id.into(),
            check_id: CHECK.into(),
            required,
        })
        .into()
}

// A V of the sealed output with its actual plan bound and the given executed tests collected.
pub(crate) fn collected(
    binding: &AttemptBinding,
    seal: &CandidateSeal,
    outcomes: &[(&str, TestOutcome)],
    exit_code: Option<i32>,
) -> VerificationRun {
    let mut run = registered(binding, 0);
    run.subject.bind(seal.bound_subject()).unwrap();
    let manifest = planned();
    let actual_plan = ActualPlan {
        archive_digest: "archive".into(),
        manifest: manifest.clone(),
        plan_digest: "plan".into(),
        plan_artifact_digest: "plan-file".into(),
        config_digest: "config".into(),
    };
    run.plan.bind(actual_plan).unwrap();
    let actual: Vec<_> = outcomes
        .iter()
        .map(|(id, outcome)| ExecutedTest {
            id: (*id).into(),
            check_id: CHECK.into(),
            outcome: outcome.clone(),
            log_refs: vec!["junit".into()],
        })
        .collect();
    let audit = ExecutionAudit {
        planned: manifest.len(),
        executed: actual.len(),
        failed: Vec::new(),
        skipped: Vec::new(),
        missing: Vec::new(),
        duplicate: Vec::new(),
        extra: Vec::new(),
        exit_code,
        audit_exit_code: None,
        complete: true,
        all_passed: true,
    };
    let evidence = TestEvidence {
        execution_id: run.origin.execution_id.clone(),
        binding: binding.clone(),
        environment: ExecutionEnvironment {
            os: "macos".into(),
            checkout: workspace(OUTPUT).checkout(),
            components: Vec::new(),
            allocations: Vec::new(),
        },
        planned: manifest,
        actual,
        log_refs: vec!["nextest".into()],
    };
    run.collection = Some(VerificationCollection::Executed {
        evidence: Box::new(evidence),
        audit,
    });
    run
}

// Drives A1's own V lifecycle for a sealed H1 of A(H0): every fixed phase in order, plan binding
// and collect(). A nonzero preparation exit stops the run there, as the runner would.
fn a1_drive(
    spec: &VerificationSpec,
    check_id: &str,
    outcomes: &[(&str, TestOutcome)],
    exit: impl Fn(&str) -> i32,
    checkout_sha: &str,
) -> (VerificationRun, BTreeMap<String, Action>) {
    use crate::services::campaign_execution::verification_run::tests::registration;

    let mut registration = registration();
    registration.spec = spec.clone();
    registration.check_id = check_id.into();
    let binding = registration.owner_binding.clone();
    let claim = claim(&binding, "h1");
    let seal = CandidateSeal::seal(&binding, &claim, REPO, &workspace("h1"), "pin", a1::at());
    let (mut run, actions) = VerificationRun::register(registration).unwrap();
    let mut actions: BTreeMap<_, _> = actions.into_iter().map(|a| (a.id.clone(), a)).collect();
    run.subject.bind(seal.unwrap().bound_subject()).unwrap();
    a1_finish(&mut run, &mut actions, spec, outcomes, exit, checkout_sha);
    (run, actions)
}

// The whole-spec plan E2 would build, as VerificationSpec::plan() produces it for the sealed H1.
fn spec_plan(spec: &VerificationSpec, run: &VerificationRun) -> VerificationPlan {
    let binding = &run.origin.owner_binding;
    let candidate = Candidate {
        repository: binding.repository,
        base_sha: binding.base_sha.clone(),
        head_sha: "h1".into(),
    };
    spec.plan(binding.stage, &candidate, Vec::new())
}

#[test]
fn each_v_is_judged_on_its_own_check_of_a_multi_check_plan() {
    let mut spec = a1::spec();
    let mut second = spec.checks[0].clone();
    spec.checks[0].id = "c1".into();
    second.id = "c2".into();
    spec.checks.push(second);
    let passed = [("a", TestOutcome::Passed)];
    let clean = |_: &str| 0;
    let (v1, a1) = a1_drive(&spec, "c1", &passed, clean, "h1");
    let (v2, a2) = a1_drive(&spec, "c2", &passed, clean, "h1");
    let plan = spec_plan(&spec, &v1);
    let first = assess_verification(&v1, &a1, &plan);
    let second_pass = assess_verification(&v2, &a2, &plan);
    assert_eq!(first.verdict, Verdict::Pass, "{first:?}");
    assert_eq!(second_pass.verdict, Verdict::Pass, "{second_pass:?}");
    let required = vec!["c1".to_string(), "c2".to_string()];
    let both = BTreeMap::from([
        ("c1".to_string(), first.clone()),
        ("c2".to_string(), second_pass),
    ]);
    assert_eq!(evaluate_stage(&required, &both).verdict, Verdict::Pass);
    let only_first = BTreeMap::from([("c1".to_string(), first)]);
    assert_eq!(
        evaluate_stage(&required, &only_first).verdict,
        Verdict::Wait
    );
    let (v2_failed, a2_failed) = a1_drive(
        &spec,
        "c2",
        &[("a", TestOutcome::Failed)],
        |p| {
            if p == "test" { 100 } else { 0 }
        },
        "h1",
    );
    assert_eq!(
        assess_verification(&v2_failed, &a2_failed, &plan).verdict,
        Verdict::QualityFail
    );
    // A manifest that names another check is not this V's evidence.
    let mut foreign = v1.clone();
    if let Some(VerificationCollection::Executed { evidence, .. }) = &mut foreign.collection {
        evidence.planned[0].check_id = "c2".into();
    }
    assert_eq!(
        assess_verification(&foreign, &a1, &plan).verdict,
        Verdict::Reject
    );
}

#[test]
fn a1_collected_preparation_failure_without_a_confirmed_cause_is_not_a_quality_failure() {
    let spec = a1::spec_with_audit();
    // The plan helper's own write failure (ENOSPC) exits 1 with no signal; nothing confirms a code error.
    let plan_write_failure = |phase: &str| if phase == "plan" { 1 } else { 0 };
    let passed = [("a", TestOutcome::Passed)];
    let (run, actions) = a1_drive(&spec, "lib-tests", &passed, plan_write_failure, "h1");
    assert!(matches!(
        run.collection,
        Some(VerificationCollection::PreparationFailed { .. })
    ));
    let assessment = assess_verification(&run, &actions, &spec_plan(&spec, &run));
    assert_eq!(assessment.verdict, Verdict::Reject, "{assessment:?}");
}
