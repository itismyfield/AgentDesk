use std::time::{Duration, Instant};

pub const DRIFT_STATE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub struct DriftState {
    first_seen_at: Instant,
    pub last_touched_at: Instant,
    last_warn_at: Option<Instant>,
    suppressed_count: u64,
}

impl DriftState {
    pub fn new(now: Instant) -> Self {
        Self {
            first_seen_at: now,
            last_touched_at: now,
            last_warn_at: None,
            suppressed_count: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarnDecision {
    /// Whether the caller should emit a WARN now.
    pub emit: bool,
    /// Number of WARNs suppressed since the last emitted one (0 on the first
    /// emit). Carried in the re-emitted WARN so the burst is quantified.
    pub suppressed_count: u64,
    /// Seconds since the drift was first observed for this session.
    pub drift_age_secs: u64,
    /// Seconds since the preceding emission, or zero for the first.
    pub since_previous_log_secs: u64,
}

/// Pure rate-limiter core (time injected) so the suppression policy is unit
/// testable without wall-clock dependence. Mutates `state` in place.
pub fn decide_drift_warn(state: &mut DriftState, now: Instant, interval: Duration) -> WarnDecision {
    state.last_touched_at = now;
    let drift_age_secs = now.saturating_duration_since(state.first_seen_at).as_secs();
    let elapsed = now.saturating_duration_since(state.last_warn_at.unwrap_or(now));
    let emit = state.last_warn_at.is_none() || elapsed >= interval;
    let suppressed_count = if emit {
        state.last_warn_at = Some(now);
        std::mem::take(&mut state.suppressed_count)
    } else {
        state.suppressed_count = state.suppressed_count.saturating_add(1);
        state.suppressed_count
    };
    WarnDecision {
        emit,
        suppressed_count,
        drift_age_secs,
        since_previous_log_secs: elapsed.as_secs(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DRIFT_WARN_COOLDOWN: Duration = Duration::from_secs(300);
    #[test]
    fn drift_warn_first_emits_then_suppresses_then_reemits() {
        let start = Instant::now();
        let mut state = DriftState::new(start);

        // First occurrence emits immediately, zero suppressed.
        let d0 = decide_drift_warn(&mut state, start, DRIFT_WARN_COOLDOWN);
        assert!(d0.emit, "first drift WARN must emit immediately");
        assert_eq!(d0.suppressed_count, 0);

        // Within the cooldown: suppressed, count accumulates.
        let t1 = start + Duration::from_secs(1);
        let d1 = decide_drift_warn(&mut state, t1, DRIFT_WARN_COOLDOWN);
        assert!(!d1.emit);
        assert_eq!(d1.suppressed_count, 1);
        let t2 = start + Duration::from_secs(2);
        let d2 = decide_drift_warn(&mut state, t2, DRIFT_WARN_COOLDOWN);
        assert!(!d2.emit);
        assert_eq!(d2.suppressed_count, 2);

        // After the cooldown: re-emit, carrying the accumulated suppressed count,
        // then reset.
        let t3 = start + Duration::from_secs(300);
        let d3 = decide_drift_warn(&mut state, t3, DRIFT_WARN_COOLDOWN);
        assert!(d3.emit, "WARN must re-emit after the cooldown window");
        assert_eq!(
            d3.suppressed_count, 2,
            "re-emit carries the suppressed count"
        );
        assert!(d3.drift_age_secs >= DRIFT_WARN_COOLDOWN.as_secs());

        // The next suppression window starts fresh.
        let t4 = t3 + Duration::from_secs(1);
        let d4 = decide_drift_warn(&mut state, t4, DRIFT_WARN_COOLDOWN);
        assert!(!d4.emit);
        assert_eq!(d4.suppressed_count, 1);
    }

    #[test]
    fn drift_warn_sessions_are_independent() {
        let _serial = DRIFT_TEST_LOCK.blocking_lock();
        reset_drift_state_for_tests();
        // Two distinct sessions each get their own immediate first emit.
        assert!(should_emit_drift_warn("tmux-a").emit);
        assert!(should_emit_drift_warn("tmux-b").emit);
        // Second hit on A within the window is suppressed (independent of B).
        assert!(!should_emit_drift_warn("tmux-a").emit);
        reset_drift_state_for_tests();
    }

}
