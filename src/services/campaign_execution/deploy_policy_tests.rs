use chrono::TimeDelta;
use serde_json::json;

use super::*;
use crate::domain::campaign::{
    definition::validate_definition,
    landing::{
        LandingPreflight, LandingTarget, MergeJob, MergeReceipt, PreflightMode, TlcEvidence,
        TlcOutcome,
    },
    model::ReviewedCandidate,
    profile::{Candidate, IntegrationMethod, NodeArtifact, ReviewExtent, ReviewRange},
};
use crate::services::campaign_execution::control::test_support as domain;

// Node `a` after this run's PR was merged and witnessed on main. Its conditions need the test
// evidence, main, a deployment and one operational check.
pub(crate) fn landed_on(
    host: &HostGate,
    base: &str,
    head: &str,
    merge: &str,
    deploy_gate: bool,
) -> CampaignState {
    let mut input = domain::input();
    input.workflow_options.as_mut().unwrap().deploy = deploy_gate;
    input.nodes[0].acceptance = serde_json::from_value(json!([
        {"id": "ac-test", "description": "Tests pass", "verification": "test"},
        {"id": "ac-main", "description": "Main has it", "verification": "main"},
        {"id": "ac-deploy", "description": "Hosts run it", "verification": "deployment"},
        {"id": "ac-live", "description": "It works live", "verification": "operational"}
    ]))
    .unwrap();
    let now = domain::now();
    let mut state = domain::running();
    state.definition = validate_definition(input).unwrap();
    let run = state.run.as_mut().unwrap();
    let attempt = run.attempts.get_mut("attempt").unwrap();
    attempt.binding.hashes = state.definition.hashes()["a"].clone();
    attempt.binding.base_sha = base.into();
    attempt.outcome = Some(AttemptOutcome::Passed);
    let work = attempt.binding.clone();
    let pr = OpenedPr {
        repository: "owner/project".into(),
        number: 42,
        head_sha: head.into(),
        head_ref: "campaign/a".into(),
        base_ref: "main".into(),
    };
    let receipt = MergeReceipt {
        artifact: NodeArtifact {
            node_id: "a".into(),
            candidate: Candidate {
                repository: Repository::Adk,
                base_sha: base.into(),
                head_sha: head.into(),
            },
            hashes: work.hashes.clone(),
            review: ReviewRange {
                base_sha: base.into(),
                head_sha: head.into(),
                extent: ReviewExtent::Full,
            },
        },
        pr_number: pr.number,
        merge_sha: merge.into(),
        ci_run_id: 130,
        ci_run_attempt: 1,
        tlc: TlcEvidence {
            head_sha: head.into(),
            started_at: now - TimeDelta::minutes(1),
            finished_at: now,
            reference: "tlc receipt".into(),
            outcome: TlcOutcome::Passed {
                selected: 1,
                passed: 1,
            },
        },
        review_refs: vec!["review-evidence".into()],
        runner_losses: Vec::new(),
    };
    for (id, kind, receipt) in [
        (
            "opening",
            ActionKind::CreatePr,
            serde_json::to_string(&pr).unwrap(),
        ),
        (
            "merge:opening",
            ActionKind::Merge,
            serde_json::to_string(&receipt).unwrap(),
        ),
    ] {
        run.actions.insert(
            id.into(),
            Action {
                id: id.into(),
                binding: work.clone(),
                kind,
                target: host.clone(),
                state: ActionState::Reconciled,
                initiation_receipt: Some(receipt),
                reconciliation: None,
            },
        );
    }
    run.landings.insert(
        "a".into(),
        Landing {
            target: LandingTarget {
                repository: pr.repository.clone(),
                head_sha: head.into(),
                head_ref: pr.head_ref.clone(),
                base_ref: pr.base_ref.clone(),
                pin_hash: "pin".into(),
            },
            epoch: 1,
            control_version: 1,
            host: host.clone(),
            action_id: "opening".into(),
            deadline: now,
            preflight: Some(LandingPreflight {
                head_sha: head.into(),
                mode: PreflightMode::PreTlc,
                transcript_digest: "fixture".into(),
            }),
            status: LandingStatus::CiHold { pr },
        },
    );
    run.merges.insert(
        "a".into(),
        MergeJob {
            deadline: now,
            status: MergeStatus::Adopted(Box::new(MainIntegrationEvidence {
                repository: Repository::Adk,
                target_branch: "main".into(),
                target_main_sha: merge.into(),
                pr_number: 42,
                merge_sha: merge.into(),
                method: IntegrationMethod::Squash,
                nodes: Vec::new(),
            })),
        },
    );
    let fence = run.fences.entry("a".into()).or_default();
    fence.epoch = 2;
    fence.candidate = Some(ReviewedCandidate {
        work_attempt: work.attempt_id,
        base_sha: base.into(),
        head_sha: head.into(),
        pin_hash: "pin".into(),
    });
    let node = state.nodes.get_mut("a").unwrap();
    node.stage = Stage::MainVerification;
    node.disposition = NodeDisposition::Verifying;
    node.current_attempt = None;
    node.main_integrated = true;
    state
}
