use super::*;

const CHANNEL: u64 = 7;
const EPOCH: u64 = 1;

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
    }
}

fn executed(row: u64) -> Command {
    Command::CommitOutcome(Outcome {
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

fn plan(
    settlement: &mut ChannelSettlement,
    key: &str,
    input: u64,
    hash: u64,
) -> Result<Option<u64>, Refusal> {
    durable(
        settlement,
        SettlementEvent::Plan {
            attempt: id(key),
            ticket: Ticket {
                input,
                generation: 1,
            },
            frame: Frame { hash, offset: 10 },
        },
    )
}

fn run(
    settlement: &mut ChannelSettlement,
    key: &str,
    command: Command,
) -> Result<Option<u64>, Refusal> {
    durable(
        settlement,
        SettlementEvent::Attempt {
            attempt: id(key),
            command,
        },
    )
}

fn keyed_with_receipt(settlement: &mut ChannelSettlement, key: &str, ordinal: u64, row: u64) {
    run(settlement, key, Command::BindSource(handle(ordinal))).unwrap();
    run(settlement, key, Command::MarkKeyed).unwrap();
    run(
        settlement,
        key,
        Command::RecordReceipt(receipt(ordinal, row)),
    )
    .unwrap();
}

fn outcome(settlement: &ChannelSettlement, key: &str) -> Option<Outcome> {
    settlement.attempt(&id(key)).unwrap().phase.outcome()
}

#[test]
fn not_sent_sibling_never_contests_the_absorbed_attempts_receipt() {
    let mut settlement = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    plan(&mut settlement, "a", 1, 42).unwrap();
    plan(&mut settlement, "b", 1, 42).unwrap();
    run(&mut settlement, "a", Command::MarkNotSent).unwrap();

    keyed_with_receipt(&mut settlement, "b", 1, 20);

    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Attempt(id("b"))
    );
    assert!(!settlement.input_not_sent(1));
    run(&mut settlement, "b", executed(20)).unwrap();
    assert!(matches!(
        run(&mut settlement, "a", Command::MarkKeyed),
        Err(Refusal::Illegal { .. })
    ));
    assert!(matches!(
        run(&mut settlement, "a", executed(20)),
        Err(Refusal::Illegal { .. })
    ));
    assert_eq!(outcome(&settlement, "a"), None);
    assert_eq!(
        outcome(&settlement, "b").unwrap().disposition,
        Disposition::Executed
    );
}

#[test]
fn duplicate_receipt_has_one_owner_and_commits_once() {
    let mut settlement = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    plan(&mut settlement, "x", 1, 1).unwrap();
    plan(&mut settlement, "y", 2, 2).unwrap();
    keyed_with_receipt(&mut settlement, "x", 1, 20);
    run(&mut settlement, "y", Command::BindSource(handle(1))).unwrap();
    run(&mut settlement, "y", Command::MarkKeyed).unwrap();
    let revision = settlement.revision();

    assert_eq!(
        run(&mut settlement, "x", Command::RecordReceipt(receipt(1, 20))),
        Ok(None)
    );
    assert_eq!(
        run(&mut settlement, "y", Command::RecordReceipt(receipt(1, 20))),
        Err(Refusal::RowOwned("x".into()))
    );
    assert_eq!(settlement.revision(), revision);
    assert_eq!(
        settlement.provenance(&source(1), ReceiptKind::User, 20),
        Provenance::Attempt(id("x"))
    );
    assert_eq!(
        run(&mut settlement, "x", Command::RecordReceipt(receipt(1, 21))),
        Err(Refusal::ReceiptConflict)
    );
    run(&mut settlement, "x", executed(20)).unwrap();
    assert_eq!(
        run(&mut settlement, "x", Command::RecordReceipt(receipt(1, 20))),
        Ok(None)
    );
}

#[test]
fn control_and_result_race_fixes_one_outcome() {
    let mut settlement = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    plan(&mut settlement, "x", 1, 1).unwrap();
    plan(&mut settlement, "y", 2, 2).unwrap();
    keyed_with_receipt(&mut settlement, "x", 1, 20);
    keyed_with_receipt(&mut settlement, "y", 2, 30);

    let cancel = SettlementEvent::Attempt {
        attempt: id("x"),
        command: Command::CommitControl(Control::Cancelled),
    };
    let revision = settlement.apply(EPOCH, cancel.clone()).unwrap().unwrap();
    assert_eq!(
        settlement.apply(
            EPOCH,
            SettlementEvent::Attempt {
                attempt: id("x"),
                command: executed(20),
            }
        ),
        Err(Refusal::CommitPending)
    );
    assert!(settlement.commit_failed(revision));
    assert_eq!(outcome(&settlement, "x"), None);
    let retry = settlement.apply(EPOCH, cancel).unwrap().unwrap();
    assert!(!settlement.commit_ack(revision));
    assert!(settlement.commit_ack(retry));

    assert_eq!(
        run(&mut settlement, "x", executed(20)),
        Err(Refusal::OutcomeFixed)
    );
    assert_eq!(
        run(
            &mut settlement,
            "x",
            Command::CommitControl(Control::Cancelled)
        ),
        Ok(None)
    );
    run(&mut settlement, "x", Command::AckCleanup).unwrap();
    assert_eq!(
        run(&mut settlement, "x", executed(20)),
        Err(Refusal::OutcomeFixed)
    );

    run(&mut settlement, "y", executed(30)).unwrap();
    assert_eq!(
        run(
            &mut settlement,
            "y",
            Command::CommitControl(Control::OperatorReleased)
        ),
        Err(Refusal::OutcomeFixed)
    );
    assert_eq!(
        settlement.apply(
            EPOCH + 1,
            SettlementEvent::Attempt {
                attempt: id("y"),
                command: Command::CommitControl(Control::OperatorReleased),
            }
        ),
        Err(Refusal::StaleEpoch)
    );
    plan(&mut settlement, "z", 3, 3).unwrap();
    keyed_with_receipt(&mut settlement, "z", 3, 40);
    let supersession = |by: &str, ordinal, row| Supersession {
        by: id(by),
        receipt: receipt(ordinal, row),
    };
    let barrier = |by| {
        Command::RecordBarrier(Barrier {
            superseded_by: Some(by),
        })
    };
    assert_eq!(
        run(&mut settlement, "z", barrier(supersession("x", 2, 30))),
        Err(Refusal::UnprovenSupersession)
    );
    run(&mut settlement, "z", barrier(supersession("y", 2, 30))).unwrap();
    for refused in [
        Command::CommitSuperseded(supersession("x", 1, 20)),
        Command::CommitOutcome(Outcome {
            disposition: Disposition::Cancelled,
            range: None,
        }),
    ] {
        assert!(matches!(
            run(&mut settlement, "z", refused),
            Err(Refusal::Illegal { .. })
        ));
    }
    run(
        &mut settlement,
        "z",
        Command::CommitSuperseded(supersession("y", 2, 30)),
    )
    .unwrap();
    assert_eq!(
        outcome(&settlement, "z").unwrap().disposition,
        Disposition::Cancelled
    );
    assert_eq!(
        outcome(&settlement, "x").unwrap().disposition,
        Disposition::Cancelled
    );
    assert_eq!(
        outcome(&settlement, "y").unwrap().disposition,
        Disposition::Executed
    );
}

#[test]
fn floor_stops_at_the_first_open_source_and_caps_hold_admission() {
    let mut settlement = ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive: 0,
            debt: 3,
        },
    );
    for ordinal in 1..=3 {
        plan(&mut settlement, &format!("s{ordinal}"), ordinal, ordinal).unwrap();
    }
    assert_eq!(
        plan(&mut settlement, "s4", 4, 4),
        Err(Refusal::AdmissionHeld)
    );
    for ordinal in 1..=3 {
        let key = format!("s{ordinal}");
        keyed_with_receipt(&mut settlement, &key, ordinal, 20);
        for command in [executed(20), Command::AckCleanup, Command::Retire] {
            run(&mut settlement, &key, command).unwrap();
        }
    }
    assert_eq!(
        plan(&mut settlement, "s4", 4, 4),
        Err(Refusal::AdmissionHeld)
    );
    let close = |ordinal| SettlementEvent::CloseSource { ordinal };
    durable(&mut settlement, close(1)).unwrap();
    durable(&mut settlement, close(3)).unwrap();

    let seen = |settlement: &ChannelSettlement, ordinal| {
        settlement.provenance(&source(ordinal), ReceiptKind::User, 20)
    };
    assert_eq!(seen(&settlement, 1), Provenance::BelowFloor);
    assert_eq!(seen(&settlement, 2), Provenance::Attempt(id("s2")));
    assert_eq!(seen(&settlement, 3), Provenance::Attempt(id("s3")));
    assert_eq!(seen(&settlement, 9), Provenance::Unknown);

    durable(&mut settlement, close(2)).unwrap();
    assert_eq!(seen(&settlement, 2), Provenance::BelowFloor);
    assert_eq!(seen(&settlement, 3), Provenance::BelowFloor);
    plan(&mut settlement, "s4", 4, 4).unwrap();
}

