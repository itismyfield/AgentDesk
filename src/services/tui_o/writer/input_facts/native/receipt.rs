//! Exact membership facts share the authenticated projection's byte pass.
use super::*;
use crate::services::tui_o::shadow::identity::record_is_compact_summary;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct MembershipReceipt {
    pub joined: bool,
    namespace: String,
    ticket: Ticket,
    row: String,
    kind: String,
    range: (u64, u64),
    frame_hash: String,
    row_digest: String,
}
impl MembershipReceipt {
    pub fn identity(&self) -> (&str, &Ticket) {
        (&self.namespace, &self.ticket)
    }
    pub fn record(&self) -> (&str, &str, (u64, u64), &str) {
        (&self.kind, &self.row, self.range, &self.frame_hash)
    }
}

pub(super) struct Fact {
    pub(super) row: String,
    kind: String,
    pub(super) range: (u64, u64),
    pub(super) hashes: Vec<String>,
    digest: String,
}
pub(super) fn exact_hashes(body: &str) -> Vec<String> {
    let mut hashes = vec![format!("{:x}", Sha256::digest(body.as_bytes()))];
    if let Some(inner) = crate::services::claude_tui::busy_inject::pasted_inner(body) {
        hashes.push(format!("{:x}", Sha256::digest(inner.as_bytes())));
    }
    hashes
}
pub(super) fn read(value: &Value, line: &[u8], range: (u64, u64)) -> Option<Fact> {
    if record_is_compact_summary(value) {
        return None;
    }
    let (kind, row, body) = receipt_body(value)?;
    let hashes = exact_hashes(&body);
    let mut digest = Sha256::new();
    digest.update(line);
    digest.update(b"\n");
    Some(Fact {
        row: row.into(),
        kind: kind.into(),
        range,
        hashes,
        digest: format!("{:x}", digest.finalize()),
    })
}

impl Fact {
    pub(super) fn rollout(line: &[u8], range: (u64, u64), hash: String) -> Self {
        let digest = format!(
            "{:x}",
            Sha256::new()
                .chain_update(line)
                .chain_update(b"\n")
                .finalize()
        );
        Self {
            row: format!("{}:{digest}", range.0),
            kind: "user".into(),
            range,
            hashes: vec![hash],
            digest,
        }
    }
    pub(super) fn is_command(&self) -> bool {
        self.kind == "command"
    }
}
/// A row with an id needs its recorded receipt; an absorption without one needs the ticket's
/// single exact enqueue after its offset.
pub(super) fn exact(facts: &[&Fact], registration: &Registration, row: Option<&str>) -> bool {
    if let Some(row) = row {
        return registration.receipts.iter().any(|known| known == row);
    }
    let offset = registration
        .ticket
        .source
        .as_ref()
        .map_or(u64::MAX, |s| s.offset);
    let enqueue = |f: &&&Fact| f.kind == "enqueue" && f.range.0 >= offset;
    let hash = |f: &&&Fact| f.hashes.contains(&registration.exact_frame_hash);
    facts.iter().filter(enqueue).filter(hash).count() == 1
}

