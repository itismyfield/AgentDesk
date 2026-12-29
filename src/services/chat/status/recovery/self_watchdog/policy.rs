pub const CHECK_INTERVAL: Duration = Duration::from_secs(30);
pub const TCP_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_FAILURES: u32 = 3;
pub const STARTUP_GRACE: Duration = Duration::from_secs(30);
pub const BLACKOUT_LIMIT: Duration = Duration::from_secs(300);
pub const DUMP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WatchdogMode {
    Enforce,
    Observe,
}

impl WatchdogMode {
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("observe") => Self::Observe,
            _ => Self::Enforce,
        }
    }
}

use std::time::{Duration, Instant};

use crate::services::hang_forensics::{
    Breadcrumbs, HealthProbeOutcome, HealthVerdict, RuntimeLiveness, classify_health,
};

#[derive(Debug, Clone, Copy)]
pub struct WatchdogPolicy {
    pub check_interval: Duration,
    pub probe_limit: Duration,
    pub blackout_limit: Duration,
    pub dump_limit: Duration,
    pub max_failures: u32,
    pub db_recent_limit_ms: u64,
    pub runtime_stale_limit_ms: u64,
}

impl WatchdogPolicy {
    pub const DEFAULT: Self = Self {
        check_interval: CHECK_INTERVAL,
        probe_limit: TCP_TIMEOUT,
        blackout_limit: BLACKOUT_LIMIT,
        dump_limit: DUMP_TIMEOUT,
        max_failures: MAX_FAILURES,
        db_recent_limit_ms: 5_000,
        runtime_stale_limit_ms: crate::services::hang_forensics::RUNTIME_TICK_STALE_MS,
    };
}

#[derive(Debug, Clone, Copy)]
pub struct WatchdogState {
    pub observed_failures: u32,
    pub fast_failures: u32,
    pub monitoring_started_at: Instant,
    pub last_response_at: Option<Instant>,
    pub previous: Option<Breadcrumbs>,
}

impl WatchdogState {
    pub fn new(monitoring_started_at: Instant) -> Self {
        Self {
            observed_failures: 0,
            fast_failures: 0,
            monitoring_started_at,
            last_response_at: None,
            previous: None,
        }
    }

    pub fn deadline(&self, policy: &WatchdogPolicy) -> Instant {
        self.last_response_at.unwrap_or(self.monitoring_started_at) + policy.blackout_limit
    }

    pub fn blackout_at(&self, observed_at: Instant) -> Duration {
        observed_at
            .saturating_duration_since(self.last_response_at.unwrap_or(self.monitoring_started_at))
    }
}

#[derive(Debug)]
pub enum WatchdogEvent {
    ProbeFinished {
        outcome: HealthProbeOutcome,
        observed_at: Instant,
        current: Breadcrumbs,
        liveness: RuntimeLiveness,
    },
    SilenceDeadlineReached {
        observed_at: Instant,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Responsive,
    RuntimeStalled,
    ListenerGone,
    RequestFailed,
    HandlerDbProgress,
    HandlerNoProgressObserved,
    NoBeacon,
    HealthResponseBlackoutLimit,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Responsive => "responsive",
            Self::RuntimeStalled => "runtime_stalled_3",
            Self::ListenerGone => "listener_gone_3",
            Self::RequestFailed => "request_failed_3",
            Self::HandlerDbProgress => "handler_db_progress",
            Self::HandlerNoProgressObserved => "handler_no_progress_observed",
            Self::NoBeacon => "no_beacon",
            Self::HealthResponseBlackoutLimit => "health_response_blackout_limit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Continue(Reason),
    Warn(Reason),
    Exit(Reason),
}

impl Decision {
    pub fn action(self) -> &'static str {
        match self {
            Self::Continue(_) => "continue",
            Self::Warn(_) => "warn",
            Self::Exit(_) => "exit",
        }
    }

    pub fn reason(self) -> Reason {
        match self {
            Self::Continue(reason) | Self::Warn(reason) | Self::Exit(reason) => reason,
        }
    }
}

pub fn db_progress(
    previous: Option<&Breadcrumbs>,
    current: &Breadcrumbs,
    recent_limit_ms: u64,
) -> bool {
    previous.is_some_and(|previous| current.db_probes_started > previous.db_probes_started)
        || current
            .last_db_ok_age_ms
            .is_some_and(|age| age <= recent_limit_ms)
}

pub fn reduce(
    policy: &WatchdogPolicy,
    mut state: WatchdogState,
    event: WatchdogEvent,
) -> (WatchdogState, Decision) {
    let deadline = state.deadline(policy);
    let (outcome, observed_at, current, liveness) = match event {
        WatchdogEvent::ProbeFinished {
            outcome,
            observed_at,
            current,
            liveness,
        } => (outcome, observed_at, current, liveness),
        WatchdogEvent::SilenceDeadlineReached { observed_at } => {
            let decision = if observed_at >= deadline {
                Decision::Exit(Reason::HealthResponseBlackoutLimit)
            } else {
                Decision::Continue(Reason::NoBeacon)
            };
            return (state, decision);
        }
    };
    let verdict = classify_health(&outcome, liveness, &current);
    let progress = db_progress(state.previous.as_ref(), &current, policy.db_recent_limit_ms);
    state.previous = Some(current);
    if verdict == HealthVerdict::Responsive {
        if observed_at > deadline {
            return (state, Decision::Exit(Reason::HealthResponseBlackoutLimit));
        }
        state.observed_failures = 0;
        state.fast_failures = 0;
        state.last_response_at = Some(observed_at);
        return (state, Decision::Continue(Reason::Responsive));
    }
    state.observed_failures = state.observed_failures.saturating_add(1);
    let (reason, fast) = match verdict {
        HealthVerdict::Responsive => (Reason::Responsive, false),
        HealthVerdict::RuntimeStalled => (Reason::RuntimeStalled, true),
        HealthVerdict::ListenerGone => (Reason::ListenerGone, true),
        HealthVerdict::ConnectionResetBeforeRequest => (Reason::RequestFailed, true),
        HealthVerdict::HandlerBlockedOnDb | HealthVerdict::HandlerSlowDbIdle if progress => {
            (Reason::HandlerDbProgress, false)
        }
        HealthVerdict::HandlerBlockedOnDb | HealthVerdict::HandlerSlowDbIdle => {
            (Reason::HandlerNoProgressObserved, false)
        }
        HealthVerdict::UndeterminedNoBeacon => (Reason::NoBeacon, false),
    };
    state.fast_failures = if fast {
        state.fast_failures.saturating_add(1)
    } else {
        0
    };
    let decision = if observed_at >= deadline {
        Decision::Exit(Reason::HealthResponseBlackoutLimit)
    } else if state.fast_failures >= policy.max_failures {
        Decision::Exit(reason)
    } else {
        Decision::Warn(reason)
    };
    (state, decision)
}

#[cfg(test)]
mod tests;