#[test]
fn one_input_result_survives_compression_and_the_floor_refuses_old_evidence() {
    let mut settlement = ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive: 1,
            debt: 4,
        },
    );
    for input in 10..14 {
        let key = format!("n{input}");
        plan(&mut settlement, &key, input, input).unwrap();
        run(&mut settlement, &key, Command::MarkNotSent).unwrap();
    }
    assert!(settlement.input_not_sent(13));

    plan(&mut settlement, "a", 1, 42).unwrap();
    plan(&mut settlement, "b", 1, 43).unwrap();
    keyed_with_receipt(&mut settlement, "a", 2, 20);
    run(&mut settlement, "a", executed(20)).unwrap();
    run(&mut settlement, "b", Command::BindSource(handle(2))).unwrap();
    run(&mut settlement, "b", Command::MarkKeyed).unwrap();
    assert_eq!(
        run(&mut settlement, "b", Command::RecordReceipt(receipt(2, 30))),
        Err(Refusal::InputDelivered("a".into()))
    );
    assert_eq!(
        durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 2 }),
        Err(Refusal::SourceLive)
    );

    plan(&mut settlement, "zc", 2, 50).unwrap();
    run(&mut settlement, "zc", Command::MarkNotSent).unwrap();
    plan(&mut settlement, "d", 2, 51).unwrap();
    keyed_with_receipt(&mut settlement, "d", 1, 50);
    for command in [executed(50), Command::AckCleanup, Command::Retire] {
        run(&mut settlement, "d", command).unwrap();
    }
    durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();
    assert!(settlement.attempt(&id("d")).is_none());
    assert!(!settlement.input_not_sent(2));

    plan(&mut settlement, "e", 3, 52).unwrap();
    assert_eq!(
        run(&mut settlement, "e", Command::BindSource(handle(1))),
        Err(Refusal::BelowFloor)
    );
    assert_eq!(
        run(&mut settlement, "b", Command::RecordReceipt(receipt(1, 50))),
        Err(Refusal::BelowFloor)
    );
}

