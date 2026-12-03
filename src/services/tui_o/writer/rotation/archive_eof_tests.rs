use super::*;
use std::io::Write;

struct Fixture {
    dir: tempfile::TempDir,
    cursor: Cursor,
    archive: PathBuf,
}

impl Fixture {
    fn new(body: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout.jsonl");
        fs::write(&path, body).unwrap();
        let metadata = fs::metadata(&path).unwrap();
        let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&metadata);
        let source = SourceId {
            session_id: "archive-test".into(),
            path,
            dev,
            ino,
        };
        let archive = archive_path(ShadowProvider::Codex, &source).unwrap();
        fs::write(&archive, zstd::stream::encode_all(body, 1).unwrap()).unwrap();
        fs::remove_file(&source.path).unwrap();
        let cursor = Cursor {
            source,
            captured_through: body.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(body)),
            retired: false,
            transition_cleanup: None,
        };
        Self {
            dir,
            cursor,
            archive,
        }
    }

    fn verify(&self) -> io::Result<VerifiedArchiveEof> {
        verify(ShadowProvider::Codex, &self.cursor, SystemTime::now())
    }

    fn replacement(&self, bytes: &[u8]) -> PathBuf {
        let replacement = self.dir.path().join("replacement.zst");
        fs::write(&replacement, bytes).unwrap();
        // Windows has no inode/ctime fingerprint; give the replacement an observable mtime.
        #[cfg(windows)]
        File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(
                    fs::metadata(&self.archive)
                        .unwrap()
                        .modified()
                        .unwrap()
                        .min(SystemTime::now())
                        - std::time::Duration::from_secs(1),
                ),
            )
            .unwrap();
        replacement
    }

    fn replace_archive(&self, bytes: &[u8]) {
        fs::rename(self.replacement(bytes), &self.archive).unwrap();
    }
}

#[test]
fn length_hash_and_partial_tail_never_become_eof_proofs() {
    let fixture = Fixture::new(b"line\n");
    for decoded in [
        &b"line"[..],
        &b"line\nx"[..],
        &b"line\npartial"[..],
        &b"xxxx\n"[..],
    ] {
        fixture.replace_archive(&zstd::stream::encode_all(decoded, 1).unwrap());
        assert!(fixture.verify().is_err(), "decoded={decoded:?}");
    }
    let mut bytes = zstd::stream::encode_all(&b"line\n"[..], 1).unwrap();
    bytes.extend(zstd::stream::encode_all(&b"x"[..], 1).unwrap());
    fixture.replace_archive(&bytes);
    assert!(
        fixture.verify().is_err(),
        "extra bytes in a later frame are rejected"
    );
}
