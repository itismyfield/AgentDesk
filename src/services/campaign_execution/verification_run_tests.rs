use super::test_support::{at, environment, input, receipt, result, spec, spec_with_audit};
use crate::domain::campaign::verification_run::*;
use crate::domain::campaign::{
    definition::{self, PROFILE_VERSION, WORKFLOW_VERSION},
    model::{
        Action, ActionState, AttemptBinding, HostGate, Repository, Role, SessionIdentity, Stage,
    },
    profile::{ExecutedTest, TestOutcome},
};
use std::collections::BTreeMap;

pub(crate) fn gate() -> HostGate {
    HostGate {
        host: "macbook".into(),
        gate: "verify".into(),
        incarnation: "boot-1".into(),
    }
}

pub(crate) fn binding() -> AttemptBinding {
    AttemptBinding {
        campaign_id: "campaign".into(),
        run_id: "run".into(),
        node_id: "a".into(),
        series: 1,
        stage: Stage::Implementation,
        attempt_id: "attempt-a".into(),
        role: Role::Implementation,
        session: SessionIdentity {
            gate: gate(),
            session: "work".into(),
            incarnation: "s-1".into(),
        },
        repository: Repository::Adk,
        hashes: definition::DefinitionHashes {
            requirements: "req".into(),
            acceptance: "ac".into(),
            profile: definition::profile_hash(Repository::Adk, PROFILE_VERSION).unwrap(),
        },
        workflow_version: WORKFLOW_VERSION.into(),
        base_sha: "h0-base".into(),
        candidate_sha: "h0".into(),
        control_version: 1,
    }
}

pub(crate) fn registration() -> RegistrationInput {
    registration_with(spec())
}

fn registration_with(spec: VerificationSpec) -> RegistrationInput {
    RegistrationInput {
        owner_binding: binding(),
        repair_cycle: 0,
        registered_node_epoch: 3,
        pin_hash: "pin".into(),
        spec,
        check_id: "lib-tests".into(),
        gate: gate(),
        registered_at: at(),
    }
}

type Registered = (VerificationRun, BTreeMap<String, Action>);

pub(crate) fn registered() -> Registered {
    registered_with(spec())
}

pub(crate) fn registered_with(spec: VerificationSpec) -> Registered {
    let (run, actions) = VerificationRun::register(registration_with(spec)).unwrap();
    (
        run,
        actions.into_iter().map(|a| (a.id.clone(), a)).collect(),
    )
}

pub(crate) fn subject() -> BoundSubject {
    BoundSubject {
        reference: VerificationSubjectRef::SealedOutput {
            owner_attempt: "attempt-a".into(),
            seal_id: "seal-1".into(),
        },
        repository: Repository::Adk,
        base_sha: "h0-base".into(),
        output_sha: "h1".into(),
    }
}

pub(crate) fn authority(
    fence: CurrentFence,
    source: AuthoritySource,
) -> VerificationStartAuthority {
    let (consumer_attempt, consumer_stage) = match &source {
        AuthoritySource::CurrentWork => ("attempt-a".to_string(), Stage::Implementation),
        _ => ("attempt-r".to_string(), Stage::Review),
    };
    VerificationStartAuthority {
        execution_id: registered().0.origin.execution_id,
        original_binding_digest: digest_of(&binding()).unwrap(),
        consumer_binding_digest: format!("{consumer_attempt}-digest"),
        consumer_attempt,
        consumer_stage,
        consumer_node_epoch: fence.node_epoch,
        run_control_version: fence.run_control_version,
        source,
    }
}

fn process(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        host: "macbook".into(),
        pid,
        process_group: Some(pid),
        started_at: at(),
        nonce: "nonce".into(),
    }
}

fn started(phase: &str, pid: u32) -> PhaseInitiation {
    PhaseInitiation::Started {
        receipt: receipt(phase, pid),
        process: process(pid),
    }
}

