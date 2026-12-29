use super::*;
use crate::services::tui_o::shadow::identity::record_is_compact_summary;
use crate::services::tui_prompt_dedupe::is_codex_context_record;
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
    pub fn codex_user(value: &Value) -> bool {
        let p = &value["payload"];
        value["type"] == "response_item"
            && p["type"] == "message"
            && p["role"] == "user"
            && !is_codex_context_record(p)
    }

    pub fn codex_row(start: u64, line: &[u8]) -> (String, String) {
        Self::row_and_digest(start, line_digest(line))
    }

    fn row_and_digest(start: u64, bytes: [u8; 32]) -> (String, String) {
        let digest = hex::encode(bytes);
        (format!("{start}:{digest}"), digest)
    }

    pub fn identity(&self) -> (&str, &Ticket) {
        (&self.namespace, &self.ticket)
    }
    pub fn record(&self) -> (&str, &str, (u64, u64), &str) {
        (&self.kind, &self.row, self.range, &self.frame_hash)
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum FrameHash {
    Digest([u8; 32]),
    Text(Box<str>),
}

impl DequeueKey for FrameHash {}

impl From<&str> for FrameHash {
    fn from(value: &str) -> Self {
        let mut bytes = [0; 32];
        if value.len() == 64
            && !value.bytes().any(|b| b.is_ascii_uppercase())
            && hex::decode_to_slice(value, &mut bytes).is_ok()
        {
            Self::Digest(bytes)
        } else {
            Self::Text(value.into())
        }
    }
}

impl FrameHash {
    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Text(s) => s.as_ref() == text,
            Self::Digest(bytes) => {
                const HEX: &[u8] = b"0123456789abcdef";
                text.len() == 64
                    && bytes
                        .iter()
                        .zip(text.as_bytes().chunks_exact(2))
                        .all(|(&byte, pair)| {
                            pair[0] == HEX[(byte >> 4) as usize]
                                && pair[1] == HEX[(byte & 15) as usize]
                        })
            }
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Hashes(pub(super) Box<[FrameHash]>);

impl From<Vec<String>> for Hashes {
    fn from(values: Vec<String>) -> Self {
        Self(values.iter().map(|v| FrameHash::from(v.as_str())).collect())
    }
}

impl Hashes {
    pub(super) fn contains(&self, text: &str) -> bool {
        self.0.iter().any(|h| h.matches(text))
    }

    pub(super) fn matches(&self, texts: &[String]) -> bool {
        self.0.len() == texts.len() && self.0.iter().zip(texts).all(|(h, s)| h.matches(s))
    }

    pub(super) fn strings(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|h| match h {
                FrameHash::Digest(bytes) => hex::encode(bytes),
                FrameHash::Text(s) => s.to_string(),
            })
            .collect()
    }

    pub(super) fn heap_bytes(&self) -> usize {
        size_of_val(self.0.as_ref())
            + self
                .0
                .iter()
                .map(|h| match h {
                    FrameHash::Text(s) => s.len(),
                    FrameHash::Digest(_) => 0,
                })
                .sum::<usize>()
    }
}

pub(super) struct Fact {
    pub(super) row: String,
    kind: String,
    pub(super) range: (u64, u64),
    pub(super) hashes: Hashes,
    digest: [u8; 32],
}
pub fn exact_hashes(body: &str) -> Vec<String> {
    history::receipt_hashes(&history::transcript_frame("claude", body), |s| s)
}
fn line_digest(line: &[u8]) -> [u8; 32] {
    let digest = Sha256::new().chain_update(line).chain_update(b"\n");
    digest.finalize().into()
}
pub(super) fn read(value: &Value, line: &[u8], range: (u64, u64)) -> Option<Fact> {
    if record_is_compact_summary(value) {
        return None;
    }
    let (kind, row, body) = receipt_body(value)?;
    let hashes = exact_hashes(&body).into();
    Some(Fact {
        row: row.into(),
        kind: kind.into(),
        range,
        hashes,
        digest: line_digest(line),
    })
}

impl Fact {
    pub(super) fn bytes(&self) -> usize {
        size_of_val(self) + self.row.len() + self.kind.len() + self.hashes.heap_bytes()
    }

    pub(super) fn rollout(line: &[u8], range: (u64, u64), hash: [u8; 32]) -> Self {
        let digest = line_digest(line);
        let (row, _) = MembershipReceipt::row_and_digest(range.0, digest);
        Self {
            row,
            kind: "user".into(),
            range,
            hashes: Hashes(Box::new([FrameHash::Digest(hash)])),
            digest,
        }
    }
    pub(super) fn is_command(&self) -> bool {
        self.kind == "command"
    }
}

pub(super) fn source_offset(registration: &Registration) -> u64 {
    registration
        .ticket
        .source
        .as_ref()
        .map_or(u64::MAX, |s| s.offset)
}

fn matching_count(facts: &[&Fact], registration: &Registration, kind: &str) -> usize {
    let start = source_offset(registration);
    facts
        .iter()
        .filter(|fact| {
            fact.kind == kind
                && fact.range.0 >= start
                && fact.hashes.contains(&registration.exact_frame_hash)
        })
        .take(2)
        .count()
}

pub(super) fn exact(facts: &[&Fact], registration: &Registration, row: Option<&str>) -> bool {
    match row {
        Some(row) => registration.receipts.iter().any(|known| known == row),
        None => matching_count(facts, registration, "enqueue") == 1,
    }
}

pub(super) fn repeated(facts: &[&Fact], registration: &Registration) -> bool {
    ["user", "command", "enqueue"]
        .iter()
        .any(|kind| matching_count(facts, registration, kind) > 1)
}

pub(super) fn candidates(
    binding: &SourceBinding,
    facts: &[&Fact],
    registrations: &[Registration],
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
                owns_after(r, fact)
                    && (r.ticket.source.is_none()
                        || r.receipts.is_empty()
                        || (facts.iter().any(|known| r.receipts.contains(&known.row))
                            && !facts.iter().any(|known| {
                                r.receipts.contains(&known.row) && known.kind == fact.kind
                            })))
                    && (r.ticket.source.is_none() || r.matches(binding))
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
        if matching_count(facts, owner, &fact.kind) != 1
            || matching_count(facts, owner, "enqueue") > 1
        {
            held("repeated_body");
            continue;
        }
        result.push(MembershipReceipt {
            joined: false,
            namespace: owner.namespace.clone(),
            ticket: owner.ticket.clone(),
            row: fact.row.clone(),
            kind: fact.kind.clone(),
            range: fact.range,
            frame_hash: owner.exact_frame_hash.clone(),
            row_digest: hex::encode(fact.digest),
        });
    }
    let prompt = |f: &&&Fact| matches!(f.kind.as_str(), "user" | "command");
    for r in super::receipt_note::pending(binding.channel_id, registrations) {
        let offset = source_offset(r);
        let later = facts.iter().filter(prompt).filter(|f| f.range.0 >= offset);
        if !later.clone().any(|f| owns_after(r, f))
            && let count @ 1.. = later.count()
        {
            let note = format!("{count} prompt rows after offset {offset}");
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

fn owns_after(r: &Registration, fact: &Fact) -> bool {
    fact.hashes.contains(&r.exact_frame_hash)
        && (r.ticket.source.as_ref()).is_none_or(|s| s.offset <= fact.range.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use serde_json::json;
    fn fixture() -> (Fixture, SourceBinding) {
        let root = crate::config::runtime_root().unwrap();
        let f = Fixture::at(root.join("runtime/receipt.json"), 81489981, true);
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
        (f, binding)
    }

    #[test]
    fn native_8148_receipt_exact_fact_rejects_normalized_mixed_meta_and_duplicate_uuid() {
        let (f, binding) = fixture();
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
            assert_eq!(candidates(&binding, &facts, &regs).len(), count, "{row}");
            if let Some(mut second) = read(&row, &line, (1, line.len() as u64 + 2)) {
                second.range.0 += 1;
                assert!(candidates(&binding, &[fact.as_ref().unwrap(), &second], &regs).is_empty());
            }
        }
        let mut unresolved = regs.clone();
        std::sync::Arc::make_mut(&mut unresolved[0]).ticket.source = None;
        let row = json!({"type":"user","uuid":"own","message":{"content":"한국어 원본 입력"}});
        let fact = read(&row, b"row", (0, 4)).unwrap();
        assert!(candidates(&binding, &[&fact], &unresolved).is_empty());
        unresolved.extend(regs);
        unresolved.reverse();
        assert!(candidates(&binding, &[&fact], &unresolved).is_empty());
    }
}
