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
    );
    let wire = serde_json::to_value(RelayVerdictReport::of(&verdict, true)).unwrap();
    println!("coverage wire: {wire}");
    assert_eq!(wire["verdict"], "reachable");
    assert_eq!(wire["coverage"]["pending_ranges"], 3);
    assert_eq!(wire["coverage"]["uncovered_ranges"], 3);
    assert_eq!(wire["coverage"]["unproven_ranges"], 0);
}

fn project(case: &Case, now: u64) -> RelayVerdict {
    let (in_band, coverage) = evaluate_reachability(ReachabilityInputs {
        ledger: case.ledger.as_ref(),
        ledger_present: case.ledger_present,
        ledger_observed_at_epoch_ms: case.ledger_observed_at_epoch_ms,
        executor: case.executor,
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
fn an_owed_range_is_counted_but_an_unreadable_ledger_is_not_zero() {
    let mut case = Case {
        ledger: Some(ledger_with(
            vec![obligation(0, 100, 119)],
            proven_incarnation(),
        )),
        ..Case::default()
    };
    assert_eq!(counts(&project(&case, NOW_MS)), (Some(1), Some(0), Some(1)));
    case.ledger = None;
    let verdict = project(&case, NOW_MS);
    assert_eq!(verdict.label(), "unknown");
    assert_eq!(verdict.coverage.observation_state, "unreadable");
    assert_eq!(counts(&verdict), (None, None, None));
    let wire = serde_json::to_value(RelayVerdictReport::of(&verdict, true)).unwrap();
    println!("unreadable wire: {wire}");
    assert!(wire["coverage"]["pending_ranges"].is_null());
}
