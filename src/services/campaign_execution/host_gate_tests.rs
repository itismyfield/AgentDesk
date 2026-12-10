use std::cell::Cell;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};

use chrono::{DateTime, Utc};
use tempfile::{TempDir, tempdir};

use super::*;
use crate::domain::campaign::candidate_seal::CandidateSeal;
use crate::domain::campaign::model::{ActionState, AttemptBinding, CampaignState, Command};
use crate::domain::campaign::verification_run::PhaseInput;
use crate::services::campaign_execution::control::{decide, test_support as domain};
use crate::services::campaign_execution::effect_envelope::{
    action_envelope, host_fences, phase_envelope, phase_launch,
};
use crate::services::campaign_execution::stage_fsm::test_support::{
    assigned, begin, execution, review_of, run_v, seal_of,
};
use crate::services::campaign_execution::verification_run::test_support as a1;

const PHASE: &str = "archive";

fn now() -> DateTime<Utc> {
    domain::now()
}

fn apply(state: &CampaignState, command: Command) -> CampaignState {
    decide(state, &domain::envelope(command)).unwrap().state
}

fn epoch(state: &CampaignState) -> u64 {
    state
        .run
        .as_ref()
        .unwrap()
        .fences
        .get("a")
        .map_or(0, |f| f.epoch)
}

// Claim, then StartPending: what the server commits before it hands a phase to its gate.
fn pending(state: &CampaignState, v: &str, consumer: &AttemptBinding) -> CampaignState {
    let advance = |state: &CampaignState, to| {
        apply(
            state,
            Command::AdvanceVerificationPhase {
                execution_id: v.into(),
                phase_id: PHASE.into(),
                consumer: Box::new(consumer.clone()),
                state: to,
            },
        )
    };
    advance(
        &advance(state, ActionState::Claimed),
        ActionState::StartPending,
    )
}

fn pending_action(state: &CampaignState, id: &str, binding: &AttemptBinding) -> CampaignState {
    let advance = |state: &CampaignState, to| {
        apply(
            state,
            Command::AdvanceAction {
                action_id: id.into(),
                binding: Box::new(binding.clone()),
                state: to,
            },
        )
    };
    advance(
        &advance(state, ActionState::Claimed),
        ActionState::StartPending,
    )
}

fn materialize(state: &mut CampaignState, v: &str, seal: &CandidateSeal, input: PhaseInput) {
    let v = state
        .run
        .as_mut()
        .unwrap()
        .verifications
        .get_mut(v)
        .unwrap();
    v.subject.bind(seal.bound_subject()).unwrap();
    v.bind_phase_input(PHASE, input).unwrap();
}

fn start_v(state: &CampaignState) -> String {
    execution(state, "work-a").start_executions[0].clone()
}

fn finish_v(state: &CampaignState) -> String {
    execution(state, "work-a").finish_executions[0].clone()
}

// Work A on node `a`: its finish V archive is materialized and StartPending under A.
fn work_pending() -> (CampaignState, AttemptBinding, CandidateSeal) {
    let (mut state, work) = assigned();
    let seal = seal_of(&state, &work);
    let finish = finish_v(&state);
    materialize(&mut state, &finish, &seal, a1::input(&[]));
    (pending(&state, &finish, &work), work, seal)
}

// A's start check passed and Review R took over node `a` at the next epoch.
fn hand_over(
    state: &CampaignState,
    work: &AttemptBinding,
    seal: &CandidateSeal,
) -> (CampaignState, AttemptBinding) {
    let mut passed = state.clone();
    run_v(&mut passed, &start_v(state), seal, 0);
    let review = review_of(work);
    (apply(&passed, begin(&passed, seal, &review)), review)
}

