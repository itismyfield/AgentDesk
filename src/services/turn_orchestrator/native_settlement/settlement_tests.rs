use super::*;

#[cfg(unix)]
#[path = "tests/evidence_contract.rs"]
mod evidence_contract;

const CHANNEL: u64 = 7;
const EPOCH: u64 = 1;

fn limited(passive: usize, debt: usize) -> ChannelSettlement {
    ChannelSettlement::new(
        CHANNEL,
        EPOCH,
        Budget {
            passive,
            debt,
            ..Budget::default()
        },
    )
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
    let supersession = |by: &str, ordinal, row| Supersession::NativeReceipt {
        by: id(by),
        receipt: receipt(ordinal, row),
    };
    let barrier = |proof| Command::RecordBarrier(Barrier::Superseded(proof));
    assert_eq!(
        run(&mut settlement, "z", barrier(supersession("x", 2, 30))),
        Err(Refusal::UnprovenSupersession)
    );
    run(&mut settlement, "z", barrier(supersession("y", 2, 30))).unwrap();
    for refused in [
        Command::CommitSuperseded {
            proof: supersession("x", 1, 20),
            range: None,
        },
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
        Command::CommitSuperseded {
            proof: supersession("y", 2, 30),
            range: None,
        },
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
    let mut settlement = limited(0, 3);
    for ordinal in 1..=3 {
        plan(&mut settlement, &format!("s{ordinal}"), ordinal, ordinal).unwrap();
    }
    assert_eq!(
        plan(&mut settlement, "s4", 4, 4),
        Err(Refusal::AdmissionHeld)
    );
    for ordinal in 1..=3 {
        let key = format!("s{ordinal}");
        settle_to_retired(&mut settlement, &key, ordinal, 20);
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
    let mut settlement = limited(1, 4);
    for input in 1..5 {
        let key = format!("n{input}");
        plan(&mut settlement, &key, input, input).unwrap();
        run(&mut settlement, &key, Command::MarkNotSent).unwrap();
    }
    assert!(settlement.input_not_sent(4));

    plan(&mut settlement, "a", 21, 42).unwrap();
    plan(&mut settlement, "b", 21, 43).unwrap();
    keyed_with_receipt(&mut settlement, "a", 2, 20);
    run(&mut settlement, "a", executed(20)).unwrap();
    run(&mut settlement, "b", Command::BindSource(handle(2))).unwrap();
    assert_eq!(
        run(&mut settlement, "b", Command::MarkKeyed),
        Err(Refusal::InputDelivered("a".into()))
    );
    assert_eq!(
        durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 2 }),
        Err(Refusal::SourceLive)
    );

    plan(&mut settlement, "zc", 22, 50).unwrap();
    run(&mut settlement, "zc", Command::MarkNotSent).unwrap();
    plan(&mut settlement, "d", 22, 51).unwrap();
    settle_to_retired(&mut settlement, "d", 1, 50);
    durable(&mut settlement, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();
    assert!(settlement.attempt(&id("d")).is_none());
    assert!(!settlement.input_not_sent(22));

    plan(&mut settlement, "e", 23, 52).unwrap();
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
    let mut settlement = limited(0, 1);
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
    let mut settlement = limited(0, 2);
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
    let mut settlement = limited(0, 4);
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
    let mut settlement = limited(0, 8);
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
    let stale = Supersession::NativeReceipt {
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
            Command::RecordBarrier(Barrier::Superseded(stale))
        ),
        Err(Refusal::UnprovenSupersession)
    );
}

#[cfg(unix)]
mod store {
    use std::sync::Arc;