fn indeterminate(id: &str) -> PhaseInitiation {
    PhaseInitiation::Indeterminate {
        initiation_id: id.into(),
        evidence: "spawn reply lost".into(),
        observed_at: at(),
    }
}

fn observation(
    run: &VerificationRun,
    phase: &str,
    initiation_id: &str,
    outcome: ReconciledInitiation,
) -> InitiationObservation {
    InitiationObservation {
        execution_id: run.origin.execution_id.clone(),
        action_id: run.phase(phase).unwrap().action_id.clone(),
        phase_id: phase.into(),
        initiation_id: initiation_id.into(),
        outcome,
        evidence: "process table and nonce env read directly".into(),
        observed_at: at(),
    }
}

// Mark the phase's action Started with pid 7's receipt, as the start transaction would.
fn start_action(actions: &mut BTreeMap<String, Action>, action_id: &str, phase: &str) -> Action {
    let action = actions.get_mut(action_id).unwrap();
    action.state = ActionState::Started;
    action.initiation_receipt = Some(receipt(phase, 7));
    action.clone()
}

// Drive one phase through claim → start → finish on both the V and its action.
fn finish_phase(
    run: &mut VerificationRun,
    actions: &mut BTreeMap<String, Action>,
    phase: &str,
    exit_code: i32,
    output: PhaseOutput,
) {
    let action_id = run.phase(phase).unwrap().action_id.clone();
    let action = start_action(actions, &action_id, phase);
    run.record_initiation(phase, started(phase, 7)).unwrap();
    run.record_result(phase, &action, result(phase, exit_code, output))
        .unwrap();
    actions.get_mut(&action_id).unwrap().state = ActionState::Reconciled;
}

fn listed(name: &str, ignored: bool) -> ListedTest {
    ListedTest {
        binary_id: "agentdesk".into(),
        name: name.into(),
        ignored,
    }
}

fn executed(name: &str, outcome: TestOutcome) -> ExecutedTest {
    ExecutedTest {
        id: format!("agentdesk {name}"),
        check_id: "lib-tests".into(),
        outcome,
        log_refs: vec![],
    }
}

fn output_digest(run: &VerificationRun, phase: &str) -> Digest {
    digest_of(&run.phase(phase).unwrap().result.as_ref().unwrap().output).unwrap()
}

fn prepared_with(
    spec: VerificationSpec,
    universe: Vec<ListedTest>,
    selected: Vec<ListedTest>,
) -> Registered {
    let scope = plan_scope(spec.checks[0].selection).to_owned();
    let (mut run, mut actions) = registered_with(spec);
    run.bind_subject(subject()).unwrap();
    run.bind_phase_input("archive", input(&[])).unwrap();
    finish_phase(
        &mut run,
        &mut actions,
        "archive",
        0,
        PhaseOutput::Archive {
            digest: "archive-digest".into(),
        },
    );
    run.bind_phase_input(
        "list",
        input(&[("archive", output_digest(&run, "archive"))]),
    )
    .unwrap();
    finish_phase(
        &mut run,
        &mut actions,
        "list",
        0,
        PhaseOutput::Universe { tests: universe },
    );
    run.bind_phase_input("classify", input(&[("list", output_digest(&run, "list"))]))
        .unwrap();
    finish_phase(&mut run, &mut actions, "classify", 0, PhaseOutput::None);
    run.bind_phase_input(
        "plan",
        input(&[
            ("list", output_digest(&run, "list")),
            ("classify", output_digest(&run, "classify")),
        ]),
    )
    .unwrap();
    finish_phase(
        &mut run,
        &mut actions,
        "plan",
        0,
        PhaseOutput::Plan {
            plan_digest: "plan-digest".into(),
            plan_artifact_digest: "plan-file-digest".into(),
            config_digest: "config-digest".into(),
            scope,
            selected,
        },
    );
    (run, actions)
}