// Reopens after a drop. A child forked by a parallel test holds the released lock until its exec,
// so only that short Busy window is retried.
fn reopen(root: &std::path::Path, identity: &HostGate) -> Result<EffectGate, GateError> {
    for _ in 0..300 {
        match EffectGate::recover_journal(root, identity.clone(), now()) {
            Err(GateError::Busy) => std::thread::sleep(std::time::Duration::from_millis(10)),
            other => return other,
        }
    }
    Err(GateError::Busy)
}

fn open(dir: &TempDir, identity: &HostGate) -> EffectGate {
    reopen(dir.path(), identity).unwrap()
}

// The host applies node `a`'s fence and the run fence exactly as the server holds them now.
fn sync(gate: &mut EffectGate, state: &CampaignState) -> FenceReport {
    let (run, node) = host_fences(state, "a").unwrap();
    gate.apply_node_fence(node).unwrap();
    gate.apply_run_fence(run).unwrap()
}

fn process(nonce: &str) -> ProcessIdentity {
    ProcessIdentity {
        host: "remote".into(),
        pid: 4242,
        process_group: Some(4242),
        started_at: now(),
        nonce: nonce.into(),
    }
}

// Stands in for the real start and counts how many effects actually began.
fn admit(gate: &mut EffectGate, envelope: &EffectEnvelope, calls: &Cell<u32>) -> Initiation {
    gate.admit_and_initiate(envelope, now(), |nonce| {
        calls.set(calls.get() + 1);
        Ok(Initiated::Started {
            receipt: format!("receipt-{nonce}"),
            process: Some(process(nonce)),
            handle: (),
        })
    })
    .unwrap()
    .initiation
}

fn receipt_of(initiation: &Initiation) -> String {
    match initiation {
        Initiation::Started { receipt, .. } => receipt.clone(),
        other => panic!("expected a start, got {other:?}"),
    }
}

fn refusal(initiation: &Initiation) -> Option<GateRefusal> {
    match initiation {
        Initiation::NotSent { reason, .. } => Some(*reason),
        _ => None,
    }
}

#[test]
fn handover_keeps_one_effect_and_a_stale_holder_does_not_cancel_it() {
    let (state, work, seal) = work_pending();
    let finish = finish_v(&state);
    let from_a = phase_envelope(&state, &finish, PHASE, &work).unwrap();
    let (handed, review) = hand_over(&state, &work, &seal);
    let from_r = phase_envelope(&handed, &finish, PHASE, &review).unwrap();
    // Same action, payload and nonce; only the holder differs.
    assert_eq!(from_a.identity(), from_r.identity());
    assert_eq!(from_a.execution_nonce, from_r.execution_nonce);
    assert_ne!(from_a.authority, from_r.authority);
    let mut foreign = from_r.clone();
    foreign.authority = EffectAuthority::CurrentAttempt {
        attempt_id: review.attempt_id.clone(),
        binding_digest: "review-binding".into(),
        node_epoch: epoch(&handed),
        run_control_version: 1,
    };

    // A's start passed the gate before the handover: R gets that receipt, nothing starts again.
    let (dir, calls) = (tempdir().unwrap(), Cell::new(0));
    let mut gate = open(&dir, &from_a.target_host_gate);
    sync(&mut gate, &state);
    let receipt = receipt_of(&admit(&mut gate, &from_a, &calls));
    sync(&mut gate, &handed);
    assert_eq!(receipt_of(&admit(&mut gate, &from_r, &calls)), receipt);
    assert_eq!(calls.get(), 1);

    // A's request arrives only after the handover: it is stale, and R still starts the phase once.
    let (dir, calls) = (tempdir().unwrap(), Cell::new(0));
    let mut gate = open(&dir, &from_a.target_host_gate);
    sync(&mut gate, &state);
    let behind = gate.admit_and_initiate(&from_r, now(), |_| -> io::Result<Initiated<()>> {
        unreachable!("R starts nothing before its epoch is applied")
    });
    assert_eq!(behind.err(), Some(GateError::FenceBehind));
    sync(&mut gate, &handed);
    assert_eq!(
        refusal(&admit(&mut gate, &from_a, &calls)),
        Some(GateRefusal::StaleAuthority)
    );
    assert!(gate.entry(&from_a.action_id).is_none());
    // An authority resolved for another holder never starts this effect, even at the current epoch.
    let refused = gate.admit_and_initiate(&foreign, now(), |_| -> io::Result<Initiated<()>> {
        unreachable!("an authority for another holder starts nothing")
    });
    assert!(matches!(refused, Err(GateError::Conflict(_))));
    let receipt = receipt_of(&admit(&mut gate, &from_r, &calls));
    assert_eq!(receipt_of(&admit(&mut gate, &from_a, &calls)), receipt);
    assert_eq!(calls.get(), 1);
}