#[test]
fn provider_error_only_turn_settles_and_frees_the_channel() {
    let mut settlement = ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive: 0,
            debt: 1,
        },
    );
    plan(&mut settlement, "x", 1, 1).unwrap();
    keyed_with_receipt(&mut settlement, "x", 1, 20);
    assert_eq!(
        plan(&mut settlement, "y", 2, 2),
        Err(Refusal::AdmissionHeld)
    );

    for command in [executed(20), Command::AckCleanup, Command::Retire] {
        run(&mut settlement, "x", command).unwrap();
    }
    durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();

    assert!(!settlement.input_not_sent(1));
    plan(&mut settlement, "y", 2, 2).unwrap();
}

#[test]
fn operator_release_without_a_live_turn_settles_only_its_attempt() {
    let mut settlement = ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive: 0,
            debt: 2,
        },
    );
    for (key, ordinal) in [("x", 1), ("y", 2)] {
        plan(&mut settlement, key, ordinal, ordinal).unwrap();
        run(&mut settlement, key, Command::BindSource(handle(ordinal))).unwrap();
        run(&mut settlement, key, Command::MarkKeyed).unwrap();
    }
    assert_eq!(
        plan(&mut settlement, "z", 3, 3),
        Err(Refusal::AdmissionHeld)
    );

    for command in [
        Command::CommitControl(Control::OperatorReleased),
        Command::AckCleanup,
        Command::Retire,
    ] {
        run(&mut settlement, "x", command).unwrap();
    }
    durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();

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
    for command in [executed(row), Command::AckCleanup, Command::Retire] {
        run(settlement, key, command).unwrap();
    }
}