fn test_input(run: &VerificationRun) -> PhaseInput {
    let mut input = input(&[
        ("archive", output_digest(run, "archive")),
        ("plan", output_digest(run, "plan")),
    ]);
    for (name, digest) in [
        ("plan", "plan-file-digest"),
        ("archive", "archive-digest"),
        ("config", "config-digest"),
    ] {
        input.preflight.push(ArtifactRef {
            name: name.into(),
            path: format!("/scratch/{name}"),
            digest: digest.into(),
        });
    }
    input
}

fn fence() -> CurrentFence {
    CurrentFence {
        run_control_version: 1,
        node_epoch: 3,
    }
}

fn collect(
    run: &VerificationRun,
    actions: &BTreeMap<String, Action>,
) -> Result<VerificationCollection, VerificationError> {
    run.collect(|id| actions.get(id), environment(), vec![])
}

#[test]
fn plan_binds_the_tests_the_plan_selected_not_the_whole_universe() {
    let universe = vec![
        listed("unit_a", false),
        listed("pg_b", false),
        listed("old", true),
    ];
    let (mut run, mut actions) =
        prepared_with(spec(), universe.clone(), vec![listed("unit_a", false)]);
    run.bind_plan(&spec()).unwrap();
    let ids = |run: &VerificationRun| -> Vec<String> {
        run.plan
            .bound()
            .unwrap()
            .manifest
            .iter()
            .map(|p| p.id.clone())
            .collect()
    };
    assert_eq!(ids(&run), ["agentdesk unit_a"]);
    assert!(matches!(
        &run.phase("list").unwrap().result.as_ref().unwrap().output,
        PhaseOutput::Universe { tests } if tests.len() == 3
    ));
    run.bind_phase_input("test", test_input(&run)).unwrap();
    finish_phase(
        &mut run,
        &mut actions,
        "test",
        0,
        PhaseOutput::Tests {
            executed: vec![executed("unit_a", TestOutcome::Passed)],
        },
    );
    let VerificationCollection::Executed { audit, .. } = collect(&run, &actions).unwrap() else {
        panic!("the selected manifest ran completely");
    };
    assert!(audit.complete && audit.all_passed && audit.missing.is_empty());
    let (mut pg, _) = prepared_with(spec(), universe.clone(), vec![listed("pg_b", false)]);
    pg.bind_plan(&spec()).unwrap();
    assert_eq!(ids(&pg), ["agentdesk pg_b"]);
    // The listed universe binds only a plan that selected every runnable listed test.
    let mut whole = spec();
    whole.checks[0].selection = SelectionRule::ListedUniverse;
    let (mut partial, _) = prepared_with(
        whole.clone(),
        universe.clone(),
        vec![listed("unit_a", false)],
    );
    assert_eq!(partial.bind_plan(&whole), Err(VerificationError::Conflict));
    assert_eq!(partial.plan, Slot::Unbound);
    let (mut complete, _) = prepared_with(
        whole.clone(),
        universe.clone(),
        vec![listed("pg_b", false), listed("unit_a", false)],
    );
    complete.bind_plan(&whole).unwrap();
    assert_eq!(ids(&complete), ["agentdesk pg_b", "agentdesk unit_a"]);
    for selected in [
        vec![listed("ghost", false)],
        vec![listed("old", false)],
        vec![listed("unit_a", false), listed("unit_a", false)],
    ] {
        let (mut bad, _) = prepared_with(spec(), universe.clone(), selected);
        assert_eq!(bad.bind_plan(&spec()), Err(VerificationError::Conflict));
        assert_eq!(bad.plan, Slot::Unbound);
    }
    // A plan produced under another selection policy does not bind to this check.
    let (mut other_scope, _) =
        prepared_with(spec(), universe.clone(), vec![listed("unit_a", false)]);
    if let Some(PhaseOutput::Plan { scope, .. }) = other_scope
        .phases
        .iter_mut()
        .find(|p| p.kind == PhaseKind::Plan)
        .and_then(|p| p.result.as_mut())
        .map(|r| &mut r.output)
    {
        *scope = plan_scope(SelectionRule::ListedUniverse).into();
    }
    assert_eq!(
        other_scope.bind_plan(&spec()),
        Err(VerificationError::Conflict)
    );
    let mut optional = spec();
    optional.checks[0].required = false;
    let (mut other_policy, _) =
        prepared_with(spec(), universe.clone(), vec![listed("unit_a", false)]);
    assert_eq!(
        other_policy.bind_plan(&optional),
        Err(VerificationError::Conflict)
    );
    assert_eq!(other_policy.plan, Slot::Unbound);
}

