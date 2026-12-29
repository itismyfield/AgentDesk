use super::{Activity, Observed, Watch, observed};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedBoundary {
    pub aborted: bool,
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    pub range: Option<((u64, u64), u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoBoundary {
    pub reason: &'static str,
    pub owed_inputs: usize,
}

impl NoBoundary {
    pub(super) const fn because(reason: &'static str) -> Self {
        Self {
            reason,
            owed_inputs: 0,
        }
    }
}

pub(super) fn closed_boundary(
    guard: &Watch,
    answer: Observed,
) -> Result<ClosedBoundary, NoBoundary> {
    if answer != observed(Activity::Idle, "closed") {
        return Err(NoBoundary::because(answer.reason));
    }
    let facts = guard.facts().ok_or(NoBoundary::because("no_facts"))?;
    if facts.pending_receipt() {
        return Err(NoBoundary {
            reason: "pending_receipt",
            owed_inputs: facts.owed_inputs(),
        });
    }
    let aborted = (facts.last_close_aborted()).ok_or(NoBoundary::because("opener_unread"))?;
    Ok(ClosedBoundary {
        aborted,
        ended_at: facts.last_closed_at,
        range: facts.last_closed_range(),
    })
}