#[test]
fn delivered_input_never_settles_twice_after_its_last_attempt_is_compressed() {
    let mut settlement = ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive: 0,
            debt: 4,
        },
    );
    plan(&mut settlement, "a", 42, 1).unwrap();
    settle_to_retired(&mut settlement, "a", 1, 20);
    durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();
    assert!(settlement.attempt(&id("a")).is_none());

    assert_eq!(plan(&mut settlement, "b", 42, 2), Err(Refusal::BelowFloor));
}

#[test]
fn delivered_input_refuses_a_second_attempts_first_key() {
    let mut settlement = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    plan(&mut settlement, "a", 42, 1).unwrap();
    keyed_with_receipt(&mut settlement, "a", 1, 20);
    run(&mut settlement, "a", executed(20)).unwrap();

    plan(&mut settlement, "b", 42, 2).unwrap();
    run(&mut settlement, "b", Command::BindSource(handle(2))).unwrap();
    assert_eq!(
        run(&mut settlement, "b", Command::MarkKeyed),
        Err(Refusal::InputDelivered("a".into()))
    );
}

#[test]
fn a_closed_source_outside_the_prefix_refuses_late_binding() {
    let mut settlement = ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive: 0,
            debt: 8,
        },
    );
    for ordinal in 1..=3 {
        plan(&mut settlement, &format!("s{ordinal}"), ordinal, ordinal).unwrap();
        settle_to_retired(&mut settlement, &format!("s{ordinal}"), ordinal, 20);
    }
    let close = |ordinal| SettlementEvent::CloseSource { ordinal };
    durable(&mut settlement, close(1)).unwrap();
    durable(&mut settlement, close(3)).unwrap();

    plan(&mut settlement, "d", 9, 9).unwrap();
    assert_eq!(
        run(&mut settlement, "d", Command::BindSource(handle(3))),
        Err(Refusal::BelowFloor)
    );
    durable(&mut settlement, close(2)).unwrap();
    assert_eq!(
        settlement.provenance(&source(3), ReceiptKind::User, 20),
        Provenance::BelowFloor
    );
}

#[test]
fn a_supersession_from_another_generation_is_refused() {
    let mut settlement = ChannelSettlement::new(CHANNEL, EPOCH, Budget::default());
    plan(&mut settlement, "a", 1, 1).unwrap();
    plan(&mut settlement, "b", 2, 2).unwrap();
    keyed_with_receipt(&mut settlement, "a", 1, 20);
    keyed_with_receipt(&mut settlement, "b", 2, 30);
    let stale = Supersession {
        by: id("b"),
        receipt: Receipt {
            generation: 2,
            ..receipt(2, 30)
        },
    };

    assert_eq!(
        run(
            &mut settlement,
            "a",
            Command::RecordBarrier(Barrier {
                superseded_by: Some(stale),
            })
        ),
        Err(Refusal::UnprovenSupersession)
    );
}
