use super::*;

#[test]
fn reachable_grace_keeps_pending_on_the_wire() {
    let verdict = observe_rowless_channel(
        6300,
        vec![
            obligation(0, 100, 119),
            obligation(100, 200, 80),
            obligation(200, 300, 70),
        ],
        unproven_incarnation(),
        vec![receipt((100, 300), GENERATION)],
    );
    let wire = serde_json::to_value(RelayVerdictReport::of(&verdict, true)).unwrap();
    println!("coverage wire: {wire}");
    assert_eq!(wire["verdict"], "reachable");
    assert_eq!(wire["coverage"]["pending_ranges"], 3);
    assert_eq!(wire["coverage"]["uncovered_ranges"], 1);
    assert_eq!(wire["coverage"]["unproven_ranges"], 2);
}

fn project(case: &Case, now: u64) -> RelayVerdict {
    let (in_band, coverage) = evaluate_reachability(ReachabilityInputs {
        provider: &provider(),
        divergence: case.divergence,
        ledger: case.ledger.as_ref(),
        ledger_present: case.ledger_present,
        ledger_observed_at_epoch_ms: case.ledger_observed_at_epoch_ms,
        executor: case.executor,
        receipts: &case.receipts,
        transcript: case.transcript,
        read_truncated: case.read_truncated,
        placeholder_present: case.placeholder_present,
        now_epoch_ms: now,
        process_started_at_epoch_ms: PROCESS_STARTED_MS,
    });
    RelayVerdict { in_band, coverage }
}

fn counts(verdict: &RelayVerdict) -> (Option<u32>, Option<u32>, Option<u32>) {
    let c = &verdict.coverage;
    (c.uncovered_ranges, c.unproven_ranges, c.pending_ranges)
}

#[test]
fn absent_store_is_uncovered_but_unreadable_is_not_zero() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("receipts.json");
    let mut case = Case {
        ledger: Some(ledger_with(
            vec![obligation(0, 100, 119)],
            proven_incarnation(),
        )),
        receipts: read_receipt_index_at(&path),
        ..Case::default()
    };
    assert_eq!(counts(&project(&case, NOW_MS)), (Some(1), Some(0), Some(1)));
    std::fs::write(&path, b"not-json").unwrap();
    case.receipts = read_receipt_index_at(&path);
    let verdict = project(&case, NOW_MS);
    assert_eq!(verdict.label(), "unknown");
    assert_eq!(verdict.coverage.observation_state, "unreadable");
    assert_eq!(counts(&verdict), (None, None, None));
    let wire = serde_json::to_value(RelayVerdictReport::of(&verdict, true)).unwrap();
    println!("unreadable wire: {wire}");
    assert!(wire["coverage"]["pending_ranges"].is_null());
    case.receipts = ReceiptIndexRead::Absent;
    case.ledger = None;
    assert_eq!(
        project(&case, NOW_MS).coverage.observation_state,
        "unreadable"
    );
}