#[test]
fn started_or_indeterminate_phases_reconcile_instead_of_restarting_after_reload() {
    let (mut run, mut actions) = registered();
    run.bind_subject(subject()).unwrap();
    run.bind_phase_input("archive", input(&[])).unwrap();
    let action_id = run.phase("archive").unwrap().action_id.clone();
    let work = authority(fence(), AuthoritySource::CurrentWork);
    run.record_initiation("archive", started("archive", 41))
        .unwrap();
    run.record_initiation("archive", started("archive", 41))
        .unwrap();
    assert_eq!(
        run.record_initiation("archive", started("archive", 42)),
        Err(VerificationError::Conflict)
    );
    let reloaded: VerificationRun =
        serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap();
    let (again, _) = registered();
    assert_eq!(
        reloaded.phase("archive").unwrap().action_id,
        again.phase("archive").unwrap().action_id
    );
    assert_eq!(
        reloaded.admit_phase_start("archive", &actions[&action_id], &work, fence()),
        Ok(PhaseAdmission::Reconcile)
    );
    actions.get_mut(&action_id).unwrap().state = ActionState::Started;
    actions.get_mut(&action_id).unwrap().initiation_receipt = Some(receipt("archive", 41));
    assert_eq!(
        reloaded.admit_phase_start("archive", &actions[&action_id], &work, fence()),
        Ok(PhaseAdmission::AlreadyStarted {
            receipt: receipt("archive", 41)
        })
    );
    assert_eq!(
        reloaded.state(|id| actions.get(id)),
        VerificationRunState::Preparing
    );
    let (mut fresh, mut fresh_actions) = registered();
    fresh.bind_subject(subject()).unwrap();
    fresh.bind_phase_input("archive", input(&[])).unwrap();
    fresh
        .record_initiation("archive", indeterminate("i-1"))
        .unwrap();
    fresh_actions.get_mut(&action_id).unwrap().state = ActionState::Unknown;
    assert_eq!(
        fresh.admit_phase_start("archive", &fresh_actions[&action_id], &work, fence()),
        Ok(PhaseAdmission::Reconcile)
    );
    assert_eq!(
        fresh.state(|id| fresh_actions.get(id)),
        VerificationRunState::Unknown
    );
    assert_eq!(
        fresh.cancel(&fresh_actions, "immediate".into(), at()),
        Err(VerificationError::Started)
    );
    assert_eq!(
        fresh.record_initiation("archive", started("archive", 41)),
        Err(VerificationError::Conflict)
    );
    // Only a direct observation of this execution, action and process leaves Unknown.
    let seen = ReconciledInitiation::Started {
        receipt: receipt("archive", 41),
        process: process(41),
    };
    let mut other_execution = observation(&fresh, "archive", "i-1", seen.clone());
    other_execution.execution_id = "v-other".into();
    assert!(matches!(
        fresh.reconcile_initiation(other_execution),
        Err(VerificationError::ActionMismatch(_))
    ));
    let mut other_action = observation(&fresh, "archive", "i-1", ReconciledInitiation::Unstarted);
    other_action.action_id = fresh.phase("list").unwrap().action_id.clone();
    assert!(matches!(
        fresh.reconcile_initiation(other_action),
        Err(VerificationError::ActionMismatch(_))
    ));
    let other_process = ReconciledInitiation::Started {
        receipt: receipt("archive", 41),
        process: process(42),
    };
    assert_eq!(
        fresh.reconcile_initiation(observation(&fresh, "archive", "i-1", other_process)),
        Err(VerificationError::Conflict)
    );
    assert_eq!(
        fresh.state(|id| fresh_actions.get(id)),
        VerificationRunState::Unknown
    );
    let mut fresh: VerificationRun =
        serde_json::from_slice(&serde_json::to_vec(&fresh).unwrap()).unwrap();
    assert_eq!(
        fresh.reconcile_initiation(observation(&fresh, "archive", "i-1", seen)),
        Ok(ActionState::Started)
    );
    let archive = fresh_actions.get_mut(&action_id).unwrap();
    archive.state = ActionState::Started;
    archive.initiation_receipt = Some(receipt("archive", 41));
    assert_eq!(
        fresh.admit_phase_start("archive", &fresh_actions[&action_id], &work, fence()),
        Ok(PhaseAdmission::AlreadyStarted {
            receipt: receipt("archive", 41)
        })
    );
    assert_eq!(
        fresh.state(|id| fresh_actions.get(id)),
        VerificationRunState::Preparing
    );
    assert_eq!(
        fresh.reconcile_initiation(observation(
            &fresh,
            "archive",
            "i-1",
            ReconciledInitiation::Unstarted
        )),
        Err(VerificationError::Conflict)
    );
    let replay = ReconciledInitiation::Started {
        receipt: receipt("archive", 41),
        process: process(41),
    };
    assert_eq!(
        fresh.reconcile_initiation(observation(&fresh, "archive", "i-1", replay)),
        Ok(ActionState::Started)
    );
    let other_after = ReconciledInitiation::Started {
        receipt: receipt("archive", 44),
        process: process(44),
    };
    assert_eq!(
        fresh.reconcile_initiation(observation(&fresh, "archive", "i-1", other_after)),
        Err(VerificationError::Conflict)
    );
    let mut finished = result("archive", 0, PhaseOutput::None);
    finished.receipt = receipt("archive", 41);
    fresh
        .record_result("archive", &fresh_actions[&action_id], finished.clone())
        .unwrap();
    // A late copy of the resolving Started observation answers with the finished state and
    // leaves the recorded result alone instead of moving the action back to Started.
    let mut fresh: VerificationRun =
        serde_json::from_slice(&serde_json::to_vec(&fresh).unwrap()).unwrap();
    let late = ReconciledInitiation::Started {
        receipt: receipt("archive", 41),
        process: process(41),
    };
    assert_eq!(
        fresh.reconcile_initiation(observation(&fresh, "archive", "i-1", late)),
        Ok(ActionState::Reconciled)
    );
    assert_eq!(
        fresh.phase("archive").unwrap().result.as_ref(),
        Some(&finished)
    );
    let (mut idle, mut idle_actions) = registered();
    idle.bind_subject(subject()).unwrap();
    idle.bind_phase_input("archive", input(&[])).unwrap();
    idle.record_initiation("archive", indeterminate("i-1"))
        .unwrap();
    idle_actions.get_mut(&action_id).unwrap().state = ActionState::Unknown;
    assert_eq!(
        idle.reconcile_initiation(observation(
            &idle,
            "archive",
            "i-1",
            ReconciledInitiation::Unstarted
        )),
        Ok(ActionState::Planned)
    );
    idle_actions.get_mut(&action_id).unwrap().state = ActionState::Planned;
    assert!(matches!(
        idle.admit_phase_start("archive", &idle_actions[&action_id], &work, fence()),
        Ok(PhaseAdmission::Start { .. })
    ));
    assert_eq!(
        idle.state(|id| idle_actions.get(id)),
        VerificationRunState::Registered
    );
    // Replaying the resolving observation is idempotent; a stale Unstarted after a start is not.
    assert_eq!(
        idle.reconcile_initiation(observation(
            &idle,
            "archive",
            "i-1",
            ReconciledInitiation::Unstarted
        )),
        Ok(ActionState::Planned)
    );
    assert_eq!(
        idle.cancel(&idle_actions, "immediate".into(), at())
            .unwrap()
            .len(),
        5
    );
    let (mut relaunched, _) = registered();
    relaunched.bind_subject(subject()).unwrap();
    relaunched.bind_phase_input("archive", input(&[])).unwrap();
    relaunched
        .record_initiation("archive", indeterminate("i-1"))
        .unwrap();
    relaunched
        .reconcile_initiation(observation(
            &relaunched,
            "archive",
            "i-1",
            ReconciledInitiation::Unstarted,
        ))
        .unwrap();
    relaunched
        .record_initiation("archive", started("archive", 43))
        .unwrap();
    assert_eq!(
        relaunched.reconcile_initiation(observation(
            &relaunched,
            "archive",
            "i-1",
            ReconciledInitiation::Unstarted
        )),
        Err(VerificationError::Conflict)
    );
    // A second lost start is resolved only by an observation naming it: the earlier Unstarted,
    // an unknown id or a reused id cannot stand in for it, before or after a reload.
    let (mut relost, _) = registered();
    relost.bind_subject(subject()).unwrap();
    relost.bind_phase_input("archive", input(&[])).unwrap();
    relost
        .record_initiation("archive", indeterminate("i-1"))
        .unwrap();
    relost
        .reconcile_initiation(observation(
            &relost,
            "archive",
            "i-1",
            ReconciledInitiation::Unstarted,
        ))
        .unwrap();
    relost
        .record_initiation("archive", indeterminate("i-1"))
        .unwrap();
    assert_eq!(relost.phase("archive").unwrap().initiations.len(), 2);
    let rewritten = PhaseInitiation::Indeterminate {
        initiation_id: "i-1".into(),
        evidence: "spawn reply lost again".into(),
        observed_at: at(),
    };
    assert_eq!(
        relost.record_initiation("archive", rewritten),
        Err(VerificationError::Conflict)
    );
    relost
        .record_initiation("archive", indeterminate("i-2"))
        .unwrap();
    assert_eq!(
        relost.phase("archive").unwrap().unresolved_initiation(),
        Some("i-2")
    );
    let mut relost: VerificationRun =
        serde_json::from_slice(&serde_json::to_vec(&relost).unwrap()).unwrap();
    for stale in ["i-1", "i-9"] {
        assert_eq!(
            relost.reconcile_initiation(observation(
                &relost,
                "archive",
                stale,
                ReconciledInitiation::Unstarted
            )),
            Err(VerificationError::Conflict)
        );
        assert!(relost.phase("archive").unwrap().unresolved());
    }
    assert_eq!(
        relost.reconcile_initiation(observation(
            &relost,
            "archive",
            "i-2",
            ReconciledInitiation::Unstarted
        )),
        Ok(ActionState::Planned)
    );
    assert_eq!(
        relost.reconcile_initiation(observation(
            &relost,
            "archive",
            "i-2",
            ReconciledInitiation::Unstarted
        )),
        Ok(ActionState::Planned)
    );
    assert_eq!(relost.phase("archive").unwrap().initiations.len(), 4);
}

