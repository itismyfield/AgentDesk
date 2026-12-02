use super::*;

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

fn with_hook<T>(hook: impl FnMut(TestPoint) + 'static, run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_HOOK.with_borrow_mut(|slot| *slot = None);
        }
    }
    TEST_HOOK.with_borrow_mut(|slot| assert!(slot.replace(Box::new(hook)).is_none()));
    let reset = Reset;
    let result = run();
    drop(reset);
    result
}

#[test]
fn future_mtime_and_source_reappearance_are_rejected() {
    let fixture = Fixture::new(b"line\n");
    let now = SystemTime::now();
    let future = now + std::time::Duration::from_secs(60);
    File::options()
        .write(true)
        .open(&fixture.archive)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(future))
        .unwrap();
    assert!(verify(ShadowProvider::Codex, &fixture.cursor, now).is_err());
    fixture.replace_archive(&zstd::stream::encode_all(&b"line\n"[..], 1).unwrap());
    let proof = fixture.verify().unwrap();
    fs::write(&fixture.cursor.source.path, b"line\n").unwrap();
    assert!(fixture.verify().is_err());
    assert!(proof.recheck(&fixture.cursor, SystemTime::now()).is_err());
}

#[test]
fn archive_replacement_is_rejected_at_open_decode_and_commit_boundaries() {
    for point in [TestPoint::Opened, TestPoint::Decoded] {
        let fixture = Fixture::new(b"line\n");
        let archive = fixture.archive.clone();
        let replacement = fixture.replacement(&fs::read(&archive).unwrap());
        let result = with_hook(
            move |seen| {
                if seen == point {
                    fs::rename(&replacement, &archive).unwrap();
                }
            },
            || fixture.verify(),
        );
        assert!(result.is_err());
    }
    let fixture = Fixture::new(b"line\n");
    let proof = fixture.verify().unwrap();
    fixture.replace_archive(&fs::read(&fixture.archive).unwrap());
    assert!(proof.recheck(&fixture.cursor, SystemTime::now()).is_err());
}
