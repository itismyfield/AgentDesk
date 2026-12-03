use super::*;

fn crumbs(started: u64) -> Breadcrumbs {
    Breadcrumbs {
        db_in_flight: 0,
        db_probes_started: started,
        db_probes_failed: 0,
        last_db_ok_age_ms: None,
        last_db_err_age_ms: None,
        runtime_ticks: 50,
        runtime_tick_age_ms: Some(10),
        runtime_workers: 1,
    }
}

fn event(verdict: HealthVerdict, observed_at: Instant, progress: bool) -> WatchdogEvent {
    let mut current = crumbs(if progress { 101 } else { 100 });
    let liveness = match verdict {
        HealthVerdict::RuntimeStalled | HealthVerdict::Responsive => {
            current.runtime_tick_age_ms = Some(5_001);
            RuntimeLiveness::Stalled { age_ms: 5_001 }
        }
        HealthVerdict::UndeterminedNoBeacon => {
            current.runtime_tick_age_ms = None;
            RuntimeLiveness::Unknown
        }
        _ => RuntimeLiveness::Scheduling { age_ms: 10 },
    };
    if verdict == HealthVerdict::HandlerBlockedOnDb {
        current.db_in_flight = 1;
    }
    let outcome = match verdict {
        HealthVerdict::Responsive => HealthProbeOutcome::Responded { elapsed_ms: 1 },
        HealthVerdict::ListenerGone => HealthProbeOutcome::ConnectFailed {
            elapsed_ms: 1,
            error: "closed listener".into(),
        },
        HealthVerdict::ConnectionResetBeforeRequest => HealthProbeOutcome::RequestFailed {
            elapsed_ms: 1,
            error: "write failed".into(),
        },
        _ => HealthProbeOutcome::NoResponse {
            elapsed_ms: 1,
            error: "no bytes".into(),
        },
    };
    WatchdogEvent::ProbeFinished {
        outcome,
        observed_at,
        current,
        liveness,
    }
}

#[test]
fn a_response_at_deadline_is_observed_before_blackout_expires() {
    let policy = WatchdogPolicy::DEFAULT;
    let start = Instant::now();
    let initial = WatchdogState::new(start);
    let deadline = initial.deadline(&policy);
    let (state, decision) = reduce(
        &policy,
        initial,
        event(HealthVerdict::Responsive, deadline, false),
    );
    assert_eq!(decision, Decision::Continue(Reason::Responsive));
    assert_eq!(state.last_response_at, Some(deadline));
    assert_eq!(state.deadline(&policy), deadline + policy.blackout_limit);
}