#[test]
fn audit_follows_failed_tests_and_collection_waits_for_every_fixed_phase() {
    let universe = vec![listed("a", false), listed("b", false)];
    let (mut run, mut actions) =
        prepared_with(spec_with_audit(), universe.clone(), universe.clone());
    run.bind_plan(&spec_with_audit()).unwrap();
    run.bind_phase_input("test", test_input(&run)).unwrap();
    finish_phase(
        &mut run,
        &mut actions,
        "test",
        100,
        PhaseOutput::Tests {
            executed: vec![
                executed("a", TestOutcome::Passed),
                executed("b", TestOutcome::Failed),
            ],
        },
    );
    assert_eq!(collect(&run, &actions), Err(VerificationError::NotFinished));
    // The audit consumes the failed test phase's raw result; preparation phases still need exit 0.
    run.bind_phase_input("audit", input(&[("test", output_digest(&run, "test"))]))
        .unwrap();
    let audit_id = run.phase("audit").unwrap().action_id.clone();
    assert!(matches!(
        run.admit_phase_start(
            "audit",
            &actions[&audit_id],
            &authority(fence(), AuthoritySource::CurrentWork),
            fence()
        ),
        Ok(PhaseAdmission::Start { .. })
    ));
    run.record_initiation("audit", indeterminate("i-1"))
        .unwrap();
    actions.get_mut(&audit_id).unwrap().state = ActionState::Unknown;
    assert_eq!(collect(&run, &actions), Err(VerificationError::NotFinished));
    let seen = ReconciledInitiation::Started {
        receipt: receipt("audit", 7),
        process: process(7),
    };
    assert_eq!(
        run.reconcile_initiation(observation(&run, "audit", "i-1", seen)),
        Ok(ActionState::Started)
    );
    let audit_action = start_action(&mut actions, &audit_id, "audit");
    assert_eq!(
        run.state(|id| actions.get(id)),
        VerificationRunState::Running
    );
    assert_eq!(collect(&run, &actions), Err(VerificationError::NotFinished));
    run.record_result(
        "audit",
        &audit_action,
        result("audit", 1, PhaseOutput::None),
    )
    .unwrap();
    actions.get_mut(&audit_id).unwrap().state = ActionState::Reconciled;
    let VerificationCollection::Executed { evidence, audit } = collect(&run, &actions).unwrap()
    else {
        panic!("an audited failure is executed evidence, not a preparation failure");
    };
    assert!(audit.complete && !audit.all_passed);
    assert_eq!(audit.audit_exit_code, Some(1));
    assert_eq!(audit.failed, ["agentdesk b"]);
    assert_eq!(evidence.actual.len(), 2);
    // Every test passed but the audit phase disagreed: still not a pass.
    let (mut run, mut actions) =
        prepared_with(spec_with_audit(), universe.clone(), universe.clone());
    run.bind_plan(&spec_with_audit()).unwrap();
    run.bind_phase_input("test", test_input(&run)).unwrap();
    finish_phase(
        &mut run,
        &mut actions,
        "test",
        0,
        PhaseOutput::Tests {
            executed: vec![
                executed("a", TestOutcome::Passed),
                executed("b", TestOutcome::Passed),
            ],
        },
    );
    run.bind_phase_input("audit", input(&[("test", output_digest(&run, "test"))]))
        .unwrap();
    finish_phase(&mut run, &mut actions, "audit", 1, PhaseOutput::None);
    let VerificationCollection::Executed { audit, .. } = collect(&run, &actions).unwrap() else {
        panic!();
    };
    assert!(audit.complete && !audit.all_passed && audit.failed.is_empty());
    assert_eq!(audit.audit_exit_code, Some(1));
}