/// More than one row of a kind after the ticket's offset carries its exact hash.
pub(super) fn repeated(facts: &[&Fact], registration: &Registration) -> bool {
    let offset = registration
        .ticket
        .source
        .as_ref()
        .map_or(u64::MAX, |s| s.offset);
    ["user", "command", "enqueue"].iter().any(|kind| {
        let same = |f: &&&Fact| f.kind == *kind && f.range.0 >= offset;
        let hash = |f: &&&Fact| f.hashes.contains(&registration.exact_frame_hash);
        facts.iter().filter(same).filter(hash).count() > 1
    })
}
pub(super) fn candidates(
    binding: &SourceBinding,
    facts: &[&Fact],
    registrations: &[Registration],
    closed_through: u64,
) -> Vec<MembershipReceipt> {
    let eligible: Vec<_> = registrations.iter().filter(|r| !r.not_sent).collect();
    if eligible.is_empty() {
        return Vec::new();
    }
    let confirmed_rows: std::collections::HashSet<_> = registrations
        .iter()
        .flat_map(|r| r.receipts.iter())
        .collect();
    let mut result = Vec::new();
    let mut rows = std::collections::HashMap::new();
    let mut duplicates = std::collections::HashSet::new();
    for fact in facts {
        if fact.row.is_empty() {
            continue;
        }
        if rows
            .insert(&fact.row, fact.range)
            .is_some_and(|old| old != fact.range)
        {
            duplicates.insert(&fact.row);
        }
    }
    for fact in facts {
        if !matches!(fact.kind.as_str(), "user" | "command") {
            continue;
        }
        if confirmed_rows.contains(&fact.row) {
            continue;
        }
        // Rows before a ticket's offset are never its candidates, so they name no hold.
        let held = |step| {
            for r in eligible
                .iter()
                .filter(|r| r.candidate && owns_after(r, fact))
            {
                let note = format!("{} row {} at {}", fact.kind, fact.row, fact.range.0);
                super::receipt_note::held(binding.channel_id, (Some(&r.ticket), 0), step, &note);
            }
        };
        if duplicates.contains(&fact.row) {
            held("duplicate_row");
            continue;
        }
        let owners: Vec<_> = eligible
            .iter()
            .copied()
            .filter(|r| {
                fact.hashes.contains(&r.exact_frame_hash)
                    && (r.ticket.source.is_none()
                        || r.receipts.is_empty()
                        || (facts.iter().any(|known| r.receipts.contains(&known.row))
                            && !facts.iter().any(|known| {
                                r.receipts.contains(&known.row) && known.kind == fact.kind
                            })))
                    && (r.ticket.source.is_none()
                        || (r.matches(binding)
                            && r.ticket
                                .source
                                .as_ref()
                                .is_some_and(|s| s.offset <= fact.range.0)))
            })
            .collect();
        let [owner] = owners.as_slice() else {
            held(if owners.is_empty() {
                "no_owner"
            } else {
                "ambiguous_owner"
            });
            continue;
        };
        if !owner.candidate {
            continue;
        }
        if !owner.matches(binding) {
            held("binding_mismatch");
            continue;
        }
        let offset = owner.ticket.source.as_ref().map_or(u64::MAX, |s| s.offset);
        let matching = |other: &&Fact| {
            other.range.0 >= offset && other.hashes.contains(&owner.exact_frame_hash)
        };
        if facts
            .iter()
            .copied()
            .filter(matching)
            .filter(|other| other.kind == fact.kind)
            .count()
            != 1
            || facts
                .iter()
                .copied()
                .filter(matching)
                .filter(|other| other.kind == "enqueue")
                .count()
                > 1
        {
            held("repeated_body");
            continue;
        }
        let Some(observed_hash) = fact.hashes.iter().find(|h| *h == &owner.exact_frame_hash) else {
            continue;
        };
        result.push(MembershipReceipt {
            joined: false,
            namespace: owner.namespace.clone(),
            ticket: owner.ticket.clone(),
            row: fact.row.clone(),
            kind: fact.kind.clone(),
            range: fact.range,
            frame_hash: observed_hash.clone(),
            row_digest: fact.digest.clone(),
        });
    }
    // A waiting ticket with prompts after its offset but none carrying its exact body.
    let prompt = |f: &&&Fact| matches!(f.kind.as_str(), "user" | "command");
    for r in super::receipt_note::pending(binding.channel_id, registrations)
        .into_iter()
        .filter(|r| r.matches(binding))
    {
        let offset = r.ticket.source.as_ref().map_or(u64::MAX, |s| s.offset);
        let later = facts.iter().filter(prompt).filter(|f| f.range.0 >= offset);
        if !facts.iter().filter(prompt).any(|f| owns_after(r, f)) && later.clone().count() > 0 {
            let warn = later.clone().any(|f| f.range.1 <= closed_through);
            let note = format!("{} prompt rows after offset {offset}", later.count());
            super::receipt_note::report(
                binding.channel_id,
                (Some(&r.ticket), 0),
                "no_exact_row",
                &note,
                warn,
            );
        }
    }
    result
}

