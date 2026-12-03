use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

/// Redacted records of a Claude 2.1.316 run under the production launch shape, keyed by case.
const FIXTURE: &str = include_str!(
    "../../../../../../tests/fixtures/hook_payload/claude-2.1.316.transcript-prefix.jsonl"
);
const SESSION: &str = "00000000-0000-4000-8000-000000000316";

fn records(case: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    for line in FIXTURE.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row["case"] == case {
            bytes.extend(serde_json::to_vec(&row["record"]).unwrap());
            bytes.push(b'\n');
        }
    }
    assert!(!bytes.is_empty(), "fixture case {case}");
    bytes
}

fn transcript(dir: &tempfile::TempDir, bytes: &[u8]) -> SourceId {
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, bytes).unwrap();
    source_id_for(SESSION, &path).unwrap()
}

fn eligible(verdict: Verdict) -> Prefix {
    match verdict {
        Verdict::Eligible(prefix) => prefix,
        other => panic!("{other:?}"),
    }
}

/// Before its first prompt a cleared session holds only its `/clear` echo and metadata.
#[test]
fn a_cleared_session_before_its_prompt_is_taken_without_a_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let all = records("cleared_before_output");
    let lines: Vec<&[u8]> = all.split_inclusive(|b| *b == b'\n').collect();
    let before: Vec<u8> = lines[..5].concat();
    assert_eq!(eligible(judge(&transcript(&dir, &before))).prompt_end, None);
}
