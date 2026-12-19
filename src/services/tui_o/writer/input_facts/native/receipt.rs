//! Exact membership facts share the authenticated projection's byte pass.
use super::*;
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
    classifier_task: bool,
}
pub(super) fn exact_body(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) if !blocks.is_empty() => blocks
            .iter()
            .map(|b| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
            .collect::<Option<Vec<_>>>()
            .map(|texts| texts.join("\n")),
        _ => None,
    }
}
pub(super) fn exact_hashes(body: &str) -> Vec<String> {
    let mut hashes = vec![format!("{:x}", Sha256::digest(body.as_bytes()))];
    if let Some(inner) = crate::services::claude_tui::busy_inject::pasted_inner(body) {
        hashes.push(format!("{:x}", Sha256::digest(inner.as_bytes())));
    }
    hashes
}
pub(super) fn read(
    value: &Value,
    line: &[u8],
    range: (u64, u64),
    classifier_task: bool,
) -> Option<Fact> {
    if (value["isMeta"] == true && !classifier_task)
        || value["isSidechain"] == true
        || crate::services::tui_o::shadow::identity::record_is_compact_summary(value)
    {
        return None;
    }
    let (kind, body) = match value["type"].as_str()? {
        "user" => ("user", exact_body(&value["message"]["content"])?),
        "queue-operation" if value["operation"] == "enqueue" => {
            ("enqueue", exact_body(&value["content"])?)
        }
        "queue-operation" if value["operation"] == "remove" && value.get("reason").is_none() => {
            ("remove", exact_body(&value["content"])?)
        }
        "attachment"
            if value["attachment"]["type"] == "queued_command"
                && value["attachment"]["commandMode"] == "prompt"
                && (value["attachment"]["origin"]["kind"] == "human"
                    || value["attachment"].get("origin").is_none()) =>
        {
            ("command", exact_body(&value["attachment"]["prompt"])?)
        }
        _ => return None,
    };
    let row = if matches!(kind, "enqueue" | "remove") {
        String::new()
    } else {
        value["uuid"].as_str().filter(|r| !r.is_empty())?.to_owned()
    };
    let hashes = exact_hashes(&body);
    let mut digest = Sha256::new();
    digest.update(line);
    digest.update(b"\n");
    Some(Fact {
        row,
        kind: kind.into(),
        range,
        hashes,
        digest: format!("{:x}", digest.finalize()),
        classifier_task,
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
            classifier_task: false,
            digest,
        }
    }
    pub(super) fn is_command(&self) -> bool {
        self.kind == "command"
    }

    pub(super) fn classifier_member(&self, registration: &Registration) -> bool {
        self.classifier_task
            && registration.candidate
            && !registration.not_sent
            && registration.barrier.is_none()
            && self.hashes.first() == Some(&registration.exact_frame_hash)
            && registration
                .ticket
                .owning_episode
                .as_ref()
                .is_some_and(|episode| {
                    !episode.turn_nonce.is_empty()
                        && registration.ticket.key["identity"]["primary"].as_u64()
                            == Some(episode.user_message_id)
                })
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
    let owns_task = facts
        .iter()
        .any(|fact| fact.classifier_task && registration.receipts.contains(&fact.row));
    ["user", "command", "enqueue"].iter().any(|kind| {
        let same = |f: &&&Fact| {
            f.kind == *kind && f.range.0 >= offset && (!f.classifier_task || owns_task)
        };
        let hash = |f: &&&Fact| f.hashes.contains(&registration.exact_frame_hash);
        facts.iter().filter(same).filter(hash).count() > 1
    })
}
pub(super) fn candidates(
    binding: &SourceBinding,
    facts: &[&Fact],
    registrations: &[Registration],
    classifier_owner: Option<(&str, &str)>,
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
        if fact.classifier_task != classifier_owner.is_some()
            || !matches!(fact.kind.as_str(), "user" | "command")
        {
            continue;
        }
        if confirmed_rows.contains(&fact.row) {
            continue;
        }
        // Rows before a ticket's offset are never its candidates, so they name no hold.
        let held = |step| {
            for r in eligible.iter().filter(|r| owns_after(r, fact)) {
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
                    && classifier_owner.is_none_or(|(owner, nonce)| {
                        fact.classifier_member(r)
                            && !owner.is_empty()
                            && !nonce.is_empty()
                            && r.ticket.source.as_ref().is_some_and(|source| {
                                source.target["owner"].as_str() == Some(owner)
                                    && source.target["execution_nonce"].as_str() == Some(nonce)
                            })
                    })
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
    if classifier_owner.is_some() {
        return result;
    }
    // A waiting ticket with prompts after its offset but none carrying its exact body.
    let prompt = |f: &&&Fact| {
        f.classifier_task == classifier_owner.is_some()
            && matches!(f.kind.as_str(), "user" | "command")
    };
    for r in super::receipt_note::pending(binding.channel_id, registrations) {
        let offset = r.ticket.source.as_ref().map_or(u64::MAX, |s| s.offset);
        let later = facts.iter().filter(prompt).filter(|f| f.range.0 >= offset);
        if !facts.iter().filter(prompt).any(|f| owns_after(r, f)) && later.clone().count() > 0 {
            let note = format!("{} prompt rows after offset {offset}", later.count());
            super::receipt_note::held(
                binding.channel_id,
                (Some(&r.ticket), 0),
                "no_exact_row",
                &note,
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
    fn fixture() -> (crate::config::TestRuntimeRootGuard, Fixture, SourceBinding) {
        let guard = crate::config::TestRuntimeRootGuard::new();
        let f = Fixture::at(guard.path().join("runtime/receipt.json"), 81489981, true);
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
        let (_guard, f, binding) = fixture();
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
            let fact = read(&row, &line, (0, line.len() as u64 + 1), false);
            let facts: Vec<_> = fact.iter().collect();
            assert_eq!(
                candidates(&binding, &facts, &regs, None).len(),
                count,
                "{row}"
            );
            if let Some(mut second) = read(&row, &line, (1, line.len() as u64 + 2), false) {
                second.range.0 += 1;
                assert!(
                    candidates(&binding, &[fact.as_ref().unwrap(), &second], &regs, None)
                        .is_empty()
                );
            }
        }
        let mut unresolved = regs.clone();
        std::sync::Arc::make_mut(&mut unresolved[0]).ticket.source = None;
        let row = json!({"type":"user","uuid":"own","message":{"content":"한국어 원본 입력"}});
        let fact = read(&row, b"row", (0, 4), false).unwrap();
        assert!(candidates(&binding, &[&fact], &unresolved, None).is_empty());
        unresolved.extend(regs);
        unresolved.reverse();
        assert!(candidates(&binding, &[&fact], &unresolved, None).is_empty());
    }
}
