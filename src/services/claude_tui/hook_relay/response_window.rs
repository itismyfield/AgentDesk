use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::services::claude_tui::hook_server::relay_receipts::DELIVERY_TTL;

pub(super) fn budget_millis(respond_until: Instant) -> u64 {
    let left = respond_until.saturating_duration_since(Instant::now());
    left.min(DELIVERY_TTL)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(super) fn respond_by(published_at: DateTime<Utc>, timeout_millis: u64) -> DateTime<Utc> {
    let window = i64::try_from(timeout_millis)
        .ok()
        .and_then(chrono::Duration::try_milliseconds);
    window
        .and_then(|window| published_at.checked_add_signed(window))
        .unwrap_or(published_at)
}

pub(super) fn may_publish(respond_by: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    respond_by.is_some_and(|respond_by| now < respond_by)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DeadlineObservation {
    pub(super) first: Option<Instant>,
    pub(super) published: Option<Instant>,
    pub(super) waited: Option<Instant>,
}

#[cfg(test)]
thread_local! {
    pub(super) static DEADLINES: std::cell::Cell<DeadlineObservation> = Default::default();
}

#[cfg(test)]
fn observe(record: impl FnOnce(&mut DeadlineObservation)) {
    DEADLINES.with(|cell| {
        let mut seen = cell.get();
        record(&mut seen);
        cell.set(seen);
    });
}

pub(super) fn first_deadline(deadline: Instant) -> Instant {
    #[cfg(test)]
    observe(|seen| seen.first = Some(deadline));
    deadline
}

pub(super) fn published_now() -> DateTime<Utc> {
    #[cfg(test)]
    observe(|seen| seen.published = Some(Instant::now()));
    Utc::now()
}

pub(super) fn caller_deadline_passed(started: Instant, timeout: Duration) -> bool {
    #[cfg(test)]
    observe(|seen| seen.waited = Some(started + timeout));
    started.elapsed() >= timeout
}