#[test]
fn results_bind_to_their_phase_action_and_receipt_and_record_once() {
    let (mut run, mut actions) = registered();
    run.bind_subject(subject()).unwrap();
    run.bind_phase_input("archive", input(&[])).unwrap();
    let archive_id = run.phase("archive").unwrap().action_id.clone();
    assert_eq!(
        run.record_result(
            "archive",
            &actions[&archive_id],
            result("archive", 0, PhaseOutput::None)
        ),
        Err(VerificationError::NotFinished)
    );
    finish_phase(&mut run, &mut actions, "archive", 0, PhaseOutput::None);
    let archive_action = actions[&archive_id].clone();
    run.record_result(
        "archive",
        &archive_action,
        result("archive", 0, PhaseOutput::None),
    )
    .unwrap();
    assert_eq!(
        run.record_result(
            "archive",
            &archive_action,
            result("archive", 1, PhaseOutput::None)
        ),
        Err(VerificationError::Conflict)
    );
    run.bind_phase_input(
        "list",
        input(&[("archive", output_digest(&run, "archive"))]),
    )
    .unwrap();
    let list_id = run.phase("list").unwrap().action_id.clone();
    let list_action = start_action(&mut actions, &list_id, "list");
    run.record_initiation("list", started("list", 7)).unwrap();
    let universe = || PhaseOutput::Universe {
        tests: vec![listed("t", false)],
    };
    // Another phase's result, another process's receipt or another action leave the slot empty.
    assert!(matches!(
        run.record_result(
            "list",
            &list_action,
            result("archive", 0, PhaseOutput::None)
        ),
        Err(VerificationError::ActionMismatch(_))
    ));
    let mut foreign = result("list", 0, universe());
    foreign.receipt = receipt("list", 99);
    assert!(matches!(
        run.record_result("list", &list_action, foreign),
        Err(VerificationError::ActionMismatch(_))
    ));
    assert!(matches!(
        run.record_result("list", &archive_action, result("list", 0, universe())),
        Err(VerificationError::ActionMismatch(_))
    ));
    assert!(run.phase("list").unwrap().result.is_none());
    run.record_result("list", &list_action, result("list", 0, universe()))
        .unwrap();
    run.record_result("list", &list_action, result("list", 0, universe()))
        .unwrap();
    assert_eq!(run.phases.iter().filter(|p| p.result.is_some()).count(), 2);
}

