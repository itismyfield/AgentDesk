use serde_json::json;

use super::*;
use crate::domain::campaign::{definition, evidence_gate::StageAssessment};
use crate::services::campaign_execution::{
    control::{decide, test_support as domain},
    stage_fsm::test_support as fsm,
};

pub(crate) fn step(state: &CampaignState, command: Command) -> CampaignState {
    domain::step(state, command)
}

fn refused(state: &CampaignState, command: Command) -> Rejection {
    decide(state, &domain::envelope(command)).unwrap_err()
}

fn unchanged(state: &CampaignState, command: Command) {
    let decision = decide(state, &domain::envelope(command)).unwrap();
    assert!(decision.events.is_empty());
    assert_eq!(&decision.state, state);
}

pub(crate) fn epoch(state: &CampaignState, node: &str) -> u64 {
    let run = state.run.as_ref().unwrap();
    run.fences.get(node).map_or(0, |f| f.epoch)
}

pub(crate) fn started() -> CampaignState {
    let run = Command::BeginRun {
        expected_revision: 1,
        run_id: "run".into(),
    };
    step(&domain::prepared(), run)
}

fn launch_id(binding: &AttemptBinding) -> String {
    format!("launch-{}", binding.attempt_id)
}

// The attempt's launch goes through its gate and its session is observed alive.
pub(crate) fn launched(state: &CampaignState, binding: &AttemptBinding) -> CampaignState {
    let mut state = state.clone();
    for phase in [ActionState::Claimed, ActionState::StartPending] {
        let advance = Command::AdvanceAction {
            action_id: launch_id(binding),
            binding: Box::new(binding.clone()),
            state: phase,
        };
        state = step(&state, advance);
    }
    let receipt = "effect-1".into();
    let state = observed(&state, binding, ActionObservation::Started { receipt });
    let observation = SessionObservation::Alive {
        observed_at: domain::now(),
    };
    session(&state, binding, observation)
}

fn observed(
    state: &CampaignState,
    binding: &AttemptBinding,
    observation: ActionObservation,
) -> CampaignState {
    let observe = Command::ObserveAction {
        action_id: launch_id(binding),
        binding: Box::new(binding.clone()),
        observation,
    };
    step(state, observe)
}

fn session(
    state: &CampaignState,
    binding: &AttemptBinding,
    observation: SessionObservation,
) -> CampaignState {
    let identity = binding.session.clone();
    let observe = Command::ObserveSession {
        identity,
        observation,
    };
    step(state, observe)
}

// The launch effect is reconciled and the exact session is observed gone.
pub(crate) fn closed(state: &CampaignState, binding: &AttemptBinding) -> CampaignState {
    let evidence = "session ended".into();
    let state = observed(state, binding, ActionObservation::Reconciled { evidence });
    let observation = SessionObservation::Gone {
        observed_at: domain::now(),
        evidence: "reachable host: exact process absent".into(),
    };
    session(&state, binding, observation)
}

pub(crate) fn assigned(state: &CampaignState, work: &AttemptBinding) -> CampaignState {
    let state = step(state, fsm::assign(work, fsm::assignment(work)));
    launched(&state, work)
}

// The Work's output is sealed and its start check passed, as the seal command and V runner record.
pub(crate) fn sealed(
    state: &CampaignState,
    work: &AttemptBinding,
) -> (CampaignState, CandidateSeal) {
    let mut state = state.clone();
    let seal = fsm::seal_of(&state, work);
    let seals = &mut state.run.as_mut().unwrap().seals;
    seals.insert(work.attempt_id.clone(), seal.clone());
    let start = fsm::execution(&state, &work.attempt_id).start_executions[0].clone();
    fsm::run_v(&mut state, &start, &seal, 0);
    (state, seal)
}

pub(crate) fn in_review(
    state: &CampaignState,
    work: &AttemptBinding,
    seal: &CandidateSeal,
) -> (CampaignState, AttemptBinding) {
    let review = fsm::review_of(work);
    let state = step(state, fsm::begin(state, seal, &review));
    (launched(&state, &review), review)
}

// The finish check and the review pass, and both sessions end.
pub(crate) fn reviewed(
    state: &CampaignState,
    work: &AttemptBinding,
    review: &AttemptBinding,
    seal: &CandidateSeal,
) -> CampaignState {
    let mut state = state.clone();
    let finish = fsm::execution(&state, &work.attempt_id).finish_executions[0].clone();
    fsm::run_v(&mut state, &finish, seal, 0);
    let clean = Some(StageAssessment::pass(vec!["review".into()]));
    let state = step(&state, fsm::accept(&state, &review.attempt_id, clean));
    closed(&closed(&state, work), review)
}

// Node `a` reviewed and waiting at the Landing door, from a fresh run.
pub(crate) fn at_landing(state: &CampaignState) -> CampaignState {
    let work = fsm::work("a", "work-a");
    let (state, seal) = sealed(&assigned(state, &work), &work);
    let (state, review) = in_review(&state, &work, &seal);
    reviewed(&state, &work, &review, &seal)
}

pub(crate) fn landing(
    state: &CampaignState,
    command: fn(String, String, u64) -> Command,
) -> Command {
    command("run".into(), "a".into(), epoch(state, "a"))
}

pub(crate) fn begin_landing(expected_run: String, node_id: String, expected_epoch: u64) -> Command {
    Command::BeginLanding {
        expected_run,
        node_id,
        expected_epoch,
    }
}

