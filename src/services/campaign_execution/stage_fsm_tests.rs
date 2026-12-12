use super::test_support::{apply, assign, assigned, assignment, decided, interrupt, launch, work};
use super::*;

fn refused(state: &CampaignState, command: Command) -> RejectionCode {
    decided(state, command).unwrap_err().code
}

fn action(state: &CampaignState, id: &str) -> ActionState {
    state.run.as_ref().unwrap().actions[id].state
}

#[test]
fn current_run_borrows_the_assigned_run_or_rejects_a_missing_run() {
    let (mut state, _) = assigned();
    let run = current_run(&state).unwrap();
    assert!(std::ptr::eq(run, state.run.as_ref().unwrap()));
    state.run = None;
    assert_eq!(
        current_run(&state),
        Err(Rejection::new(RejectionCode::StaleRun))
    );
}

#[test]
fn interrupted_node_gets_no_new_general_action_but_late_facts_still_land() {
    let (mut state, work_a) = assigned();
    let other = work("c", "work-c");
    state = apply(&state, assign(&other, assignment(&other)));
    let run = state.run.as_mut().unwrap();
    run.attempts.get_mut("work-c").unwrap().started = true;
    // The launch was already in flight when the node was interrupted.
    run.actions.get_mut("launch-work-a").unwrap().state = ActionState::StartPending;
    let interrupted = apply(&state, interrupt(&state, "a", &work_a.session));
    let general = |binding: &AttemptBinding, id: &str, kind: ActionKind| {
        let mut action = launch(binding);
        action.id = id.into();
        action.kind = kind;
        Command::PlanAction {
            action: Box::new(action),
        }
    };
    for kind in [ActionKind::Launch, ActionKind::DeliverStage] {
        assert_eq!(
            refused(&interrupted, general(&work_a, "again-a", kind)),
            RejectionCode::StaleFence
        );
    }
    let mut pending = interrupted.clone();
    let mut planned = launch(&work_a);
    planned.id = "planned-a".into();
    planned.kind = ActionKind::DeliverStage;
    let run = pending.run.as_mut().unwrap();
    run.actions.insert(planned.id.clone(), planned);
    assert_eq!(
        refused(
            &pending,
            Command::AdvanceAction {
                action_id: "planned-a".into(),
                binding: Box::new(work_a.clone()),
                state: ActionState::Claimed,
            }
        ),
        RejectionCode::StaleFence
    );
    let deliver = general(&other, "deliver-c", ActionKind::DeliverStage);
    let planned_c = apply(&interrupted, deliver);
    assert_eq!(action(&planned_c, "deliver-c"), ActionState::Planned);
    let observed = apply(
        &interrupted,
        Command::ObserveAction {
            action_id: "launch-work-a".into(),
            binding: Box::new(work_a),
            observation: ActionObservation::Started {
                receipt: "launch-receipt".into(),
            },
        },
    );
    assert_eq!(action(&observed, "launch-work-a"), ActionState::Started);
}
