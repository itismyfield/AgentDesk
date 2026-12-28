use super::*;
use Command::*;
use Refusal::*;
#[cfg(unix)]
use StoreError::Refused;

#[cfg(unix)]
#[path = "tests/evidence_contract.rs"]
mod evidence_contract;

const CHANNEL: u64 = 7;
const EPOCH: u64 = 1;

fn fresh() -> ChannelSettlement {
    ChannelSettlement::new(CHANNEL, EPOCH, Budget::default())
}

fn limited(passive: usize, debt: usize) -> ChannelSettlement {
    let budget = Budget {
        passive,
        debt,
        ..Budget::default()
    };
    ChannelSettlement::new(CHANNEL, EPOCH, budget)
}

fn id(key: &str) -> AttemptId {
    AttemptId {
        namespace: "codex".into(),
        key: key.into(),
    }
}

fn source(ordinal: u64) -> SourceId {
    SourceId {
        path: format!("/sessions/rollout-{ordinal}.jsonl"),
        ino: ordinal,
    }
}

fn handle(ordinal: u64) -> SourceHandle {
    SourceHandle {
        owner: CHANNEL,
        source: source(ordinal),
        generation: 1,
        range: [0, 1_000],
        ordinal,
    }
}

fn receipt(ordinal: u64, row: u64) -> Receipt {
    Receipt {
        source: source(ordinal),
        generation: 1,
        kind: ReceiptKind::User,
        row,
        end: row + 1,
    }
}

fn claim(file: u64, row: u64) -> Command {
    RecordReceipt(receipt(file, row))
}

fn close(ordinal: u64) -> SettlementEvent {
    SettlementEvent::CloseSource { ordinal }
}

fn release() -> Command {
    CommitControl(Control::OperatorReleased {
        row: None,
        hold_bound_notice: None,
    })
}

fn executed(row: u64) -> Command {
    CommitOutcome(Outcome {
        disposition: Disposition::Executed,
        range: Some([row, row + 1]),
    })
}

fn durable(
    settlement: &mut ChannelSettlement,
    event: SettlementEvent,
) -> Result<Option<u64>, Refusal> {
    let revision = settlement.apply(EPOCH, event)?;
    if let Some(revision) = revision {
        assert!(settlement.commit_ack(revision));
    }
    Ok(revision)
}

fn plan_for(key: &str, input: u64, hash: u64) -> SettlementEvent {
    legacy_plan(id(key), input, 1, hash, 10)
}

fn legacy_plan(
    attempt: AttemptId,
    input: u64,
    generation: u64,
    hash: u64,
    offset: u64,
) -> SettlementEvent {
    let hash = FrameHash::LegacyBlake3(hash);
    SettlementEvent::Plan {
        attribution: None,
        attempt,
        ticket: Ticket { input, generation },
        frame: Frame { hash, offset },
    }
}

fn targeted(mut event: SettlementEvent, execution: &str) -> SettlementEvent {
    if let SettlementEvent::Plan {
        attempt,
        ticket,
        attribution,
        ..
    } = &mut event
    {
        let provider = attempt.namespace.split('/').next().unwrap();
        let source =
            serde_json::json!({"message_id":ticket.input,"queued_generation":ticket.generation});
        *attribution = Some(serde_json::from_value(serde_json::json!({"key":{
            "identity":{"primary":ticket.input,"queued_generation":ticket.generation,"sources":[source]},
            "attempt":{"nonce":attempt.key,"provider":provider,"source":{"kind":"pre_source"},
            "target":{"host":"herdr_core","owner":"fixture-pane","root":"/test","execution_nonce":execution}}
        },"owning_episode":null})).unwrap());
    }
    event
}

fn on(key: &str, command: Command) -> SettlementEvent {
    SettlementEvent::Attempt {
        attempt: id(key),
        command,
    }
}

fn plan(
    settlement: &mut ChannelSettlement,
    key: &str,
    input: u64,
    hash: u64,
) -> Result<Option<u64>, Refusal> {
    durable(settlement, plan_for(key, input, hash))
}

fn run(
    settlement: &mut ChannelSettlement,
    key: &str,
    command: Command,
) -> Result<Option<u64>, Refusal> {
    durable(settlement, on(key, command))
}

fn keyed_with_receipt(settlement: &mut ChannelSettlement, key: &str, ordinal: u64, row: u64) {
    for command in [
        BindSource(handle(ordinal)),
        MarkKeyed,
        RecordReceipt(receipt(ordinal, row)),
    ] {
        run(settlement, key, command).unwrap();
    }
}

fn outcome(settlement: &ChannelSettlement, key: &str) -> Option<Outcome> {
    settlement.attempt(&id(key)).unwrap().phase.outcome()
}

#[test]
fn only_outstanding_obligations_need_native_retry() {
    let mut settlement = fresh();
    for (index, (key, terminal)) in [("unsent", MarkNotSent), ("abandoned", MarkAbandoned)]
        .into_iter()
        .enumerate()
    {
        plan(&mut settlement, key, index as u64 + 1, 42).unwrap();
        assert!(settlement.native_retry_pending());
        run(&mut settlement, key, terminal).unwrap();
        assert!(!settlement.native_retry_pending());
    }
    plan(&mut settlement, "keyed", 3, 42).unwrap();
    run(&mut settlement, "keyed", MarkKeyed).unwrap();
    assert!(settlement.native_retry_pending());
}

#[test]
fn not_sent_sibling_never_contests_the_absorbed_attempts_receipt() {
    #[cfg(unix)]
    store::mixed_hash_rival();
    let mut settlement = fresh();
    plan(&mut settlement, "a", 1, 42).unwrap();
    plan(&mut settlement, "b", 1, 42).unwrap();
    run(&mut settlement, "a", MarkNotSent).unwrap();

    keyed_with_receipt(&mut settlement, "b", 1, 20);

    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Attempt(id("b"))
    );
    assert!(settlement.committed.inputs[&1].sent());
    run(&mut settlement, "b", executed(20)).unwrap();
    for command in [MarkKeyed, executed(20)] {
        assert!(matches!(
            run(&mut settlement, "a", command),
            Err(Illegal { .. })
        ));
    }
    assert_eq!(outcome(&settlement, "a"), None);
    assert_eq!(
        outcome(&settlement, "b").unwrap().disposition,
        Disposition::Executed
    );
}

#[test]
fn duplicate_receipt_has_one_owner_and_commits_once() {
    let mut settlement = fresh();
    plan(&mut settlement, "x", 1, 1).unwrap();
    plan(&mut settlement, "y", 2, 2).unwrap();
    keyed_with_receipt(&mut settlement, "x", 1, 20);
    for cmd in [BindSource(handle(1)), MarkKeyed] {
        run(&mut settlement, "y", cmd).unwrap();
    }
    let revision = settlement.revision();

    assert_eq!(run(&mut settlement, "x", claim(1, 20)), Ok(None));
    assert_eq!(
        run(&mut settlement, "y", claim(1, 20)),
        Err(RowOwned("x".into()))
    );
    assert_eq!(settlement.revision(), revision);
    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Attempt(id("x"))
    );
    assert_eq!(
        run(&mut settlement, "x", claim(1, 21)),
        Err(ReceiptConflict)
    );
    run(&mut settlement, "x", executed(20)).unwrap();
    assert_eq!(run(&mut settlement, "x", claim(1, 20)), Ok(None));
}