pub(crate) fn complete(expected_run: String, node_id: String, expected_epoch: u64) -> Command {
    Command::CompleteNode {
        expected_run,
        node_id,
        expected_epoch,
    }
}

// The main, acceptance and current-evidence facts the later landing stages record.
pub(crate) fn confirm(state: &mut CampaignState, node: &str) {
    let node = state.nodes.get_mut(node).unwrap();
    node.main_integrated = true;
    node.acceptance_complete = true;
    node.evidence_current = true;
}

// The run stopped immediately and came to rest: effects reconciled, fences confirmed.
pub(crate) fn stopped(state: &CampaignState, live: &[&AttemptBinding]) -> CampaignState {
    let mut state = domain::stop(state, StopMode::Immediate);
    for binding in live {
        state = closed(&state, binding);
    }
    let run = state.run.as_ref().unwrap();
    let (run_id, version) = (run.id.clone(), run.control_version);
    for target in run.stop.as_ref().unwrap().targets.clone() {
        let acknowledge = Command::AcknowledgeFence {
            expected_run: run_id.clone(),
            target,
            control_version: version,
        };
        state = step(&state, acknowledge);
    }
    step(
        &step(&state, Command::ConfirmStopFence),
        Command::ConfirmStopped,
    )
}

pub(crate) fn resume(state: &CampaignState) -> Command {
    Command::ResumeRun {
        expected_revision: state.definition_revision,
        expected_run: "run".into(),
    }
}

#[test]
fn a_node_runs_from_start_to_success_and_each_step_takes_effect_once() {
    let started = started();
    let run = started.run.as_ref().unwrap();
    assert_eq!(
        (started.control, run.control_version),
        (CampaignControl::Running, 1)
    );
    assert_eq!(started.nodes["a"].stage, Stage::Requirements);
    let again = |run_id: &str| Command::BeginRun {
        expected_revision: 1,
        run_id: run_id.into(),
    };
    unchanged(&started, again("run"));
    assert_eq!(
        refused(&started, again("other")).code,
        RejectionCode::AlreadyExists
    );
    // A dependent node cannot take its first Work before its predecessor is on main.
    let dependent = fsm::work("b", "work-b");
    let early = refused(
        &started,
        fsm::assign(&dependent, fsm::assignment(&dependent)),
    );
    assert_eq!(early.target.as_deref(), Some("predecessor:a"));

    let waiting = at_landing(&started);
    let node = &waiting.nodes["a"];
    assert_eq!(
        (node.stage, node.disposition),
        (Stage::Landing, NodeDisposition::Pending)
    );
    let early = refused(&waiting, landing(&waiting, complete));
    assert_eq!(early.code, RejectionCode::InvalidState);
    // A candidate reviewed under requirements that were edited since is not admitted.
    let mut input = serde_json::to_value(waiting.definition.input()).unwrap();
    input["nodes"][0]["acceptance"][0]["description"] = json!("Prove A again");
    let mut edited = waiting.clone();
    edited.definition =
        definition::validate_definition(serde_json::from_value(input).unwrap()).unwrap();
    let stale = refused(&edited, landing(&edited, begin_landing));
    assert_eq!(stale.code, RejectionCode::StaleBinding);
    // A run saved before the reviewed candidate was recorded still loads and is not admitted.
    let old = json!({"epoch": epoch(&waiting, "a"), "interruption": null, "counted_failure": null});
    let mut restored = waiting.clone();
    let fences = &mut restored.run.as_mut().unwrap().fences;
    fences.insert("a".into(), serde_json::from_value(old).unwrap());
    let unknown = refused(&restored, landing(&restored, begin_landing));
    assert_eq!(unknown.code, RejectionCode::StaleBinding);
    let admitted = step(&waiting, landing(&waiting, begin_landing));
    assert_eq!(admitted.nodes["a"].disposition, NodeDisposition::Assigned);
    assert_eq!(epoch(&admitted, "a"), epoch(&waiting, "a") + 1);
    unchanged(&admitted, landing(&waiting, begin_landing));

    // Completion needs every recorded fact and nothing of the node left open.
    for missing in 0..3 {
        let mut partial = admitted.clone();
        confirm(&mut partial, "a");
        let node = partial.nodes.get_mut("a").unwrap();
        match missing {
            0 => node.main_integrated = false,
            1 => node.acceptance_complete = false,
            _ => node.evidence_current = false,
        }
        let rejection = refused(&partial, landing(&partial, complete));
        assert_eq!(rejection.code, RejectionCode::GateNotPassed, "{missing}");
    }
    let mut confirmed = admitted.clone();
    confirm(&mut confirmed, "a");
    let mut live = confirmed.clone();
    let sessions = &mut live.run.as_mut().unwrap().sessions;
    sessions[0].observation = SessionObservation::Alive {
        observed_at: domain::now(),
    };
    let rejection = refused(&live, landing(&live, complete));
    assert_eq!(rejection.code, RejectionCode::UnreconciledActions);

    let done = step(&confirmed, landing(&confirmed, complete));
    let node = &done.nodes["a"];
    assert_eq!(
        (node.stage, node.disposition),
        (Stage::Complete, NodeDisposition::Complete)
    );
    assert_eq!(done.control, CampaignControl::Running);
    unchanged(&done, landing(&confirmed, complete));
    // The run succeeds with its last node only.
    let mut last = confirmed.clone();
    for other in ["b", "c"] {
        last.nodes.get_mut(other).unwrap().stage = Stage::Complete;
    }
    let succeeded = step(&last, landing(&last, complete));
    assert_eq!(succeeded.control, CampaignControl::Succeeded);
}
