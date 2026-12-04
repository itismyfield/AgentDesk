use super::*;
use crate::services::campaign_execution::{
    control::{decide, test_support as domain},
    lifecycle::tests as life,
    stage_fsm::test_support as fsm,
};

fn resumed_with_new_predecessor() -> CampaignState {
    let running = life::started();
    let work = fsm::work("a", "original-work");
    let assigned = life::step(&running, fsm::assign(&work, fsm::assignment(&work)));
    let stopped = life::stopped(&assigned, &[]);
    let mut definition = stopped.definition.input().clone();
    definition.nodes[0].dependencies.push("c".into());
    let edited = life::step(
        &stopped,
        Command::EditDefinition {
            expected_revision: stopped.definition_revision,
            definition,
            change: None,
        },
    );
    let resumed = life::step(&edited, life::resume(&edited));
    assert_eq!(resumed.nodes["a"].stage, Stage::Implementation);
    resumed
}

#[test]
fn resumed_work_admission_waits_for_a_new_predecessor() {
    let mut resumed = resumed_with_new_predecessor();
    let mut work = fsm::work("a", "resumed-work");
    work.control_version = resumed.run.as_ref().unwrap().control_version;
    let command = fsm::assign(&work, fsm::assignment(&work));
    let Err(rejection) = decide(&resumed, &domain::envelope(command.clone())) else {
        panic!("Work was admitted before its new predecessor reached main");
    };
    assert_eq!(rejection.code, RejectionCode::GateNotPassed);
    assert_eq!(rejection.target.as_deref(), Some("predecessor:c"));

    resumed.nodes.get_mut("c").unwrap().main_integrated = true;
    let assigned = life::step(&resumed, command);
    assert_eq!(assigned.nodes["a"].current_attempt, Some(work.attempt_id));
}
