//! Strict terminal rows close their run; they never read as a prompt, receipt or foreign barrier.
use super::*;
pub(crate) use crate::services::tui_input::human_frame::history::v2::native::barrier::Supersession;
pub use crate::services::tui_input::human_frame::history::v2::native::proof::{RawWitness, Tail};
use crate::services::tui_o::shadow::identity::{self, RecordFact};

/// The canonical classifier answers a strict terminator with one unnamed Idle and nothing else.
pub(super) fn strict(facts: &[RecordFact]) -> bool {
    matches!(facts, [RecordFact::Idle(None)])
}

/// The hashes the earlier Prompt reading stored as a barrier's foreign row.
pub(super) fn interrupt_hashes(value: &Value) -> Option<Vec<String>> {
    match classify(value)? {
        QueueRecord::Prompt(body) => Some(frame_hashes(&body)),
        _ => None,
    }
}

pub(super) type SupersedingRow<'a> = ((u64, u64), &'a str, &'a [String]);

pub(super) fn superseding(registration: &Registration, rows: &[SupersedingRow<'_>]) -> bool {
    registration.barrier.as_ref().is_some_and(|barrier| {
        rows.iter().any(|(range, row, hashes)| {
            barrier.foreign_range == [range.0, range.1]
                && barrier.foreign_row == *row
                && barrier.foreign_hashes == *hashes
        })
    })
}

/// A superseding registration yields only the Cancelled result its stored barrier names.
pub(super) fn seal(
    registration: &Registration,
    captured: Option<&Barrier>,
    mut evidence: Evidence,
) -> Option<Evidence> {
    let stored = registration.barrier.as_ref();
    let Some(barrier) = stored.or(captured) else {
        return registration.candidate.then_some(evidence);
    };
    if captured.is_some_and(|current| current != barrier) {
        return None;
    }
    let pair = |range: [u64; 2]| Some((range[0], range[1]));
    if evidence.disposition != Disposition::Cancelled
        || evidence.membership_range != pair(barrier.membership_range)
        || evidence.membership_row.as_deref() != Some(barrier.membership_row.as_str())
        || evidence.closer_range != pair(barrier.foreign_range)
    {
        return None;
    }
    evidence.supersedes = Some(Supersession {
        barrier_digest: barrier.digest().ok()?,
        interrupt_row: barrier.foreign_row.clone(),
    });
    Some(evidence)
}

// Receipt identities outlive execution candidacy; unresolved ownership blocks a final decision.
pub(super) fn foreign_prompt(
    registrations: &[Registration],
    binding: &SourceBinding,
    owner: &Registration,
    (membership, member_row): ((u64, u64), Option<&str>),
    (range, row, hashes): ((u64, u64), Option<&str>, &[String]),
) -> Result<Option<Barrier>, ()> {
    let Some(row) = row else { return Err(()) };
    let Some(member_row) = member_row else {
        return Err(());
    };
    let target = &owner.ticket.source.as_ref().ok_or(())?.target;
    let same_execution = |r: &&Registration| {
        r.ticket.channel_id == binding.channel_id && r.ticket.key["attempt"]["target"] == *target
    };
    if registrations.iter().filter(same_execution).any(|r| {
        r.matches(binding)
            && r.receipts.iter().any(|known| known == row)
            && hashes.contains(&r.frame_hash)
    }) {
        return Ok(None);
    }
    if registrations.iter().filter(same_execution).any(|r| {
        r.receipts.iter().any(|known| known == row)
            || ((r.ticket.source.is_none() || r.receipts.is_empty())
                && hashes.contains(&r.frame_hash))
    }) {
        return Err(());
    }
    Ok(Some(Barrier {
        namespace: owner.namespace.clone(),
        ticket: owner.ticket.clone(),
        membership_range: [membership.0, membership.1],
        membership_row: member_row.into(),
        foreign_range: [range.0, range.1],
        foreign_row: row.into(),
        foreign_hashes: hashes.to_vec(),
        through: range.1,
        registrations_fingerprint: String::new(),
    }))
}

/// Checks the bound source and tells whether this row belongs to its root conversation.
pub(super) fn parent_row(binding: &SourceBinding, value: &Value) -> Result<bool, String> {
    let path = &binding.source.path;
    if path.components().any(|p| p.as_os_str() == "subagents") {
        return Err("native prefix requires a parent source".into());
    }
    let session = value["sessionId"].as_str();
    if session.is_some_and(|s| s != binding.source.session_id) {
        return Err("native record belongs to another source".into());
    }
    Ok(!crate::services::tui_turn_state::claude_sidechain_record(
        value,
    ))
}

/// Whether an unterminated tail is one whole strict closer of this source: `Ok(aborted)`.
pub fn raw_closer(binding: &SourceBinding, bytes: &[u8]) -> Result<bool, String> {
    let whole = binding.provider == ShadowProvider::Claude
        && bytes.first() == Some(&b'{')
        && bytes.last() == Some(&b'}')
        && !bytes.contains(&b'\n');
    let value: Value = whole
        .then(|| serde_json::from_slice(bytes).ok())
        .flatten()
        .ok_or("native tail is not one whole record")?;
    if !parent_row(binding, &value)? {
        return Err("native tail requires a parent record".into());
    }
    if !strict(&identity::classify(binding.provider, &value)) {
        return Err("native tail is not a strict closer".into());
    }
    Ok(value["type"] == "user")
}

impl Evidence {
    pub fn matches_classifier_closer(&self, bytes: &[u8]) -> bool {
        if self.disposition != Disposition::Cancelled
            || self.supersedes.is_some()
            || self.raw.is_some()
        {
            return false;
        }
        let (Some(prompt), Some(source), Some(line)) = (
            self.membership_row.as_deref(),
            self.ticket.source.as_ref(),
            bytes
                .strip_suffix(b"\n")
                .filter(|line| !line.contains(&b'\n')),
        ) else {
            return false;
        };
        let Ok(value) = serde_json::from_slice(line) else {
            return false;
        };
        source.provider == "claude"
            && self.closer_range.is_some_and(|(start, end)| {
                self.membership_range
                    .is_some_and(|(_, member_end)| member_end <= start)
                    && end.checked_sub(start) == Some(bytes.len() as u64)
                    && self.range.1 == end
            })
            && crate::services::agent_protocol::claude_record::ClaudeRecord::new(&value)
                .classifier_target_for_prompt(Some(prompt), Some(&source.session_id))
                .is_some()
    }
}

/// Whether the evidence ends inside what the observation authenticated.
pub fn within(observed: &Observation, evidence: &Evidence) -> bool {
    match &evidence.raw {
        None => evidence.range.1 <= observed.through,
        Some(raw) => {
            observed.terminal.as_ref() == Some(raw)
                && raw.tail.through == observed.through
                && raw.registrations_fingerprint == observed.registrations_fingerprint
                && raw.seals(evidence)
        }
    }
}

/// Marks the results the raw closer ended.
pub(super) fn attach(evidence: &mut [Evidence], raw: &RawWitness) {
    for closed in evidence {
        if closed.closer_range == Some(raw.range()) {
            closed.raw = Some(raw.clone());
        }
    }
}