#[test]
fn a_start_lost_in_a_crash_stays_indeterminate_until_directly_resolved() {
    let (state, work, _) = work_pending();
    let request = phase_envelope(&state, &finish_v(&state), PHASE, &work).unwrap();
    let dir = tempdir().unwrap();
    let mut gate = open(&dir, &request.target_host_gate);
    sync(&mut gate, &state);
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        gate.admit_and_initiate(&request, now(), |_| -> io::Result<Initiated<()>> {
            panic!("host died between the spawn and its receipt")
        })
    }));
    assert!(crashed.is_err());
    drop(gate);

    let mut gate = open(&dir, &request.target_host_gate);
    let calls = Cell::new(0);
    let lost = admit(&mut gate, &request, &calls);
    let Initiation::Indeterminate { initiation_id, .. } = &lost else {
        panic!("expected an indeterminate start, got {lost:?}");
    };
    assert_eq!(calls.get(), 0);
    assert_eq!(
        gate.recovery_snapshot(|_| TreeState::Gone, now()),
        vec![Recovered::Indeterminate {
            action_id: request.action_id.clone(),
            initiation_id: initiation_id.clone(),
            evidence: "host restarted before the initiation receipt was recorded".into(),
        }]
    );
    // A missing process proves nothing for a local phase; a found start must carry its nonce.
    let nonce = request.execution_nonce.clone();
    let no_record = |nonce: &str| Resolution::TargetHasNoRecord {
        nonce: nonce.into(),
        evidence: "no process carries the nonce".into(),
    };
    let found = |nonce: &str| Resolution::Started {
        receipt: format!("receipt-{nonce}"),
        process: Some(process(nonce)),
    };
    for (id, resolution) in [
        (initiation_id.as_str(), no_record(&nonce)),
        (initiation_id.as_str(), found("another-start")),
        ("older#0", found(&nonce)),
    ] {
        assert!(
            gate.resolve_indeterminate(&request.action_id, id, resolution, now())
                .is_err()
        );
    }
    gate.resolve_indeterminate(&request.action_id, initiation_id, found(&nonce), now())
        .unwrap();
    assert_eq!(
        receipt_of(&admit(&mut gate, &request, &calls)),
        format!("receipt-{nonce}")
    );
    assert_eq!(calls.get(), 0);

    // A remote effect whose target holds no record of this nonce is proven unstarted and runs once.
    let (dir, calls) = (tempdir().unwrap(), Cell::new(0));
    let state = pending_action(&state, "launch-work-a", &work);
    let launch = action_envelope(&state, "launch-work-a", &work, "launch".into()).unwrap();
    let mut gate = open(&dir, &launch.target_host_gate);
    sync(&mut gate, &state);
    let _ = catch_unwind(AssertUnwindSafe(|| {
        gate.admit_and_initiate(&launch, now(), |_| -> io::Result<Initiated<()>> {
            panic!("host died after sending the launch")
        })
    }));
    drop(gate);
    let mut gate = open(&dir, &launch.target_host_gate);
    let Initiation::Indeterminate { initiation_id, .. } = admit(&mut gate, &launch, &calls) else {
        panic!("expected an indeterminate launch");
    };
    let id = &launch.action_id;
    assert!(
        gate.resolve_indeterminate(id, &initiation_id, no_record("other"), now())
            .is_err()
    );
    let proof = no_record(&launch.execution_nonce);
    gate.resolve_indeterminate(id, &initiation_id, proof, now())
        .unwrap();
    receipt_of(&admit(&mut gate, &launch, &calls));
    assert_eq!(calls.get(), 1);
}