#[test]
fn clear_cannot_discard_a_held_follower_of_the_current_execution() {
    let mut owner = fresh();
    let mut primary = targeted(plan_for("primary", 1, 1), "current");
    let SettlementEvent::Plan {
        attribution: Some(attr),
        ..
    } = &mut primary
    else {
        unreachable!()
    };
    let episode = serde_json::from_value(serde_json::json!({
        "user_message_id":1,"turn_nonce":"turn","generation":1
    }))
    .unwrap();
    attr.owning_episode = Some(episode);
    let primary_episode = ClearEpisode {
        attempt: id("primary"),
        episode: attr.owning_episode.clone().unwrap(),
        target: attr.key.attempt.target.clone(),
    };
    durable(&mut owner, primary).unwrap();
    run(&mut owner, "primary", MarkKeyed).unwrap();
    durable(&mut owner, targeted(plan_for("held", 2, 2), "current")).unwrap();
    let held = id("held");
    let group = owner
        .attempt(&held)
        .unwrap()
        .attribution
        .as_ref()
        .unwrap()
        .original_group();
    for command in [MarkKeyed, CommitControl(Control::Cancelled { row: None })] {
        run(&mut owner, "held", command).unwrap();
        let before = owner.attempt(&held).unwrap().clone();
        let fence = ClearFence {
            request: uuid::Uuid::new_v4(),
            epoch: EPOCH,
            revision: owner.revision(),
            episode: Some(primary_episode.clone()),
            targets: ClearTargets {
                originals: [2].into(),
                settled: [held.key.clone()].into(),
                ..Default::default()
            },
            selector: SelectorExpectation::VerifiedAbsent,
            queue: Some(
                serde_json::from_value(serde_json::json!({
                    "originals":[], "reservation":null, "retained":[group], "marker":null
                }))
                .unwrap(),
            ),
            host: None,
        };
        assert_eq!(
            durable(
                &mut owner,
                SettlementEvent::Clear(ClearEvent::Fence(Box::new(fence)))
            ),
            Err(ControlMismatch)
        );
        assert_eq!(owner.attempt(&held), Some(&before));
        assert!(owner.clear_fence().is_none());
    }
}

#[test]
fn control_and_result_race_fixes_one_outcome() {
    let mut settlement = fresh();
    for (key, n) in [("x", 1), ("y", 2), ("z", 3)] {
        durable(&mut settlement, targeted(plan_for(key, n, n), "run")).unwrap();
    }
    keyed_with_receipt(&mut settlement, "x", 1, 20);
    keyed_with_receipt(&mut settlement, "y", 2, 30);

    let cancel = CommitControl(Control::Cancelled { row: None });
    let event = on("x", cancel.clone());
    let revision = settlement.apply(EPOCH, event.clone()).unwrap().unwrap();
    assert_eq!(
        settlement.apply(EPOCH, on("x", executed(20))),
        Err(CommitPending)
    );
    assert!(settlement.commit_failed(revision));
    assert_eq!(outcome(&settlement, "x"), None);
    let retry = settlement.apply(EPOCH, event).unwrap().unwrap();
    assert!(!settlement.commit_ack(revision));
    assert!(settlement.commit_ack(retry));
    for command in [cancel, AckCleanup] {
        let result = run(&mut settlement, "x", command.clone()).unwrap();
        assert_eq!(result.is_some(), command == AckCleanup);
        assert_eq!(run(&mut settlement, "x", executed(20)), Err(OutcomeFixed));
    }
    run(&mut settlement, "y", executed(30)).unwrap();
    let release = on("y", release());
    assert_eq!(settlement.apply(EPOCH, release.clone()), Err(OutcomeFixed));
    assert_eq!(settlement.apply(EPOCH + 1, release), Err(StaleEpoch));
    keyed_with_receipt(&mut settlement, "z", 2, 29);
    let proof = |by: &str, ordinal, row| Supersession::NativeReceipt {
        by: id(by),
        receipt: receipt(ordinal, row),
    };
    let mut apply = |command| run(&mut settlement, "z", command);
    let barrier = |by| RecordBarrier(Barrier::Superseded(proof(by, 2, 30)));
    assert_eq!(apply(barrier("x")), Err(UnprovenSupersession));
    apply(barrier("y")).unwrap();
    let close = |proof, range| CommitSuperseded { proof, range };
    use Disposition::{Cancelled, Executed};
    let bare = CommitOutcome(Outcome {
        disposition: Cancelled,
        range: None,
    });
    for refused in [close(proof("x", 1, 20), None), bare] {
        assert!(matches!(apply(refused), Err(Illegal { .. })));
    }
    apply(close(proof("y", 2, 30), Some([30, 31]))).unwrap();
    for (key, expected) in [("z", Cancelled), ("x", Cancelled), ("y", Executed)] {
        assert_eq!(outcome(&settlement, key).unwrap().disposition, expected);
    }
}

#[test]
fn retired_sources_do_not_consume_active_debt_and_sparse_closure_preserves_open_proof() {
    let mut settlement = limited(0, 3);
    for ordinal in 1..=3 {
        plan(&mut settlement, &format!("s{ordinal}"), ordinal, ordinal).unwrap();
    }
    assert_eq!(plan(&mut settlement, "s4", 4, 4), Err(AdmissionHeld));
    for ordinal in 1..=3 {
        let key = format!("s{ordinal}");
        settle_to_retired(&mut settlement, &key, ordinal, 20);
    }
    plan(&mut settlement, "s4", 4, 4).unwrap();
    durable(&mut settlement, close(1)).unwrap();
    durable(&mut settlement, close(3)).unwrap();

    let seen = |settlement: &ChannelSettlement, ordinal| {
        settlement.provenance(&source(ordinal), ReceiptKind::User, 20)
    };
    assert_eq!(seen(&settlement, 1), Provenance::BelowFloor);
    assert_eq!(seen(&settlement, 2), Provenance::Attempt(id("s2")));
    assert_eq!(seen(&settlement, 3), Provenance::BelowFloor);
    assert_eq!(seen(&settlement, 9), Provenance::Unknown);

    durable(&mut settlement, close(2)).unwrap();
    assert_eq!(seen(&settlement, 2), Provenance::BelowFloor);
    assert_eq!(seen(&settlement, 3), Provenance::BelowFloor);
}

#[test]
fn a_single_open_source_admits_turn_257_after_256_terminal_turns() {
    let mut settlement = fresh();
    for input in 1..=256 {
        let key = input.to_string();
        let row = input * 2;
        plan(&mut settlement, &key, input, input).unwrap();
        settle_to_retired(&mut settlement, &key, 1, row);
    }
    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 2),
        Provenance::Attempt(id("1"))
    );
    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 512),
        Provenance::Attempt(id("256"))
    );
    plan(&mut settlement, "257", 257, 257).unwrap();
    settle_to_retired(&mut settlement, "257", 1, 514);
    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 514),
        Provenance::Attempt(id("257"))
    );
}

