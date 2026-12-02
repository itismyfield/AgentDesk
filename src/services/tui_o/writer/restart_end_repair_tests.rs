use std::io::Write;

use super::*;
use crate::services::tui_o::shadow::binding_reader::source_id_for;

struct Fixture {
    _root: tempfile::TempDir,
    end: RestartEnd,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let opener = b"{\"type\":\"user\",\"uuid\":\"old-open\",\"message\":{\"role\":\"user\",\"content\":\"work\"}}\n";
        let last = b"{\"type\":\"assistant\",\"uuid\":\"old-response\"}\n";
        let prefix = [opener.as_slice(), last].concat();
        let bytes = [
            prefix.as_slice(),
            b"{\"type\":\"user\",\"uuid\":\"new-open\"}\n",
        ]
        .concat();
        let path = root.path().join("native.jsonl");
        std::fs::write(&path, bytes).unwrap();
        let end = RestartEnd {
            end_id: "physical-old-end".into(),
            channel: 810_923_101,
            provider: ShadowProvider::Claude,
            tmux_session: "fixture-pane".into(),
            execution_nonce: "a".repeat(32),
            binding_seq: 1,
            source: source_id_for("repair-session", &path).unwrap(),
            cutoff: prefix.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(prefix)),
            open_after: opener.len() as u64,
            native_turn_id: Some("old-open".into()),
        };
        Self { _root: root, end }
    }
}

#[test]
fn rewrite_and_append_after_hash_cannot_pair_an_old_digest_with_a_new_snapshot() {
    let fixture = Fixture::new();
    let path = fixture.end.source.path.clone();
    let original = std::fs::read(&path).unwrap();
    let original_snapshot = Fingerprint::path(&fixture.end.source).unwrap();
    let cutoff = fixture.end.cutoff as usize;
    let at = original
        .windows(4)
        .position(|bytes| bytes == b"work")
        .unwrap();
    assert!(
        at + 4 <= cutoff,
        "the mutation must precede the witnessed cutoff"
    );
    let mut rewritten = original.clone();
    rewritten[at..at + 4].copy_from_slice(b"edit");
    let suffix = b"{\"type\":\"system\"}\n";
    AFTER_HASH.with_borrow_mut(|hook| {
        assert!(hook.is_none());
        *hook = Some(Box::new(move || {
            std::fs::write(&path, rewritten).unwrap();
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(suffix)
                .unwrap();
        }));
    });

    let result = prefix_matches(&fixture.end);
    AFTER_HASH.with_borrow(|hook| assert!(hook.is_none()));
    let changed = std::fs::read(&fixture.end.source.path).unwrap();
    let changed_snapshot = Fingerprint::path(&fixture.end.source).unwrap();
    assert_eq!(changed.len(), original.len() + suffix.len());
    assert_eq!(
        (original_snapshot.dev, original_snapshot.ino),
        (changed_snapshot.dev, changed_snapshot.ino),
        "the fixture must retain the same native file identity"
    );
    assert_ne!(
        hex::encode(Sha256::digest(&changed[..cutoff])),
        fixture.end.prefix_hash,
        "the native prefix must actually differ after the hash completed"
    );
    assert!(
        !matches!(&result, Ok(Some(_))),
        "a pre-mutation digest must not authenticate the post-mutation snapshot: {result:?}"
    );
}