#[test]
fn an_initiator_error_without_proof_leaves_the_start_indeterminate() {
    let (state, work, _) = work_pending();
    let request = phase_envelope(&state, &finish_v(&state), PHASE, &work).unwrap();
    let (dir, effects) = (tempdir().unwrap(), Cell::new(0));
    let mut gate = open(&dir, &request.target_host_gate);
    sync(&mut gate, &state);
    let failed = gate.admit_and_initiate(&request, now(), |_| -> io::Result<Initiated<()>> {
        effects.set(effects.get() + 1);
        Err(io::Error::other("response lost after the request was sent"))
    });
    assert!(matches!(
        failed.unwrap().initiation,
        Initiation::Indeterminate { .. }
    ));
    assert!(matches!(
        admit(&mut gate, &request, &effects),
        Initiation::Indeterminate { .. }
    ));
    assert_eq!(effects.get(), 1);
}

#[test]
fn recovery_offers_only_recovered_effects_and_kept_results_until_delivered() {
    let (state, work, _) = work_pending();
    let request = phase_envelope(&state, &finish_v(&state), PHASE, &work).unwrap();
    let (dir, calls) = (tempdir().unwrap(), Cell::new(0));
    let mut gate = open(&dir, &request.target_host_gate);
    sync(&mut gate, &state);
    let receipt = receipt_of(&admit(&mut gate, &request, &calls));
    // This instance holds the handle for what it started: there is nothing to recover.
    assert!(
        gate.recovery_snapshot(|_| TreeState::Gone, now())
            .is_empty()
    );
    let result = serde_json::json!({"exit": 0});
    gate.record_finished(&request.action_id, &receipt, result.clone(), now())
        .unwrap();
    drop(gate);

    // The host died before the server took the result: recovery offers it until delivered.
    let mut gate = open(&dir, &request.target_host_gate);
    let kept = Recovered::Finished {
        action_id: request.action_id.clone(),
        receipt: receipt.clone(),
        result,
    };
    assert_eq!(
        gate.recovery_snapshot(|_| TreeState::Alive, now()),
        vec![kept]
    );
    assert_eq!(receipt_of(&admit(&mut gate, &request, &calls)), receipt);
    gate.mark_delivered(&request.action_id, now()).unwrap();
    assert!(
        gate.recovery_snapshot(|_| TreeState::Alive, now())
            .is_empty()
    );
    drop(gate);
    let gate = open(&dir, &request.target_host_gate);
    assert!(
        gate.recovery_snapshot(|_| TreeState::Alive, now())
            .is_empty()
    );
    assert_eq!(calls.get(), 1);
}