    use super::*;
    use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Gate, Plan, Step, Watch,
    };
    use crate::services::discord::runtime_store::rename_fault::Armed;
    use adk_test_support::test_support::wait::{WAIT_CAP, join_within};

    pub(super) type Root = (OwnedRuntimeRoot, std::path::PathBuf);

    pub(super) fn owned_root() -> (tempfile::TempDir, Root, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("runtime")).unwrap();
        let root =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(dir.path()).unwrap();
        let file = (dir.path().canonicalize().unwrap())
            .join(format!("runtime/native-settlement/codex/{CHANNEL}.json"));
        let path = dir.path().to_path_buf();
        (dir, (root, path), file)
    }

    fn open(root: &Root, budget: Budget) -> Result<ChannelStore, StoreError> {
        ChannelStore::open(&root.0, &root.1, "codex", CHANNEL, budget)
    }

    fn planned(key: &str, input: u64) -> SettlementEvent {
        SettlementEvent::Plan {
            attempt: id(key),
            ticket: Ticket {
                input,
                generation: 1,
            },
            frame: Frame {
                hash: input,
                offset: 10,
            },
        }
    }

    fn on(key: &str, command: Command) -> SettlementEvent {
        SettlementEvent::Attempt {
            attempt: id(key),
            command,
        }
    }

    pub(super) fn commit(
        store: &mut ChannelStore,
        event: SettlementEvent,
    ) -> Result<Option<u64>, StoreError> {
        store.apply(store.settlement().epoch(), event)?;
        store.wait_commit()
    }

    fn phase(store: &ChannelStore, key: &str) -> Option<&'static str> {
        (store.settlement().attempt(&id(key))).map(|attempt| attempt.phase.name())
    }

    #[test]
    fn a_crash_before_rename_reopens_at_the_last_durable_revision() {
        let (_dir, root, file) = owned_root();
        let mut store = open(&root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        let durable = commit(&mut store, on("a", Command::MarkKeyed)).unwrap();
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
            Err(StoreError::Refused(Refusal::StaleEpoch))
        );
    }

    #[test]
    fn a_corrupt_envelope_is_refused_and_left_in_place() {
        let (_dir, root, file) = owned_root();
        let mut store = open(&root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        drop(store);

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
        let mut store = open(&root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        let gate = Arc::new(Gate::default());
        let watch = Watch::new(
            &dir.path().canonicalize().unwrap(),
            Plan {
                block: Some(gate.clone()),
                ..Plan::default()
            },
        );
        let epoch = store.settlement().epoch();
        let late = store.apply(epoch, on("a", Command::MarkKeyed)).unwrap();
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

    fn drain(file: &std::path::Path) -> serde_json::Value {
        let raw = std::fs::read(file).unwrap();
        let mut snapshot: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        snapshot["state"]["migration_drain"].take()
    }

    #[test]
    fn protected_records_over_the_cap_survive_reopen_and_hold_only_admission() {
        let (_dir, root, file) = owned_root();
        let roomy = Budget {
            debt: 300,
            ..Budget::default()
        };
        let mut store = open(&root, roomy).unwrap();
        for input in 0..257 {
            commit(&mut store, planned(&format!("k{input}"), input + 1)).unwrap();
        }
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert!((0..257).all(|input| phase(&store, &format!("k{input}")).is_some()));
        assert_eq!(
            commit(&mut store, planned("new", 1_000)),
            Err(StoreError::Refused(Refusal::AdmissionHeld))
        );
        let frozen = drain(&file);
        assert_eq!(frozen["attempts"].as_array().unwrap().len(), 257);
        assert_eq!(frozen["inputs"].as_array().unwrap().len(), 257);
        assert_eq!(commit(&mut store, planned("k0", 1)), Ok(None));
        for event in [
            planned("sibling", 1),
            on("k0", Command::BindSource(handle(1))),
            on("k0", Command::MarkKeyed),
            SettlementEvent::CloseSource { ordinal: 2 },
        ] {
            assert_eq!(
                commit(&mut store, event),
                Err(StoreError::Refused(Refusal::AdmissionHeld))
            );
        }
        let failed = Armed::new(&file);
        assert!(matches!(
            commit(&mut store, on("k0", Command::MarkNotSent)),
            Err(StoreError::PublishFailed(_))
        ));
        drop(failed);
        assert_eq!(drain(&file), frozen);
        assert_eq!(phase(&store, "k0"), Some("Planned"));
        commit(&mut store, on("k0", Command::MarkNotSent)).unwrap();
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
        let src = SourceId {
            path: "s".repeat(13 << 18),
            ino: 1,
        };
        let wide = SourceHandle {
            source: src.clone(),
            ..handle(1)
        };
        commit(&mut old, planned("a", 1)).unwrap();
        commit(&mut old, planned("b", 2)).unwrap();
        commit(&mut old, planned("small", 3)).unwrap();
        commit(&mut old, on("a", Command::BindSource(wide))).unwrap();
        commit(&mut old, on("a", Command::MarkKeyed)).unwrap();
        drop(old);

        let budget = Budget {
            debt: 2,
            ..Budget::default()
        };
        let mut store = open(&root, budget).unwrap();
        let frozen = drain(&file);
        assert_eq!(frozen["sources"].as_array().unwrap().len(), 1);
        let bytes = || std::fs::metadata(&file).unwrap().len();
        assert!(bytes() < 12 << 20);
        commit(&mut store, on("small", Command::MarkNotSent)).unwrap();
        drop(store);
        let mut store = open(&root, budget).unwrap();
        let row = Receipt {
            source: src.clone(),
            ..receipt(1, 20)
        };
        commit(&mut store, on("a", Command::RecordReceipt(row))).unwrap();
        assert!(bytes() > 12 << 20);
        assert_eq!(commit(&mut store, on("a", Command::MarkKeyed)), Ok(None));
        assert!(bytes() <= frozen["quota"].as_u64().unwrap());
        assert_eq!(drain(&file), frozen);
        drop(store);

        let mut store = open(&root, Budget::default()).unwrap();
        assert_eq!(drain(&file), frozen);
        assert_eq!(
            store.settlement().provenance(&src, ReceiptKind::User, 20),
            Provenance::Attempt(id("a"))
        );
        assert_eq!(
            commit(&mut store, planned("new", 4)),
            Err(StoreError::Refused(Refusal::AdmissionHeld))
        );
        for command in [executed(20), Command::AckCleanup, Command::Retire] {
            commit(&mut store, on("a", command)).unwrap();
        }
        assert_eq!(drain(&file), frozen);
        commit(&mut store, SettlementEvent::CloseSource { ordinal: 1 }).unwrap();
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
        commit(&mut old, on("seed", Command::BindSource(frozen.clone()))).unwrap();
        commit(&mut old, on("seed", Command::MarkNotSent)).unwrap();
        commit(&mut old, planned("a", 2)).unwrap();
        commit(&mut old, on("a", Command::MarkKeyed)).unwrap();
        drop(old);

        let budget = Budget {
            debt: 0,
            ..Budget::default()
        };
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
            assert_eq!(
                commit(&mut store, on("a", Command::BindSource(invalid))),
                Err(StoreError::Refused(Refusal::AdmissionHeld))
            );
        }
        let row = Receipt {
            source: frozen.source.clone(),
            ..receipt(1, 20)
        };
        for command in [
            Command::BindSource(frozen),
            Command::RecordReceipt(row.clone()),
            executed(20),
        ] {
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
        let mut old = open(&root, Budget::default()).unwrap();
        commit(&mut old, planned("a", 1)).unwrap();
        commit(&mut old, on("a", Command::MarkNotSent)).unwrap();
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
        assert_eq!(
            commit(&mut store, planned("b", 1)),
            Err(StoreError::Refused(Refusal::BelowFloor))
        );
    }

    #[test]
    fn migration_drain_quota_is_a_hard_limit_even_below_the_normal_cap() {
        let (_dir, root, file) = owned_root();
        let mut old = open(&root, Budget::default()).unwrap();
        commit(&mut old, planned("a", 1)).unwrap();
        commit(&mut old, on("a", Command::BindSource(handle(1)))).unwrap();
        commit(&mut old, on("a", Command::MarkKeyed)).unwrap();
        drop(old);
        let budget = Budget {
            debt: 0,
            ..Budget::default()
        };
        let store = open(&root, budget).unwrap();
        let mut state = store.settlement().committed.clone();
        drop(store);
        let raw = std::fs::read(&file).unwrap();
        let mut envelope: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        state.migration_drain.as_mut().unwrap().quota = raw.len() as u64 + 20;
        let hash = blake3::hash(&serde_json::to_vec(&state).unwrap());
        envelope["digest"] = hash.to_hex().to_string().into();
        envelope["state"] = serde_json::to_value(state).unwrap();
        std::fs::write(&file, serde_json::to_vec(&envelope).unwrap()).unwrap();
        let mut store = open(&root, budget).unwrap();
        let event = on("a", Command::RecordReceipt(receipt(1, 20)));
        assert_eq!(
            commit(&mut store, event),
            Err(StoreError::Refused(Refusal::OverBudget))
        );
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
            Err(StoreError::Refused(Refusal::StaleEpoch))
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
        let mut store = open(&root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        let unsynced = Watch::new(
            &dir.path().canonicalize().unwrap(),
            Plan {
                fail: vec![Step::ParentSync],
                ..Plan::default()
            },
        );
        assert!(matches!(
            commit(&mut store, on("a", Command::MarkKeyed)),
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
        let mut store = open(&root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        let huge = "k".repeat(9 << 20);
        assert_eq!(
            commit(&mut store, planned(&huge, 2)),
            Err(StoreError::Refused(Refusal::AdmissionHeld))
        );
        commit(&mut store, on("a", Command::MarkNotSent)).unwrap();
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
        assert_eq!(
            commit(&mut store, planned("small", 2)),
            Err(StoreError::Refused(Refusal::AdmissionHeld))
        );
        commit(&mut store, on(&big, Command::MarkNotSent)).unwrap();
        assert_eq!(phase(&store, &big), None);
        commit(&mut store, planned("small", 2)).unwrap();
    }

    #[test]
    fn passive_and_debt_within_their_own_budgets_still_admit() {
        let (_dir, root, _file) = owned_root();
        let mut store = open(&root, Budget::default()).unwrap();
        let passive = "p".repeat(3 << 20);
        commit(&mut store, planned(&passive, 1)).unwrap();
        commit(&mut store, on(&passive, Command::MarkNotSent)).unwrap();
        commit(&mut store, planned(&"d".repeat(6 << 20), 2)).unwrap();

        commit(&mut store, planned("small", 3)).unwrap();
        assert_eq!(phase(&store, &passive), Some("NotSent"));
    }

    #[test]
    fn a_growing_transition_over_the_candidate_cap_is_refused() {
        let (_dir, root, _file) = owned_root();
        let mut store = open(&root, Budget::default()).unwrap();
        commit(&mut store, planned("a", 1)).unwrap();
        let wide = SourceHandle {
            source: SourceId {
                path: "s".repeat(7 << 20),
                ino: 1,
            },
            ..handle(1)
        };

        assert!(matches!(
            commit(&mut store, on("a", Command::BindSource(wide))),
            Err(StoreError::Refused(_))
        ));
        assert_eq!(phase(&store, "a"), Some("Planned"));
    }

    use crate::services::turn_orchestrator::{
        ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem,
        queued_head::v2_types::AttemptRef,
    };
    use poise::serenity_prelude::ChannelId;
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(super) const NS: &str = "claude/p4b";

    pub(super) fn native(root: &Root, channel: u64) -> ChannelStore {
        ChannelStore::open(&root.0, &root.1, NS, channel, Budget::default()).unwrap()
    }

    async fn reserve(
        root: &Root,
        channel: u64,
    ) -> (ChannelMailboxHandle, AttemptRef, PendingQueueItem) {
        reserve_sources(root, channel, "first", &[42]).await
    }

    pub(super) async fn reserve_sources(
        root: &Root,
        channel: u64,
        nonce: &'static str,
        sources: &'static [u64],
    ) -> (ChannelMailboxHandle, AttemptRef, PendingQueueItem) {
        use crate::services::turn_orchestrator::queued_head::v2_types::PreparedPayload;
        use serde_json::json;
        use sha2::{Digest, Sha256};

        let mailbox = ChannelMailboxRegistry::default().handle(ChannelId::new(channel));
        let path = root.1.join(format!("runtime/queue-{channel}-{nonce}.json"));
        mailbox.v2_adopt(path, NS.into()).await.unwrap();
        let (key, original) = mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            let primary = sources[0];
            let generations: Vec<_> = sources.iter().enumerate().map(|(i, id)|
                json!({"message_id":id,"queued_generation":5+i})).collect();
            let item = serde_json::from_value(json!({
                "author_id":7,"message_id":primary,"channel_id":channel,"text":"original",
                "queued_generation":5,"source_message_ids":sources,
                "source_message_queued_generations":generations
            })).unwrap();
            assert!(owner.enqueue(&item)?);
            let attempt = serde_json::from_value(json!({
                "nonce":nonce,"provider":"claude","source":{"kind":"pre_source"},
                "target":{"host":"herdr","owner":format!("p4b-{channel}"),"root":"/test","execution_nonce":"run"}
            })).unwrap();
            let key = if nonce == "first" {
                owner.reserve_unit(attempt, |i| Some(("a".into(), i.text.clone())))?
            } else {
                let attribution = json!({"native_intent":{"Primary":{
                    "user_message_id":primary,"turn_nonce":"turn","generation":91,"origin":{"id":17}
                }}});
                owner.reserve(attempt, PreparedPayload {
                    frame: item.text.clone(), digest: hex::encode(Sha256::digest(item.text.as_bytes())),
                    attribution, followers: vec![]
                })?
            };
            Ok((key, item))
        }).await.unwrap();
        (mailbox, key, original)
    }

    fn block(root: &Root, channel: u64) -> (Arc<Gate>, Watch) {
        let base = root.1.canonicalize().unwrap();
        let dir = base.join("runtime/native-settlement/claude~p4b");
        let path = dir.join(format!("{channel}.json"));
        let gate = Arc::new(Gate::default());
        let plan = Plan {
            block: Some(gate.clone()),
            ..Plan::default()
        };
        (gate, Watch::new(&path, plan))
    }

    async fn entered(gate: Arc<Gate>) -> bool {
        tokio::task::spawn_blocking(move || gate.wait_entered(WAIT_CAP))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn first_key_waits_for_its_own_sync_and_never_replays() {
        let (_dir, root, _) = owned_root();
        let _env = crate::config::set_agentdesk_root_for_test(&root.1);
        let (ma, ka, a) = reserve(&root, 905401).await;
        let (mb, kb, b) = reserve(&root, 905402).await;
        let mut left = native(&root, 905401);
        let mut right = native(&root, 905402);
        let (gate, watch) = block(&root, 905401);
        let keys = AtomicUsize::new(0);
        let first = left.with_first_key(EPOCH, &ma, &ka, &a, |key, text, _| {
            assert_eq!(key, &ka);
            assert_eq!(text, "original");
            assert_eq!(watch.flushed(Step::ParentSync).len(), 2);
            keys.fetch_add(1, Ordering::SeqCst)
        });
        let other = async {
            let blocked = entered(gate.clone()).await;
            let sibling = right.with_first_key(EPOCH, &mb, &kb, &b, |_, _, _| 1);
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
        let mut attempt = id("first");
        attempt.namespace = NS.into();
        let event = SettlementEvent::Attempt {
            attempt: attempt.clone(),
            command: Command::MarkKeyed,
        };
        assert_eq!(left.wait_commit(), Ok(None));
        assert!(left.commit_new(EPOCH, event.clone()).await.is_err());
        drop(left);
        let mut again = native(&root, 905401);
        let stored = again.settlement().attempt(&attempt).unwrap();
        assert!(stored.phase.may_have_sent());
        assert_eq!(
            again.apply(EPOCH, event),
            Err(StoreError::Refused(Refusal::StaleEpoch))
        );
        let replay = again.with_first_key(EPOCH + 1, &ma, &ka, &a, |_, _, _| {
            keys.fetch_add(1, Ordering::SeqCst)
        });
        let duplicate = StoreError::Refused(Refusal::KeyAlreadyIssued);
        assert_eq!(replay.await, Err(duplicate));
        assert_eq!(keys.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_replaced_nonce_or_changed_original_gets_no_first_key() {
        let (_dir, root, _) = owned_root();
        let _env = crate::config::set_agentdesk_root_for_test(&root.1);
        let (m, key, item) = reserve(&root, 905403).await;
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
        let (gate, _watch) = block(&root, 905403);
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
        assert!(!store.settlement().input_not_sent(42));
    }
}