#[test]
fn started_phase_without_a_runner_handle_closes_only_on_a_confirmed_gone_tree() {
    let (mut run, mut actions) = registered();
    run.bind_subject(subject()).unwrap();
    run.bind_phase_input("archive", input(&[])).unwrap();
    let action_id = run.phase("archive").unwrap().action_id.clone();
    let action = start_action(&mut actions, &action_id, "archive");
    run.record_initiation("archive", started("archive", 7))
        .unwrap();
    let mut run: VerificationRun =
        serde_json::from_slice(&serde_json::to_vec(&run).unwrap()).unwrap();
    let execution_id = run.origin.execution_id.clone();
    let seen = |tree: TreeState| TerminationObservation {
        execution_id: execution_id.clone(),
        action_id: action_id.clone(),
        phase_id: "archive".into(),
        receipt: receipt("archive", 7),
        process: process(7),
        tree,
        evidence: "process table read after restart".into(),
        observed_at: at(),
    };
    assert_eq!(
        run.reconcile_termination(&action, seen(TreeState::Alive)),
        Err(VerificationError::NotFinished)
    );
    assert_eq!(
        run.reconcile_termination(&action, seen(TreeState::Unknown)),
        Err(VerificationError::NotFinished)
    );
    assert_eq!(collect(&run, &actions), Err(VerificationError::NotFinished));
    assert_eq!(
        run.cancel(&actions, "immediate".into(), at()),
        Err(VerificationError::Started)
    );
    let mut other = seen(TreeState::Gone);
    other.receipt = receipt("archive", 8);
    other.process = process(8);
    assert!(matches!(
        run.reconcile_termination(&action, other),
        Err(VerificationError::ActionMismatch(_))
    ));
    assert!(run.phase("archive").unwrap().result.is_none());
    run.reconcile_termination(&action, seen(TreeState::Gone))
        .unwrap();
    run.reconcile_termination(&action, seen(TreeState::Gone))
        .unwrap();
    let result = run.phase("archive").unwrap().result.as_ref().unwrap();
    assert_eq!(result.record.exit_code, None);
    assert!(matches!(
        result.termination,
        Termination::Interrupted { .. }
    ));
    actions.get_mut(&action_id).unwrap().state = ActionState::Reconciled;
    assert!(matches!(
        collect(&run, &actions),
        Ok(VerificationCollection::Interrupted { phase_id, .. }) if phase_id == "archive"
    ));
}
