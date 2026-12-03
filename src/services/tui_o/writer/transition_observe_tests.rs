use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

/// A drained cursor at the end of `body`, written to `name` under `dir`.
fn drained(dir: &Path, name: &str, body: &[u8]) -> Cursor {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    Cursor {
        source: source_id_for("session", &path).unwrap(),
        captured_through: body.len() as u64,
        prefix_hash: hex::encode(Sha256::digest(body)),
        retired: false,
        transition_cleanup: None,
    }
}

fn present(seen: &Observation) -> &Present {
    match &seen.file {
        FileSeen::Present(present) => present,
        other => panic!("probed as {other:?}"),
    }
}

#[test]
fn transition_observe_tells_a_replaced_path_from_a_deleted_one() {
    let dir = tempfile::tempdir().unwrap();
    let body = b"{\"a\":1}\n";
    let replaced = drained(dir.path(), "r.jsonl", body);
    let other = dir.path().join("other.jsonl");
    std::fs::write(&other, body).unwrap();
    std::fs::rename(&other, &replaced.source.path).unwrap();
    let seen = observe(&replaced, SystemTime::now());
    assert_eq!(seen.file, FileSeen::Replaced);

    let deleted = drained(dir.path(), "d.jsonl", body);
    std::fs::remove_file(&deleted.source.path).unwrap();
    assert_eq!(observe(&deleted, SystemTime::now()).file, FileSeen::Missing);
}
