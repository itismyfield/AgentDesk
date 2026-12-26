use std::time::Instant;

use super::{Activity, Observed, Outcome, Watch, observed};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedBoundary {
    pub source: std::path::PathBuf,
    pub session: String,
    pub through: u64,
    pub grew_at: Instant,
    pub aborted: bool,
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    pub range: Option<((u64, u64), u64)>,
    pub file: (u64, u64),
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
    let facts = match &guard.outcome {
        Outcome::Source { facts, .. } => facts.as_ref(),
        Outcome::Tail(reader) => &reader.facts,
        _ => return Err(NoBoundary::because("no_facts")),
    };
    if facts.pending_receipt() {
        return Err(NoBoundary {
            reason: "pending_receipt",
            owed_inputs: facts.owed_inputs(),
        });
    }
    let aborted = (facts.last_close_aborted()).ok_or(NoBoundary::because("opener_unread"))?;
    Ok(ClosedBoundary {
        source: facts.binding().source.path.clone(),
        session: facts.binding().source.session_id.clone(),
        through: guard.through,
        grew_at: guard.grew_at,
        aborted,
        ended_at: facts.last_closed_at,
        range: facts.last_closed_range(),
        file: (facts.binding().source.dev, facts.binding().source.ino),
    })
}
