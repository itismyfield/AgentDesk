use super::test_support::{binding, envelope, running, step, stop, with_action};
use super::*;

#[cfg(test)]
fn error(state: &CampaignState, command: Command, expected: RejectionCode) {
    assert_eq!(
        decide(state, &envelope(command)).unwrap_err().code,
        expected
    );
}

#[cfg(test)]
fn observe(state: &CampaignState, observation: ActionObservation) -> CampaignState {
    step(
        state,
        Command::ObserveAction {
            action_id: "action".into(),
            binding: Box::new(binding(state)),
            observation,
        },
    )
}

#[cfg(test)]
fn acknowledge(state: &CampaignState) -> CampaignState {
    let run = state.run.as_ref().unwrap();
    let target = run.actions["action"].target.clone();
    step(
        state,
        Command::AcknowledgeFence {
            expected_run: run.id.clone(),
            target,
            control_version: run.control_version,
        },
    )
}

#[test]
fn restored_action_without_sessions_requires_exact_fence_and_initiation_classification() {
    let mut original = with_action(ActionState::StartPending, false);
    original
        .run
        .as_mut()
        .unwrap()
        .actions
        .get_mut("action")
        .unwrap()
        .target
        .gate = "effect-gate".into();
    let restored: CampaignState =
        serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
    let requested = stop(&restored, StopMode::FinishStage);
    let run = requested.run.as_ref().unwrap();
    assert!(run.sessions.is_empty());
    assert_eq!(run.control_version, 2);
    assert_eq!(run.attempts["attempt"].binding.control_version, 1);
    assert!(
        run.stop
            .as_ref()
            .unwrap()
            .targets
            .contains(&run.actions["action"].target)
    );
    assert!(
        run.stop
            .as_ref()
            .unwrap()
            .targets
            .contains(&binding(&requested).session.gate)
    );
    assert!(run.stop.as_ref().unwrap().confirmed_event.is_none());
    error(
        &requested,
        Command::ConfirmStopFence,
        RejectionCode::FenceIncomplete,
    );
    error(
        &requested,
        Command::AcknowledgeFence {
            expected_run: run.id.clone(),
            target: run.actions["action"].target.clone(),
            control_version: 2,
        },
        RejectionCode::UnreconciledActions,
    );
    let mut ack_only = requested.clone();
    ack_only
        .run
        .as_mut()
        .unwrap()
        .stop
        .as_mut()
        .unwrap()
        .acknowledgements
        .extend(
            run.stop
                .as_ref()
                .unwrap()
                .targets
                .iter()
                .map(|target| FenceAcknowledgement {
                    target: target.clone(),
                    control_version: 2,
                }),
        );
    error(
        &ack_only,
        Command::ConfirmStopFence,
        RejectionCode::UnreconciledActions,
    );
    let classified = observe(
        &requested,
        ActionObservation::NotStarted {
            evidence: "gate journal: absent".into(),
        },
    );
    assert_eq!(
        classified.run.as_ref().unwrap().attempts["attempt"].outcome,
        Some(AttemptOutcome::UserInterrupted)
    );
    error(
        &classified,
        Command::ConfirmStopped,
        RejectionCode::FenceIncomplete,
    );
    let acknowledged = acknowledge(&classified);
    error(
        &acknowledged,
        Command::ConfirmStopFence,
        RejectionCode::FenceIncomplete,
    );
    let acknowledged = step(
        &acknowledged,
        Command::AcknowledgeFence {
            expected_run: binding(&classified).run_id,
            target: binding(&classified).session.gate,
            control_version: 2,
        },
    );
    let fenced = step(&acknowledged, Command::ConfirmStopFence);
    assert_eq!(fenced.control, CampaignControl::Stopping);
    assert!(
        fenced
            .run
            .as_ref()
            .unwrap()
            .stop
            .as_ref()
            .unwrap()
            .confirmed_event
            .is_some()
    );
    let stopped = step(&fenced, Command::ConfirmStopped);
    assert_eq!(stopped.control, CampaignControl::Stopped);
    assert!(edit_guard(&stopped).is_ok());
}

#[test]
fn receipt_replay_and_body_conflict_precede_stale_checks_and_emit_no_events() {
    let state = running();
    let command = envelope(Command::RequestStop {
        expected_revision: 1,
        expected_run: "run".into(),
        mode: StopMode::Immediate,
    });
    let decision = decide_with_receipt(&state, &command, None).unwrap();
    let receipt = Receipt {
        fingerprint: command_fingerprint(&command.command).unwrap(),
        result: Ok(decision.result.clone()),
    };
    let mut newer = decision.state.clone();
    newer.definition_revision += 1;
    newer.event_sequence += 100;
    newer.run.as_mut().unwrap().id = "another-run".into();
    let mut retry = command.clone();
    retry.observed_at += chrono::Duration::seconds(10);
    let replay = decide_with_receipt(&newer, &retry, Some(&receipt)).unwrap();
    assert_eq!(replay.result, decision.result);
    assert_eq!(replay.state, newer);
    assert!(replay.events.is_empty());
    retry.command = Command::RequestStop {
        expected_revision: 1,
        expected_run: "run".into(),
        mode: StopMode::FinishStage,
    };
    assert_eq!(
        decide_with_receipt(&newer, &retry, Some(&receipt))
            .unwrap_err()
            .code,
        RejectionCode::IdempotencyConflict
    );
    let rejected = Receipt {
        fingerprint: receipt.fingerprint,
        result: Err(Rejection::new(RejectionCode::InvalidState)),
    };
    assert_eq!(
        decide_with_receipt(&newer, &command, Some(&rejected))
            .unwrap_err()
            .code,
        RejectionCode::InvalidState
    );
}

#[test]
fn fence_ack_rejects_other_run_with_same_gate_and_version_before_state_changes() {
    let state = stop(
        &with_action(ActionState::Started, true),
        StopMode::Immediate,
    );
    let run = state.run.as_ref().unwrap();
    let target = run.actions["action"].target.clone();
    let command = envelope(Command::AcknowledgeFence {
        expected_run: "previous-run".into(),
        target: target.clone(),
        control_version: run.control_version,
    });
    let encoded = serde_json::to_vec(&command).unwrap();
    let restored: CommandEnvelope = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(restored, command);
    let before = state.clone();
    assert_eq!(
        decide(&state, &restored).unwrap_err().code,
        RejectionCode::StaleRun
    );
    assert_eq!(state, before);
    assert!(run.stop.as_ref().unwrap().acknowledgements.is_empty());
    error(
        &state,
        Command::ConfirmStopFence,
        RejectionCode::FenceIncomplete,
    );
    let accepted = decide(
        &state,
        &envelope(Command::AcknowledgeFence {
            expected_run: run.id.clone(),
            target: target.clone(),
            control_version: run.control_version,
        }),
    )
    .unwrap();
    assert_eq!(accepted.events.len(), 1);
    assert_eq!(
        accepted.events[0].kind,
        EventKind::FenceAcknowledged { target }
    );
    assert_eq!(accepted.state.event_sequence, state.event_sequence + 1);
    assert_eq!(
        accepted
            .state
            .run
            .as_ref()
            .unwrap()
            .stop
            .as_ref()
            .unwrap()
            .acknowledgements
            .len(),
        1
    );
    let confirmed = step(&accepted.state, Command::ConfirmStopFence);
    assert!(
        confirmed
            .run
            .as_ref()
            .unwrap()
            .stop
            .as_ref()
            .unwrap()
            .confirmed_event
            .is_some()
    );
}