#[cfg(unix)]
#[test]
fn later_existing_bind_does_not_raise_initial_route_floor_above_earlier_presource() {
    use crate::domain::human_input::native_source::Source;
    use crate::services::turn_orchestrator::queued_head::v2_types::AttemptSource;

    let events = |key: &str, ordinal: u64, offset: u64, inherited: bool| {
        let attempt = id(key);
        let mut plan = targeted(
            legacy_plan(attempt.clone(), ordinal, 1, ordinal, offset),
            "run",
        );
        let SettlementEvent::Plan {
            attribution: Some(attr),
            ..
        } = &mut plan
        else {
            unreachable!()
        };
        attr.channel = Some(CHANNEL);
        let file = source(1);
        let native = Source {
            origin: Source::origin(
                serde_json::to_value(&attr.key.attempt.target).unwrap(),
                attempt.namespace.clone(),
                "session".into(),
                file.path.clone().into(),
            ),
            file: [1, file.ino],
            offset,
            binding_watermark: None,
        };
        if offset > 0 {
            attr.key.attempt.source = AttemptSource::Existing {
                session_id: native.session_id.clone(),
                transcript: file.path.clone(),
                file: native.file,
                offset,
            };
        }
        let (_, binding) =
            SourceBinding::for_source(&attempt.namespace, CHANNEL, &native, ordinal).unwrap();
        let from = inherited.then(|| SourceRelease {
            serial: 1,
            from: SourceBinding {
                channel: CHANNEL + 1,
                start: 0,
                ..binding.clone()
            },
            to: binding.clone(),
            to_attempt: attempt.clone(),
            through: 128,
            digest: "0".repeat(64),
        });
        (
            plan,
            SettlementEvent::BindExactSource {
                attempt,
                handle: SourceHandle {
                    source: file,
                    ordinal,
                    range: [offset; 2],
                    ..handle(1)
                },
                source: native,
                authority: Some(Box::new((binding, from))),
            },
        )
    };
    let membership = |key: &str, through| SettlementEvent::RecordExactMembership {
        attempt: id(key),
        receipt: receipt(1, 0),
        uuid: "cold-user".into(),
        through,
    };
    for inherited in [false, true] {
        let mut owner = fresh();
        let late_offset = if inherited { 160 } else { 128 };
        let (repeat, early_bind) = events("repeat", 1, 0, false);
        let (busy, late_bind) = events("busy", 2, late_offset, inherited);
        for event in [repeat, on("repeat", MarkKeyed), busy, late_bind] {
            durable(&mut owner, event).unwrap();
        }
        assert_eq!(
            durable(&mut owner, membership("busy", late_offset)),
            Err(ForeignSource)
        );
        durable(&mut owner, on("busy", MarkNotSent)).unwrap();
        let early = durable(&mut owner, early_bind);
        let route = &owner.committed.floor.routes[&source(1)];
        if inherited {
            assert_eq!((route.serial, route.floor), (2, 128));
            assert_eq!(early, Err(ForeignSource));
        } else {
            assert!(early.unwrap().is_some());
            assert_eq!(
                (route.serial, route.floor, route.binding.ordinal),
                (1, 0, 2)
            );
            assert!(
                durable(&mut owner, membership("repeat", 1))
                    .unwrap()
                    .is_some()
            );
            assert_eq!(durable(&mut owner, membership("repeat", 1)), Ok(None));
            assert_eq!(
                owner.provenance(&source(1), ReceiptKind::User, 0),
                Provenance::Attempt(id("repeat"))
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn durable_execution_seal_waits_for_retirement_before_reclaiming_provenance() {
    let mut settlement = limited(0, 2);
    plan(&mut settlement, "closed", 1, 3).unwrap();
    keyed_with_receipt(&mut settlement, "closed", 3, 20);
    let binding = SourceBinding {
        namespace: id("closed").namespace,
        channel: CHANNEL,
        logical: "logical".into(),
        nonce: "run".into(),
        ordinal: 3,
        session: "session".into(),
        file: [1, 3],
        start: 0,
    };
    settlement.committed.floor.routes.insert(
        source(3),
        SourceRoute {
            serial: 1,
            binding: binding.clone(),
            floor: 0,
            from: None,
            release: None,
            seal: None,
        },
    );
    durable(
        &mut settlement,
        SettlementEvent::SealSource {
            source: source(3),
            seal: SourceSeal {
                binding,
                through: 1000,
                digest: "0".repeat(64),
            },
        },
    )
    .unwrap();
    assert_eq!(
        settlement.provenance(&source(3), ReceiptKind::User, 20),
        Provenance::Attempt(id("closed"))
    );
    durable(
        &mut settlement,
        targeted(plan_for("successor", 2, 4), "next-run"),
    )
    .unwrap();
    finish(&mut settlement, "closed", executed(20));
    assert_eq!(
        settlement.provenance(&source(3), ReceiptKind::User, 20),
        Provenance::BelowFloor
    );
    assert_eq!(
        settlement.provenance(&source(2), ReceiptKind::User, 20),
        Provenance::Unknown
    );
}

#[test]
fn closed_source_keeps_absorbed_input_ownership_for_a_lagging_notice_reader() {
    let mut settlement = limited(0, 1);
    durable(&mut settlement, targeted(plan_for("closed", 1, 3), "run")).unwrap();
    settle_to_retired(&mut settlement, "closed", 3, 20);
    let attr = settlement
        .committed
        .attempts
        .get_mut(&id("closed"))
        .unwrap()
        .attribution
        .as_mut()
        .unwrap();
    attr.channel = Some(CHANNEL);
    attr.absorbed_membership = Some((20, 21));
    attr.planned_epoch = EPOCH;
    durable(&mut settlement, close(3)).unwrap();
    assert_eq!(
        settlement.provenance(&source(3), ReceiptKind::User, 20),
        Provenance::Attempt(id("closed"))
    );
    let kept = settlement
        .attempt(&id("closed"))
        .unwrap()
        .attribution
        .as_ref()
        .unwrap();
    assert_eq!(kept.absorbed_membership, Some((20, 21)));
    plan(&mut settlement, "successor", 2, 4).unwrap();
}

#[test]
fn one_input_result_survives_compression_and_the_floor_refuses_old_evidence() {
    let mut settlement = limited(1, 4);
    for input in 1..5 {
        let key = format!("n{input}");
        plan(&mut settlement, &key, input, input).unwrap();
        run(&mut settlement, &key, MarkNotSent).unwrap();
    }
    let refused = &settlement.committed.inputs[&4];
    assert!(refused.not_sent && !refused.sent());

    plan(&mut settlement, "a", 21, 42).unwrap();
    plan(&mut settlement, "b", 21, 43).unwrap();
    keyed_with_receipt(&mut settlement, "a", 2, 20);
    run(&mut settlement, "a", executed(20)).unwrap();
    run(&mut settlement, "b", BindSource(handle(2))).unwrap();
    assert_eq!(
        run(&mut settlement, "b", MarkKeyed),
        Err(InputDelivered("a".into()))
    );
    assert_eq!(durable(&mut settlement, close(2)), Err(SourceLive));

    plan(&mut settlement, "zc", 22, 50).unwrap();
    run(&mut settlement, "zc", MarkNotSent).unwrap();
    plan(&mut settlement, "d", 22, 51).unwrap();
    settle_to_retired(&mut settlement, "d", 1, 50);
    durable(&mut settlement, close(1)).unwrap();
    assert!(settlement.attempt(&id("d")).is_none());
    assert!(settlement.committed.inputs[&22].sent());

    plan(&mut settlement, "e", 23, 52).unwrap();
    assert_eq!(
        run(&mut settlement, "e", BindSource(handle(1))),
        Err(BelowFloor)
    );
    assert_eq!(run(&mut settlement, "b", claim(1, 50)), Err(BelowFloor));
}

#[test]
fn provider_error_only_turn_settles_and_frees_the_channel() {
    let mut settlement = limited(0, 1);
    plan(&mut settlement, "x", 1, 1).unwrap();
    keyed_with_receipt(&mut settlement, "x", 1, 20);
    assert_eq!(plan(&mut settlement, "y", 2, 2), Err(AdmissionHeld));

    finish(&mut settlement, "x", executed(20));
    durable(&mut settlement, close(1)).unwrap();

    assert_eq!(plan(&mut settlement, "again", 1, 3), Err(BelowFloor));
    plan(&mut settlement, "y", 2, 2).unwrap();
}

#[test]
fn operator_release_without_a_live_turn_settles_only_its_attempt() {
    let mut settlement = limited(0, 2);
    for (key, ordinal) in [("x", 1), ("y", 2)] {
        plan(&mut settlement, key, ordinal, ordinal).unwrap();
        run(&mut settlement, key, BindSource(handle(ordinal))).unwrap();
        run(&mut settlement, key, MarkKeyed).unwrap();
    }
    assert_eq!(plan(&mut settlement, "z", 3, 3), Err(AdmissionHeld));

    finish(&mut settlement, "x", release());
    durable(&mut settlement, close(1)).unwrap();

    assert!(run(&mut settlement, "x", executed(20)).is_err());
    assert!(matches!(
        settlement.attempt(&id("y")).unwrap().phase,
        AttemptPhase::Keyed {
            source: Some(_),
            ..
        }
    ));
    plan(&mut settlement, "z", 3, 3).unwrap();
}

fn settle_to_retired(settlement: &mut ChannelSettlement, key: &str, ordinal: u64, row: u64) {
    keyed_with_receipt(settlement, key, ordinal, row);
    finish(settlement, key, executed(row));
}

fn finish(settlement: &mut ChannelSettlement, key: &str, outcome: Command) {
    for command in [outcome, AckCleanup, Retire] {
        run(settlement, key, command).unwrap();
    }
}

#[test]
fn delivered_input_never_settles_twice_after_its_last_attempt_is_compressed() {
    let mut settlement = limited(0, 4);
    plan(&mut settlement, "a", 42, 1).unwrap();
    settle_to_retired(&mut settlement, "a", 1, 20);
    durable(&mut settlement, close(1)).unwrap();
    assert!(settlement.attempt(&id("a")).is_none());

    assert_eq!(plan(&mut settlement, "b", 42, 2), Err(BelowFloor));
}

#[test]
fn delivered_input_refuses_a_second_attempts_first_key() {
    let mut settlement = fresh();
    plan(&mut settlement, "a", 42, 1).unwrap();
    keyed_with_receipt(&mut settlement, "a", 1, 20);
    run(&mut settlement, "a", executed(20)).unwrap();

    plan(&mut settlement, "b", 42, 2).unwrap();
    run(&mut settlement, "b", BindSource(handle(2))).unwrap();
    assert_eq!(
        run(&mut settlement, "b", MarkKeyed),
        Err(InputDelivered("a".into()))
    );
}

#[test]
fn a_closed_source_outside_the_prefix_refuses_late_binding() {
    let mut settlement = limited(0, 8);
    for ordinal in 1..=3 {
        plan(&mut settlement, &format!("s{ordinal}"), ordinal, ordinal).unwrap();
        settle_to_retired(&mut settlement, &format!("s{ordinal}"), ordinal, 20);
    }
    durable(&mut settlement, close(1)).unwrap();
    durable(&mut settlement, close(3)).unwrap();

    plan(&mut settlement, "d", 9, 9).unwrap();
    assert_eq!(
        run(&mut settlement, "d", BindSource(handle(3))),
        Err(BelowFloor)
    );
    durable(&mut settlement, close(2)).unwrap();
    assert_eq!(
        settlement.provenance(&source(3), ReceiptKind::User, 20),
        Provenance::BelowFloor
    );
}

#[test]
fn a_supersession_from_another_generation_is_refused() {
    let mut state = fresh();
    for (key, generation, row) in [("a", 1, 20), ("b", 2, 30)] {
        let plan = targeted(plan_for(key, generation, generation), "run");
        durable(&mut state, plan).unwrap();
        let file = SourceHandle {
            generation,
            ..handle(1)
        };
        let row = Receipt {
            generation,
            ..receipt(1, row)
        };
        for cmd in [BindSource(file), MarkKeyed, RecordReceipt(row)] {
            run(&mut state, key, cmd).unwrap();
        }
    }
    let stale = Supersession::NativeReceipt {
        by: id("b"),
        receipt: Receipt {
            generation: 2,
            ..receipt(1, 30)
        },
    };
    let barrier = RecordBarrier(Barrier::Superseded(stale));
    assert_eq!(run(&mut state, "a", barrier), Err(UnprovenSupersession));
}

#[cfg(unix)]
mod store {
    use super::evidence_contract::fixtures::*;
    use super::*;
    use crate::services::runtime_store::durable_publish::flush_probe::{Plan, Step, Watch};
    use crate::services::runtime_store::rename_fault::Armed;
    use adk_test_support::test_support::wait::{WAIT_CAP, join_within};

    pub(super) fn write_snapshot(
        file: &std::path::Path,
        namespace: &str,
        channel: u64,
        epoch: u64,
        state: &State,
    ) {
        let digest = blake3::hash(&serde_json::to_vec(state).unwrap())
            .to_hex()
            .to_string();
        let envelope = serde_json::json!({"format":4,"epoch":epoch,"channel":channel,
            "namespace":namespace,"digest":digest,"state":state});
        std::fs::write(file, serde_json::to_vec(&envelope).unwrap()).unwrap();
    }

    fn open_keyed(root: &Root, hash: u64) -> ChannelStore {
        let mut store = open(root, Budget::default()).unwrap();
        commit(&mut store, plan_for("a", 1, hash)).unwrap();
        for cmd in [BindSource(handle(1)), MarkKeyed] {
            commit(&mut store, on("a", cmd)).unwrap();
        }
        store
    }

    pub(super) fn mixed_hash_rival() {
        use sha2::{Digest, Sha256};
        let (_dir, root, _) = owned_root();
        let data = b"same frame";
        let hash = u64::from_le_bytes(blake3::hash(data).as_bytes()[..8].try_into().unwrap());
        drop(open_keyed(&root, hash));
        let mut live = open(&root, Budget::default()).unwrap();
        let mut plan = planned("b", 2);
        if let SettlementEvent::Plan { frame, .. } = &mut plan {
            frame.hash = FrameHash::Sha256(Sha256::digest(data).into());
        }
        for event in [plan, on("b", BindSource(handle(1))), on("b", MarkKeyed)] {
            commit(&mut live, event).unwrap();
        }
        let before = live.settlement().committed.clone();
        let result = commit(&mut live, on("b", claim(1, 20)));
        assert_eq!(result, Err(Refused(Contested("a".into()))));
        assert_eq!(live.settlement().committed, before);
    }

    #[test]
    fn format_four_preserves_receipt_and_pending_effect_across_two_reopens() {
        let (dir, root, file) = owned_root();
        let mut store = open(&root, Budget::default()).unwrap();
        let capture = EffectCapture {
            row: None,
            proof: None,
            joined: Vec::new(),
            origins: Vec::new(),
            confirmed_at: chrono::Utc::now(),
            reason: EffectReason::Outcome,
        };
        let effect = |command| {
            SettlementEvent::Effect(EffectEvent::Outcome {
                attempt: id("a"),
                command,
                capture: Box::new(capture.clone()),
            })
        };
        for event in [
            targeted(plan_for("a", 1, 42), "run"),
            on("a", BindSource(handle(1))),
            on("a", MarkKeyed),
            on("a", claim(1, 20)),
            planned("b", 2),
            effect(executed(20)),
        ] {
            commit(&mut store, event).unwrap();
        }
        assert_eq!(commit(&mut store, effect(executed(20))), Ok(None));
        assert_eq!(
            commit(&mut store, effect(executed(21))),
            Err(Refused(EffectMismatch))
        );
        let committed = &store.settlement().committed;
        let valid = serde_json::to_vec(committed).unwrap();
        let input = store.settlement().attempt(&id("a")).unwrap();
        let outcome = input.phase.outcome().unwrap();
        let attribution = input.attribution.clone();
        drop(store);
        let raw = std::fs::read(&file).unwrap();
        let disk: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(disk["format"], 4);
        assert_eq!(disk["state"]["rows"].as_array().unwrap().len(), 1);
        assert_eq!(disk["state"]["effects"].as_array().unwrap().len(), 1);
        let wire = &disk["state"]["effects"][0][1];
        assert_eq!(wire["outcome"], serde_json::to_value(outcome).unwrap());
        let revision = wire["outcome_revision"].as_u64().unwrap();
        let digest = super::super::store::scoped_digest(
            &(
                id("a"),
                CHANNEL,
                &attribution,
                outcome,
                revision,
                wire["capture_digest"].as_str().unwrap(),
            ),
            None,
        )
        .unwrap();
        let state: Format4 = serde_json::from_value(disk["state"].clone()).unwrap();
        assert_eq!(serde_json::to_vec(&state).unwrap(), valid);
        let lineage = serde_json::from_value(disk["lineage"].clone()).unwrap();
        assert_eq!(
            disk["digest"],
            super::super::store::scoped_digest(&state, lineage).unwrap()
        );
        let mut corrupt = disk.clone();
        corrupt["state"]["effects"][0][1]["outcome"]["disposition"] = serde_json::json!("Failed");
        let mismatched: Format4 = serde_json::from_value(corrupt["state"].clone()).unwrap();
        corrupt["digest"] = super::super::store::scoped_digest(&mismatched, lineage)
            .unwrap()
            .into();
        std::fs::write(&file, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(matches!(
            open(&root, Budget::default()),
            Err(StoreError::Corrupt(reason)) if reason == "native effect outcome mismatch"
        ));
        std::fs::write(&file, raw).unwrap();
        let mut previous = None;
        for pass in 0..2 {
            let mut store = open(&root, Budget::default()).unwrap();
            assert_eq!(
                store
                    .settlement()
                    .provenance(&source(1), ReceiptKind::User, 20),
                Provenance::Attempt(id("a"))
            );
            assert!(matches!(
                store.settlement().attempt(&id("b")).unwrap().phase,
                AttemptPhase::Planned {
                    frame: Frame {
                        hash: FrameHash::LegacyBlake3(2),
                        ..
                    }
                }
            ));
            commit(
                &mut store,
                SettlementEvent::Effect(EffectEvent::Claim(id("a"))),
            )
            .unwrap();
            let claim = store.settlement().effect_claim(&id("a")).unwrap();
            assert_eq!(
                (claim.step(), claim.outcome()),
                (EffectStep::ObserveAck, outcome)
            );
            let claimed: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
            let wire = &claimed["state"]["effects"][0][1];
            assert_eq!(wire["claim"]["digest"], digest);
            assert_eq!(wire["outcome_revision"], revision);
            if pass == 1 {
                let old = previous.take().unwrap();
                assert_eq!(
                    commit(
                        &mut store,
                        SettlementEvent::Effect(EffectEvent::Ack(
                            Box::new(old),
                            EffectConfirmation::Done,
                        )),
                    ),
                    Err(Refused(EffectMismatch))
                );
                commit(
                    &mut store,
                    SettlementEvent::Effect(EffectEvent::Ack(
                        Box::new(claim),
                        EffectConfirmation::Done,
                    )),
                )
                .unwrap();
                assert_eq!(store.settlement().pending_effects().count(), 0);
            } else {
                previous = Some(claim);
            }
        }
        drop(root);
        drop(dir);
    }

    #[test]
    fn a_crash_before_rename_reopens_at_the_last_durable_revision() {
        let (_dir, root, file) = owned_root();
        let mut store = open_planned(&root);
        let durable = commit(&mut store, on("a", MarkKeyed)).unwrap();
        let first = store.settlement().epoch();

        let crash = Armed::new(&file);
        assert!(matches!(
            commit(&mut store, planned("b", 2)),
            Err(StoreError::PublishFailed(_))
        ));
        assert_eq!(crash.evidence().0, 1);
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert_eq!(Some(store.settlement().revision()), durable);
        assert_eq!(phase(&store, "a"), Some("Keyed"));
        assert_eq!(phase(&store, "b"), None);
        assert!(store.settlement().epoch() > first);
        assert_eq!(
            store.apply(first, planned("c", 3)),
            Err(Refused(StaleEpoch))
        );
    }

    #[test]
    fn evidence_registrations_are_shared_until_the_committed_revision_moves() {
        use serde_json::json;
        const INPUTS: usize = 246;
        let (_dir, root, file) = owned_root();
        drop(open(&root, Budget::default()).unwrap());
        let mut seeded = fresh();
        for input in 1..=INPUTS as u64 {
            let mut event = targeted(planned(&format!("a{input:03}"), input), "run");
            if let SettlementEvent::Plan {
                attribution: Some(live),
                ..
            } = &mut event
            {
                live.channel = Some(CHANNEL);
                live.source = Some(
                    serde_json::from_value(json!({
                        "target": live.key.attempt.target, "provider":"codex", "session_id":"same",
                        "transcript":"/test/shared.jsonl", "file":[1,2], "offset":input
                    }))
                    .unwrap(),
                );
                live.owning_episode = Some(serde_json::from_value(json!({
                    "user_message_id":input, "turn_nonce":format!("turn-{input}"), "generation":1,
                    "execution":{"session_key":"same","future":[true,null,3]}
                })).unwrap());
                live.extra.insert("extension".into(), json!({"from":input}));
            }
            durable(&mut seeded, event).unwrap();
        }
        write_snapshot(&file, "codex", CHANNEL, EPOCH, &seeded.committed);
        let mut store = open(&root, Budget::default()).unwrap();
        seeded.epoch = store.settlement().epoch();
        let expected = super::super::store::opening_snapshot("codex", None, &mut seeded).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());

        let polls: Vec<_> = (0..50)
            .map(|_| store.native_evidence_registrations())
            .collect();
        let built: BTreeSet<_> = polls
            .iter()
            .flat_map(|list| list.iter().map(std::sync::Arc::as_ptr))
            .collect();
        assert_eq!(built.len(), INPUTS, "one build serves every idle poll");
        let first = &polls[0];
        let kept = |store: &ChannelStore| {
            std::ptr::eq(&first[..], &store.native_evidence_registrations()[..])
        };
        assert!(kept(&store));
        let stamp =
            crate::services::tui_input::human_frame::history::v2::native::registrations_fingerprint;
        let original = stamp(first).unwrap();
        let mut copy = store.native_ticket(&id("a001")).unwrap();
        let source = copy.source.as_mut().unwrap();
        source.target["owner"] = json!("new-owner");
        source.transcript = "/test/changed.jsonl".into();
        copy.owning_episode
            .as_mut()
            .unwrap()
            .extra
            .remove("execution");
        copy.extra.insert("extension".into(), json!(false));
        assert_eq!(copy.source.unwrap().target["owner"], "new-owner");
        assert_eq!(stamp(first).unwrap(), original);
        for (index, entry) in first.iter().enumerate() {
            assert_eq!(
                entry.ticket,
                store
                    .native_ticket(&id(&format!("a{:03}", index + 1)))
                    .unwrap()
            );
        }

        let crash = Armed::new(&file);
        assert!(matches!(
            commit(&mut store, on("a001", MarkNotSent)),
            Err(StoreError::PublishFailed(_))
        ));
        drop(crash);
        assert!(kept(&store), "a refused publication moves nothing");
        assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());

        let epoch = store.settlement().epoch();
        store.apply(epoch, on("a001", MarkNotSent)).unwrap();
        assert!(kept(&store), "an unacknowledged revision stays unseen");
        store.wait_commit().unwrap();
        let moved = store.native_evidence_registrations();
        assert!(!std::ptr::eq(&first[..], &moved[..]));
        assert!(!first[0].not_sent && moved[0].not_sent);
        assert_eq!(stamp(first).unwrap(), original);
        assert_eq!(moved[1].ticket, first[1].ticket);
        assert!(std::ptr::eq(
            &moved[..],
            &store.native_evidence_registrations()[..]
        ));

        drop(store);
        let store = open(&root, Budget::default()).unwrap();
        assert_eq!(stamp(&store.native_evidence_registrations()), stamp(&moved));
    }

    #[test]
    fn a_corrupt_envelope_is_refused_and_left_in_place() {
        let (_dir, root, file) = owned_root();
        drop(open_planned(&root));

        let raw = std::fs::read_to_string(&file).unwrap();
        let tampered = raw.replacen("\"revision\":1", "\"revision\":9", 1);
        assert_ne!(raw, tampered);
        for bytes in [tampered.as_str(), "{"] {
            std::fs::write(&file, bytes).unwrap();
            assert!(matches!(
                open(&root, Budget::default()),
                Err(StoreError::Corrupt(_))
            ));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), bytes);
        }
    }

    #[test]
    fn a_successor_opens_only_after_the_late_rename_of_its_predecessor_joined() {
        let (dir, root, _file) = owned_root();
        let mut store = open_planned(&root);
        let (gate, watch) = block_path(&dir.path().canonicalize().unwrap());
        let epoch = store.settlement().epoch();
        let late = store.apply(epoch, on("a", MarkKeyed)).unwrap();
        assert!(gate.wait_entered(WAIT_CAP));

        let closing = std::thread::spawn(move || drop(store));
        assert!(matches!(
            open(&root, Budget::default()),
            Err(StoreError::PredecessorLive)
        ));
        gate.release();
        join_within(closing, WAIT_CAP);
        drop(watch);

        let successor = open(&root, Budget::default()).unwrap();
        assert_eq!(Some(successor.settlement().revision()), late);
        assert_eq!(phase(&successor, "a"), Some("Keyed"));
    }

    #[test]
    fn protected_records_over_the_cap_survive_reopen_and_hold_only_admission() {
        let (_dir, root, file) = owned_root();
        let roomy = debt_budget(300);
        let mut store = open(&root, roomy).unwrap();
        for input in 0..257 {
            commit(&mut store, planned(&format!("k{input}"), input + 1)).unwrap();
        }
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert!((0..257).all(|input| phase(&store, &format!("k{input}")).is_some()));
        assert_held(&mut store, planned("new", 1_000));
        let frozen = drain(&file);
        assert_eq!(frozen["attempts"].as_array().unwrap().len(), 257);
        assert_eq!(frozen["inputs"].as_array().unwrap().len(), 257);
        assert_eq!(commit(&mut store, planned("k0", 1)), Ok(None));
        for event in [
            planned("sibling", 1),
            on("k0", BindSource(handle(1))),
            on("k0", MarkKeyed),
            close(2),
        ] {
            assert_held(&mut store, event);
        }
        let failed = Armed::new(&file);
        assert!(matches!(
            commit(&mut store, on("k0", MarkNotSent)),
            Err(StoreError::PublishFailed(_))
        ));
        drop(failed);
        assert_eq!(drain(&file), frozen);
        assert_eq!(phase(&store, "k0"), Some("Planned"));
        commit(&mut store, on("k0", MarkNotSent)).unwrap();
        assert!(drain(&file).is_null());
        drop(store);

        let store = open(&root, Budget::default()).unwrap();
        assert!(drain(&file).is_null());
        assert_eq!(phase(&store, "k0"), Some("NotSent"));
        assert!((1..257).all(|input| phase(&store, &format!("k{input}")) == Some("Planned")));
    }

    #[test]
    fn migration_drain_reserves_receipts_and_reopens_without_reminting_quota() {
        let (_dir, root, file) = owned_root();
        let mut old = open(&root, Budget::default()).unwrap();
        let mut wide = handle(1);
        wide.source.path = "s".repeat(13 << 18);
        let src = wide.source.clone();
        commit(&mut old, planned("a", 1)).unwrap();
        commit(&mut old, planned("b", 2)).unwrap();
        commit(&mut old, planned("small", 3)).unwrap();
        commit(&mut old, on("a", BindSource(wide))).unwrap();
        commit(&mut old, on("a", MarkKeyed)).unwrap();
        drop(old);

        let budget = debt_budget(2);
        let mut store = open(&root, budget).unwrap();
        let frozen = drain(&file);
        assert_eq!(frozen["sources"].as_array().unwrap().len(), 1);
        let bytes = || std::fs::metadata(&file).unwrap().len();
        assert!(bytes() < 12 << 20);
        commit(&mut store, on("small", MarkNotSent)).unwrap();
        drop(store);
        let mut store = open(&root, budget).unwrap();
        let row = Receipt {
            source: src.clone(),
            ..receipt(1, 20)
        };
        commit(&mut store, on("a", RecordReceipt(row))).unwrap();
        assert!(bytes() > 12 << 20);
        assert_eq!(commit(&mut store, on("a", MarkKeyed)), Ok(None));
        assert!(bytes() <= frozen["quota"].as_u64().unwrap());
        assert_eq!(drain(&file), frozen);
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert_eq!(drain(&file), frozen);
        assert_eq!(
            store.settlement().provenance(&src, ReceiptKind::User, 20),
            Provenance::Attempt(id("a"))
        );
        assert_held(&mut store, planned("new", 4));
        for command in [executed(20), AckCleanup, Retire] {
            commit(&mut store, on("a", command)).unwrap();
        }
        assert_eq!(drain(&file), frozen);
        commit(&mut store, close(1)).unwrap();
        assert!(drain(&file).is_null());
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert!(drain(&file).is_null());
        assert_eq!(
            store.settlement().provenance(&src, ReceiptKind::User, 20),
            Provenance::BelowFloor
        );
        assert_eq!(phase(&store, "b"), Some("Planned"));
        commit(&mut store, planned("new", 4)).unwrap();
    }

    #[test]
    fn migration_drain_binds_unbound_keyed_only_to_a_frozen_source_and_ordinal() {
        let (_dir, root, file) = owned_root();
        let mut old = open(&root, Budget::default()).unwrap();
        let mut frozen = handle(1);
        frozen.source.path = "s".repeat(16 << 10);
        commit(&mut old, planned("seed", 1)).unwrap();
        commit(&mut old, on("seed", BindSource(frozen.clone()))).unwrap();
        commit(&mut old, on("seed", MarkNotSent)).unwrap();
        commit(&mut old, planned("a", 2)).unwrap();
        commit(&mut old, on("a", MarkKeyed)).unwrap();
        drop(old);

        let budget = debt_budget(0);
        let mut store = open(&root, budget).unwrap();
        let initial = drain(&file);
        assert!(initial.is_object());
        for invalid in [
            handle(1),
            SourceHandle {
                ordinal: 2,
                ..frozen.clone()
            },
        ] {
            assert_held(&mut store, on("a", BindSource(invalid)));
        }
        let row = Receipt {
            source: frozen.source.clone(),
            ..receipt(1, 20)
        };
        for command in [BindSource(frozen), RecordReceipt(row.clone()), executed(20)] {
            commit(&mut store, on("a", command)).unwrap();
        }
        drop(store);

        let store = open(&root, budget).unwrap();
        assert_eq!(drain(&file), initial);
        assert_eq!(
            store
                .settlement()
                .provenance(&row.source, row.kind, row.row),
            Provenance::Attempt(id("a"))
        );
        assert_eq!(
            outcome(store.settlement(), "a").unwrap().disposition,
            Disposition::Executed
        );
    }

    #[test]
    fn migration_drain_never_silently_discards_passive_history_on_import() {
        let (_dir, root, file) = owned_root();
        let mut old = open_planned(&root);
        commit(&mut old, on("a", MarkNotSent)).unwrap();
        drop(old);
        let budget = Budget {
            passive: 0,
            ..Budget::default()
        };
        let mut store = open(&root, budget).unwrap();
        assert_eq!(phase(&store, "a"), Some("NotSent"));
        assert!(drain(&file).is_object());
        commit(&mut store, SettlementEvent::CompactDrain).unwrap();
        assert!(drain(&file).is_null());
        assert_eq!(phase(&store, "a"), None);
        commit(&mut store, planned("b", 1)).unwrap();
        assert_eq!(phase(&store, "b"), Some("Planned"));
    }

    #[test]
    fn migration_drain_quota_is_a_hard_limit_even_below_the_normal_cap() {
        let (_dir, root, file) = owned_root();
        drop(open_keyed(&root, 1));
        let budget = debt_budget(0);
        let store = open(&root, budget).unwrap();
        let epoch = store.settlement().epoch();
        let mut state = store.settlement().committed.clone();
        drop(store);
        let raw = std::fs::read(&file).unwrap();
        state.migration_drain.as_mut().unwrap().quota = raw.len() as u64 + 20;
        write_snapshot(&file, "codex", CHANNEL, epoch, &state);
        let mut store = open(&root, budget).unwrap();
        let event = on("a", claim(1, 20));
        assert_eq!(commit(&mut store, event), Err(Refused(OverBudget)));
        assert_eq!(phase(&store, "a"), Some("Keyed"));
        assert!(store.settlement().pending.is_none());
    }

    #[test]
    fn a_reopen_without_a_commit_never_reuses_the_previous_epoch() {
        let (_dir, root, _file) = owned_root();
        let first = open(&root, Budget::default()).unwrap();
        let stale = first.settlement().epoch();
        drop(first);

        let mut store = open(&root, Budget::default()).unwrap();
        assert_eq!(
            store.apply(stale, planned("a", 1)),
            Err(Refused(StaleEpoch))
        );
    }

    #[test]
    fn the_store_keeps_the_singleton_root_until_its_worker_joined() {
        let (dir, root, _file) = owned_root();
        let foreign = tempfile::tempdir().unwrap();
        assert!(matches!(
            ChannelStore::open(&root.0, foreign.path(), "codex", CHANNEL, Budget::default()),
            Err(StoreError::ForeignRoot)
        ));
        let store = open(&root, Budget::default()).unwrap();
        drop(root);
        let acquire = || adk_runtime::services::dcserver_singleton::acquire_for_tests(dir.path());
        assert!(acquire().is_err());
        drop(store);
        assert!(acquire().is_ok());
    }

    #[test]
    fn an_unconfirmed_rename_is_not_committed_by_a_reopen() {
        let (dir, root, _file) = owned_root();
        let mut store = open_planned(&root);
        let unsynced = Watch::new(
            &dir.path().canonicalize().unwrap(),
            Plan {
                fail: vec![Step::ParentSync],
                ..Plan::default()
            },
        );
        assert!(matches!(
            commit(&mut store, on("a", MarkKeyed)),
            Err(StoreError::Unconfirmed(_))
        ));
        drop(store);
        assert!(matches!(
            open(&root, Budget::default()),
            Err(StoreError::Unconfirmed(_))
        ));
        drop(unsynced);

        let store = open(&root, Budget::default()).unwrap();
        assert_eq!(phase(&store, "a"), Some("Keyed"));
    }

    #[test]
    fn an_admission_over_the_byte_budget_is_held_and_debt_still_settles() {
        let (_dir, root, file) = owned_root();
        let mut store = open_planned(&root);
        let huge = "k".repeat(9 << 20);
        assert_held(&mut store, planned(&huge, 2));
        commit(&mut store, on("a", MarkNotSent)).unwrap();
        drop(store);

        let store = open(&root, Budget::default()).unwrap();
        assert_eq!(phase(&store, "a"), Some("NotSent"));
        assert_eq!(phase(&store, &huge), None);
        assert!(std::fs::metadata(&file).unwrap().len() < 1 << 20);
    }

    #[test]
    fn an_over_budget_snapshot_reopens_whole_and_its_passive_is_pruned_by_bytes() {
        let (_dir, root, _file) = owned_root();
        let roomy = Budget {
            debt_bytes: 32 << 20,
            ..Budget::default()
        };
        let mut store = open(&root, roomy).unwrap();
        let big = "b".repeat(10 << 20);
        commit(&mut store, planned(&big, 1)).unwrap();
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert_eq!(phase(&store, &big), Some("Planned"));
        assert_held(&mut store, planned("small", 2));
        commit(&mut store, on(&big, MarkNotSent)).unwrap();
        assert_eq!(phase(&store, &big), None);
        commit(&mut store, planned("small", 2)).unwrap();
    }

    #[test]
    fn passive_and_debt_within_their_own_budgets_still_admit() {
        let (_dir, root, _file) = owned_root();
        let mut store = open(&root, Budget::default()).unwrap();
        let passive = "p".repeat(64 << 10);
        commit(&mut store, planned(&passive, 1)).unwrap();
        commit(&mut store, on(&passive, MarkNotSent)).unwrap();
        commit(&mut store, planned(&"d".repeat(6 << 20), 2)).unwrap();

        commit(&mut store, planned("small", 3)).unwrap();
        assert_eq!(phase(&store, &passive), Some("NotSent"));
    }

    fn activated_over(
        root: &Root,
        state: &State,
    ) -> (super::super::boot::ActivationRoot, std::path::PathBuf) {
        let active =
            super::super::boot::ActivationRoot::activate(&root.0, &root.1, "codex/passive-fixture")
                .unwrap();
        drop(active.open(CHANNEL).unwrap());
        let file = root.1.join(format!(
            "runtime/native-settlement/codex~passive-fixture/{CHANNEL}.json"
        ));
        let mut envelope: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let lineage = serde_json::from_value(envelope["lineage"].clone()).unwrap();
        let digest = super::super::store::scoped_digest(state, Some(lineage)).unwrap();
        envelope["digest"] = digest.into();
        envelope["state"] = serde_json::to_value(state).unwrap();
        std::fs::write(&file, serde_json::to_vec(&envelope).unwrap()).unwrap();
        (active, file)
    }

    #[test]
    fn opening_frees_a_channel_whose_stored_fence_is_an_automatic_id() {
        const PERSON: u64 = 1_000_000_000_000_000_042;
        const AUTOMATIC: u64 = crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 900;
        for kept in [None, Some(PERSON)] {
            let mut old = fresh();
            durable(&mut old, planned("running-automatic", AUTOMATIC + 1)).unwrap();
            if let Some(kept) = kept {
                durable(&mut old, planned("kept", kept)).unwrap();
            }
            let mut stored = old.committed.clone();
            stored.input_fence = AUTOMATIC;
            let (_dir, root, _) = owned_root();
            let (active, _) = activated_over(&root, &stored);

            for (opened, person) in [("first", PERSON + 1), ("second", PERSON + 2)] {
                let mut store = active.open(CHANNEL).unwrap();
                let older = commit(&mut store, planned("older", PERSON - 1));
                match kept {
                    Some(_) => assert_eq!(older, Err(Refused(BelowFloor)), "{opened}"),
                    None => assert!(older.is_ok(), "{opened}: {older:?}"),
                }
                commit(&mut store, planned(opened, person)).unwrap();
                assert_eq!(phase(&store, opened), Some("Planned"));
            }
            let mut store = active.open(CHANNEL).unwrap();
            commit(&mut store, planned("blocked-front", AUTOMATIC)).unwrap();
        }
    }

    #[test]
    fn activation_compacts_old_passive_count_and_bytes_without_losing_debt() {
        for (names, kept) in [
            (
                (0..65)
                    .map(|i| format!("passive-{i:02}"))
                    .collect::<Vec<_>>(),
                64,
            ),
            (vec!["wide".repeat(36 << 10)], 0),
        ] {
            let (_dir, root, _) = owned_root();
            let budget = Budget {
                passive: 1024,
                passive_bytes: 4 << 20,
                ..Budget::default()
            };
            let mut old = ChannelSettlement::new(CHANNEL, EPOCH, budget);
            durable(&mut old, planned("a", 1)).unwrap();
            run(&mut old, "a", MarkKeyed).unwrap();
            durable(&mut old, planned("unsettled", 2)).unwrap();
            for (i, name) in names.iter().enumerate() {
                durable(&mut old, planned(name, (i + 3) as u64)).unwrap();
                if i == 0 && names.len() > 1 {
                    settle_to_retired(&mut old, name, 1, 20);
                    durable(&mut old, close(1)).unwrap();
                } else {
                    run(&mut old, name, MarkNotSent).unwrap();
                }
            }
            let (active, file) = activated_over(&root, &old.committed);

            let mut store = active.open(CHANNEL).unwrap();
            assert_eq!(
                names
                    .iter()
                    .filter(|name| phase(&store, name).is_some())
                    .count(),
                kept
            );
            assert!(std::fs::metadata(&file).unwrap().len() <= 128 << 10);
            assert_eq!(phase(&store, "a"), Some("Keyed"));
            assert_eq!(phase(&store, "unsettled"), Some("Planned"));
            commit(&mut store, planned("new", 100)).unwrap();
            drop(store);
            let reopened = active.open(CHANNEL).unwrap();
            assert_eq!(phase(&reopened, "new"), Some("Planned"));
        }
    }

    #[test]
    fn a_growing_transition_over_the_candidate_cap_is_refused() {
        let (_dir, root, _file) = owned_root();
        let mut store = open_planned(&root);
        let mut wide = handle(1);
        wide.source.path = "s".repeat(7 << 20);

        assert!(matches!(
            commit(&mut store, on("a", BindSource(wide))),
            Err(Refused(_))
        ));
        assert_eq!(phase(&store, "a"), Some("Planned"));
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn first_key_waits_for_its_own_sync_and_never_replays() {
        let (_dir, root, _) = owned_root();
        let _env = crate::config::set_agentdesk_root_for_test(&root.1);
        let (ma, ka, a) = reserve_sources(&root, 905401, "channel-first", &[42]).await;
        let (mb, kb, b) = reserve_sources(&root, 905402, "channel-first", &[42]).await;
        let mut left = native(&root, 905401);
        let mut right = native(&root, 905402);
        let (gate, watch) = block_path(&path(&root, 905401));
        let keys = AtomicUsize::new(0);
        let first = async {
            let (id, permit) = left.prepare_first_key(&ma, &ka, &a, 10_000).await?;
            assert!(matches!(
                left.settlement().attempt(&id).unwrap().phase,
                AttemptPhase::Planned { .. }
            ));
            let _writer = permit.consume(&ka).map_err(StoreError::Reservation)?;
            let key = ka.clone();
            ma.v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .approve_native_first_key(&key, &|| 10_000)
            })
            .await
            .map_err(StoreError::Reservation)?;
            left.authorize_first_key(&id).await?;
            assert_eq!(watch.flushed(Step::ParentSync).len(), 2);
            Ok::<_, StoreError>(keys.fetch_add(1, Ordering::SeqCst))
        };
        let other = async {
            let blocked = entered(gate.clone()).await;
            let sibling = async {
                let (id, _permit) = right.prepare_first_key(&mb, &kb, &b, 10_000).await?;
                right.authorize_first_key(&id).await?;
                Ok::<_, StoreError>(1)
            };
            let result = tokio::time::timeout(WAIT_CAP, sibling).await;
            let before = keys.load(Ordering::SeqCst);
            gate.release();
            assert!(blocked);
            assert_eq!(before, 0);
            assert_eq!(result.unwrap().unwrap(), 1);
        };
        let (sent, ()) = tokio::join!(first, other);
        assert_eq!(sent.unwrap(), 0);
        drop(watch);
        let saved = ma.v2_request(|s| s.as_ref().unwrap().json()).await.unwrap();
        assert_eq!(saved["items"][0]["message_id"], 42);
        assert_eq!(saved["head_injection"]["phase"], "may_have_sent");
        let attempt = evidence_contract::native_id("channel-first");
        let event = evidence_contract::on("channel-first", MarkKeyed);
        assert_eq!(left.wait_commit(), Ok(None));
        assert!(left.commit_new(EPOCH, event.clone()).await.is_err());
        drop(left);
        let mut again = native(&root, 905401);
        let stored = again.settlement().attempt(&attempt).unwrap();
        assert!(stored.phase.may_have_sent());
        assert_eq!(again.apply(EPOCH, event), Err(Refused(StaleEpoch)));
        let duplicate = StoreError::Reservation("stale native reservation".into());
        assert_eq!(
            again.prepare_first_key(&ma, &ka, &a, 10_001).await.err(),
            Some(duplicate)
        );
        assert_eq!(keys.load(Ordering::SeqCst), 1);

        let (m, key, item) = reserve_sources(&root, 905407, "interrupted", &[43]).await;
        let mut interrupted = native(&root, 905407);
        let (id, _permit) = interrupted
            .prepare_first_key(&m, &key, &item, 10_000)
            .await
            .unwrap();
        drop(interrupted);
        drop(_permit);
        let mut resumed = native(&root, 905407);
        resumed.recover_no_first_keys(&m).await.unwrap();
        let saved = m.v2_request(|s| s.as_ref().unwrap().json()).await.unwrap();
        assert_eq!(saved["items"][0]["message_id"], 43);
        assert!(saved["head_injection"].is_null());
        assert!(matches!(
            resumed.settlement().attempt(&id).unwrap().phase,
            AttemptPhase::Abandoned { .. }
        ));
        assert_eq!(keys.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_replaced_nonce_or_changed_original_gets_no_first_key() {
        let (_dir, root, _) = owned_root();
        let _env = crate::config::set_agentdesk_root_for_test(&root.1);
        let (m, key, item) = reserve_sources(&root, 905403, "first", &[42]).await;
        let mut store = native(&root, 905403);
        let mut changed = item.clone();
        changed.text.push('!');
        let mut stale = key.clone();
        stale.identity.queued_generation += 1;
        for (k, i) in [(&key, &changed), (&stale, &item)] {
            let invalid = store.with_first_key(EPOCH, &m, k, i, |_, _, _| ());
            assert!(invalid.await.is_err());
        }
        assert_eq!(store.settlement().revision(), 0);
        let (gate, _watch) = block_path(&path(&root, 905403));
        let old = key.clone();
        let replace = async {
            let blocked = entered(gate.clone()).await;
            let result = m
                .v2_request(move |slot| {
                    let owner = slot.as_mut().unwrap();
                    owner.reprepare(&old, "second".into(), |i| {
                        Some(("a".into(), i.text.clone()))
                    })
                })
                .await;
            gate.release();
            assert!(blocked);
            result.unwrap()
        };
        let first = store.with_first_key(EPOCH, &m, &key, &item, |_, _, _| ());
        let (result, next) = tokio::join!(first, replace);
        assert!(result.is_err());
        assert_ne!(next, key);
        let replay = store.with_first_key(EPOCH, &m, &key, &item, |_, _, _| ());
        assert!(replay.await.is_err());
        assert_eq!(store.settlement().revision(), 2);
        assert!(
            store
                .settlement()
                .attempts()
                .all(|(_, attempt)| !matches!(attempt.phase, AttemptPhase::NotSent { .. }))
        );
    }
}

mod wire {
    use super::*;
    impl<'de> Deserialize<'de> for State {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            Format4::deserialize(deserializer)?
                .restore()
                .map_err(|e| serde::de::Error::custom(format!("{e:?}")))
        }
    }
}
