//! Canonical framing and golden-corpus regression tests.

use std::path::{Path, PathBuf};

use super::*;

const DEV: u64 = 16_777_232;
const INO: u64 = 90_210_123;
const GENERATION: i64 = 1_786_000_000_123_456_789;

fn identity() -> TranscriptFileId {
    TranscriptFileId { dev: DEV, ino: INO }
}

fn fixture_root() -> PathBuf {
    Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/relay_obligation")
}

/// One corpus case, as declared in `cases.json`.
struct Case {
    name: String,
    generation_mtime_ns: i64,
    dev: u64,
    ino: u64,
    base_offset: u64,
    oversized_line_limit: u64,
}

fn corpus() -> Vec<Case> {
    let raw = std::fs::read_to_string(fixture_root().join("cases.json"))
        .expect("the corpus manifest must exist; the gate has no meaning without it");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("cases.json parses");
    let entries = parsed.as_array().expect("cases.json is an array");
    entries
        .iter()
        .map(|entry| Case {
            name: entry["name"].as_str().expect("name").to_string(),
            generation_mtime_ns: entry["generation_mtime_ns"].as_i64().expect("generation"),
            dev: entry["dev"].as_u64().expect("dev"),
            ino: entry["ino"].as_u64().expect("ino"),
            base_offset: entry["base_offset"].as_u64().expect("base_offset"),
            oversized_line_limit: entry["oversized_line_limit"]
                .as_u64()
                .expect("oversized_line_limit"),
        })
        .collect()
}

fn scan_bytes(bytes: &[u8]) -> ObligationScan {
    scan_canonical(bytes, 0, GENERATION, identity(), 1024 * 1024)
}

fn reasons(scan: &ObligationScan) -> Vec<ObligationReason> {
    scan.records.iter().map(|record| record.reason).collect()
}

/// The gate. Every case in the corpus, byte for byte.
///
/// A non-empty corpus is asserted first: a gate that silently found zero cases
/// would pass forever, which is the vacuous-selection failure #5071's §4.1
/// gate 3 exists to forbid.
#[test]
fn canonical_output_matches_the_golden_corpus_byte_for_byte() {
    let cases = corpus();
    assert!(
        cases.len() >= 10,
        "the corpus lost cases; it declares the shapes both implementations \
         are pinned on, and an empty one passes vacuously"
    );
    for case in cases {
        let input = std::fs::read(fixture_root().join(format!("{}.jsonl", case.name)))
            .unwrap_or_else(|_| panic!("input for case {}", case.name));
        let expected = std::fs::read(fixture_root().join(format!("{}.expected", case.name)))
            .unwrap_or_else(|_| panic!("expected output for case {}", case.name));
        let scan = scan_canonical(
            &input,
            case.base_offset,
            case.generation_mtime_ns,
            TranscriptFileId {
                dev: case.dev,
                ino: case.ino,
            },
            case.oversized_line_limit,
        );
        let actual = encode_canonical(&scan);
        assert_eq!(
            actual.as_bytes(),
            expected.as_slice(),
            "case {} diverged from the golden corpus.\n--- rust ---\n{}\n--- golden ---\n{}",
            case.name,
            actual,
            String::from_utf8_lossy(&expected),
        );
    }
}

/// A chunk boundary inside a UTF-8 sequence must not reach a decoder at all.
/// The bytes are re-read whole by the next read, so half a character can never be
/// classified — and, in particular, can never be classified as malformed.
#[test]
fn a_chunk_cut_inside_a_multibyte_character_is_only_a_partial_line() {
    let mut bytes = "{\"type\":\"user\",\"t\":\"한\"}".as_bytes().to_vec();
    bytes.truncate(bytes.len() - 4);
    assert!(
        std::str::from_utf8(&bytes).is_err(),
        "fixture must be cut mid-character"
    );
    let scan = scan_bytes(&bytes);
    assert_eq!(reasons(&scan), vec![ObligationReason::PartialLine]);
    assert_eq!(scan.next_offset, 0);
}