/// The row carries the ticket's exact body at or after its offset; earlier rows are never its own.
fn owns_after(r: &Registration, fact: &Fact) -> bool {
    fact.hashes.contains(&r.exact_frame_hash)
        && (r.ticket.source.as_ref()).is_none_or(|s| s.offset <= fact.range.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use serde_json::json;
    fn fixture(channel: u64) -> (crate::config::TestRuntimeRootGuard, Fixture, SourceBinding) {
        let guard = crate::config::TestRuntimeRootGuard::new();
        let f = Fixture::at(guard.path().join("runtime/receipt.json"), channel, true);
        let source = f.ticket.source.as_ref().unwrap();
        let binding = SourceBinding {
            channel_id: f.ticket.channel_id,
            provider: super::super::ShadowProvider::Claude,
            source: crate::services::tui_o::shadow::SourceId {
                session_id: source.session_id.clone(),
                path: source.transcript.clone(),
                dev: source.file[0],
                ino: source.file[1],
            },
        };
        (guard, f, binding)
    }

    #[test]
    fn native_8148_receipt_exact_fact_rejects_normalized_mixed_meta_and_duplicate_uuid() {
        let (_guard, f, binding) = fixture(81489981);
        let regs = f.history.native_classification_registrations().unwrap();
        for (body, meta, count) in [
            (json!("한국어 원본 입력"), false, 1),
            (
                json!(
                    "<pasted_content id=\"abcd\">\n한국어 원본 입력\n</pasted_content id=\"abcd\">"
                ),
                false,
                1,
            ),
            (json!(" 한국어 원본 입력 "), false, 0),
            (
                json!([{"type":"text","text":"한국어 원본 입력"},{"type":"image"}]),
                false,
                0,
            ),
            (json!("한국어 원본 입력"), true, 0),
        ] {
            let row = json!({"type":"user","uuid":"own","isMeta":meta,"message":{"content":body}});
            let line = serde_json::to_vec(&row).unwrap();
            let fact = read(&row, &line, (0, line.len() as u64 + 1));
            let facts: Vec<_> = fact.iter().collect();
            assert_eq!(candidates(&binding, &facts, &regs, 0).len(), count, "{row}");
            if let Some(mut second) = read(&row, &line, (1, line.len() as u64 + 2)) {
                second.range.0 += 1;
                assert!(
                    candidates(&binding, &[fact.as_ref().unwrap(), &second], &regs, 0).is_empty()
                );
            }
        }
        let mut unresolved = regs.clone();
        std::sync::Arc::make_mut(&mut unresolved[0]).ticket.source = None;
        let row = json!({"type":"user","uuid":"own","message":{"content":"한국어 원본 입력"}});
        let fact = read(&row, b"row", (0, 4)).unwrap();
        assert!(candidates(&binding, &[&fact], &unresolved, 0).is_empty());
        unresolved.extend(regs);
        unresolved.reverse();
        assert!(candidates(&binding, &[&fact], &unresolved, 0).is_empty());
    }

    #[test]
    fn native_9054_closed_registration_does_not_offer_or_reassign_membership() {
        let (_guard, f, binding) = fixture(90549801);
        let active = f.history.native_classification_registrations().unwrap();
        let mut closed = active.clone();
        std::sync::Arc::make_mut(&mut closed[0]).candidate = false;
        let row = json!({"type":"user","uuid":"old","message":{"content":"한국어 원본 입력"}});
        let line = serde_json::to_vec(&row).unwrap();
        let fact = read(&row, &line, (0, line.len() as u64 + 1)).unwrap();
        assert!(candidates(&binding, &[&fact], &closed, fact.range.1).is_empty());
        assert!(super::super::receipt_note::pending(binding.channel_id, &closed).is_empty());
        assert_eq!(
            candidates(&binding, &[&fact], &active, fact.range.1).len(),
            1
        );
        closed.extend(active);
        assert!(candidates(&binding, &[&fact], &closed, fact.range.1).is_empty());
    }

    #[test]
    fn native_9054_missing_exact_row_defers_then_warns_at_close_without_claiming_combined_body() {
        let (_guard, f, binding) = fixture(90549802);
        let regs = f.history.native_classification_registrations().unwrap();
        let row = json!({"type":"user","uuid":"combined","message":{"content":"한국어 원본 입력\n다른 입력"}});
        let line = serde_json::to_vec(&row).unwrap();
        let fact = read(&row, &line, (0, line.len() as u64 + 1)).unwrap();
        let log = tempfile::NamedTempFile::new().unwrap();
        crate::logging::test_capture::pin_callsite_interest();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(log.reopen().unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            assert!(candidates(&binding, &[&fact], &regs, 0).is_empty());
            let first = std::fs::read_to_string(log.path()).unwrap();
            assert!(first.contains("native membership receipt deferred"));
            assert!(!first.contains("native membership receipt held"));
            for _ in 0..2 {
                assert!(candidates(&binding, &[&fact], &regs, fact.range.1).is_empty());
            }
        });
        let final_log = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(
            final_log.matches("native membership receipt held").count(),
            1
        );
    }
}