#[cfg(unix)]
#[test]
fn a_phase_runs_only_the_input_and_host_its_payload_was_approved_for() {
    use crate::domain::campaign::verification_run::CommandSpec;

    let dir = tempdir().unwrap();
    let marker = dir.path().join("spawned");
    let command = |program: &str, argv: Vec<String>| PhaseInput {
        checkout_path: dir.path().to_string_lossy().into_owned(),
        command: CommandSpec {
            program: program.into(),
            argv,
            cwd: dir.path().to_string_lossy().into_owned(),
            env_identity: Default::default(),
        },
        ..a1::input(&[])
    };
    let (mut state, work) = assigned();
    let seal = seal_of(&state, &work);
    let finish = finish_v(&state);
    materialize(&mut state, &finish, &seal, command("true", vec![]));
    let state = pending(&state, &finish, &work);
    let approved = phase_launch(&state, &finish, PHASE, &work).unwrap();
    let mut gate = reopen(
        &dir.path().join("gate"),
        &approved.envelope().target_host_gate,
    )
    .unwrap();
    sync(&mut gate, &state);
    let ctx = |host| LaunchContext {
        check_id: "another-check",
        log_dir: dir.path(),
        host,
        now: now(),
        handoff: None,
        nonce: String::new(),
    };
    let other = command(
        "sh",
        vec!["-c".into(), format!("touch '{}'", marker.display())],
    );
    let swapped = [
        BoundInput::new(other.clone()).unwrap(),
        BoundInput {
            input: other,
            digest: approved.input.digest.clone(),
        },
    ];
    for input in swapped {
        let forged = VerifiedPhaseLaunch {
            envelope: approved.envelope().clone(),
            input,
        };
        let refused = start_phase(&mut gate, &forged, &[], ctx("remote"));
        assert!(matches!(refused, Err(GateError::Conflict(_))));
    }
    let elsewhere = start_phase(&mut gate, &approved, &[], ctx("elsewhere"));
    assert!(matches!(elsewhere, Err(GateError::Conflict(_))));
    assert!(gate.entry(&approved.envelope().action_id).is_none());
    let started = start_phase(&mut gate, &approved, &[], ctx("remote")).unwrap();
    assert!(matches!(
        started.initiation,
        PhaseInitiation::Started { .. }
    ));
    let _ = started
        .running
        .unwrap()
        .wait(std::time::Duration::from_secs(20), now());
    assert!(!marker.exists());
}

#[test]
fn only_the_exact_incarnation_and_a_single_writer_start_effects() {
    let (mut state, work, seal) = work_pending();
    let start = start_v(&state);
    materialize(&mut state, &start, &seal, a1::input(&[]));
    let state = pending(&state, &start, &work);
    let first = phase_envelope(&state, &finish_v(&state), PHASE, &work).unwrap();
    let second = phase_envelope(&state, &start, PHASE, &work).unwrap();
    let home = first.target_host_gate.clone();
    let (dir, calls) = (tempdir().unwrap(), Cell::new(0));
    let mut gate = open(&dir, &home);
    sync(&mut gate, &state);
    // Another V's authority, or another phase of the same V, never stands for this action.
    let mut borrowed = first.clone();
    borrowed.authority = second.authority.clone();
    let mut other_phase = first.clone();
    other_phase.phase.as_mut().unwrap().phase_id = "list".into();
    for forged in [borrowed, other_phase] {
        let refused = gate.admit_and_initiate(&forged, now(), |_| -> io::Result<Initiated<()>> {
            unreachable!("an authority for another effect starts nothing")
        });
        assert!(matches!(refused, Err(GateError::Conflict(_))));
    }
    let receipt = receipt_of(&admit(&mut gate, &first, &calls));
    assert_eq!(
        EffectGate::recover_journal(dir.path(), home.clone(), now()).err(),
        Some(GateError::Busy)
    );
    drop(gate);

    // After a reboot the gate answers what the old incarnation started but starts nothing for it.
    let rebooted = HostGate {
        incarnation: "boot-3".into(),
        ..home.clone()
    };
    let mut gate = open(&dir, &rebooted);
    assert_eq!(receipt_of(&admit(&mut gate, &first, &calls)), receipt);
    let wrong = gate.admit_and_initiate(&second, now(), |_| -> io::Result<Initiated<()>> {
        unreachable!("no start for another incarnation")
    });
    assert!(matches!(wrong, Err(GateError::WrongHost(_))));
    assert_eq!(calls.get(), 1);
    drop(gate);
    let elsewhere = HostGate {
        host: "macbook".into(),
        ..home
    };
    assert!(matches!(
        reopen(dir.path(), &elsewhere),
        Err(GateError::WrongHost(_))
    ));
}
