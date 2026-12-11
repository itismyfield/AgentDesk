use super::*;
use crate::services::session_host;

#[cfg(unix)]
pub fn seal(session: &str, end: u64) -> (tempfile::TempDir, PrefixSeal) {
    seal_with_frontier(session, end, (7, 0))
}

#[cfg(unix)]
pub fn seal_with_frontier(
    session: &str,
    end: u64,
    frontier: (i64, u64),
) -> (tempfile::TempDir, PrefixSeal) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("source");
    let bytes = vec![b'x'; end as usize];
    std::fs::write(&path, &bytes).expect("source");
    let file = std::sync::Arc::new(std::fs::File::open(&path).expect("fd"));
    let pin = session_host::with_tmux_source_authority(session, |authority| authority.pin())
        .expect("pin");
    let version = ReadVersion::from_fd(&file).expect("version");
    let proof = SourceReadProof::capture(file, path, pin, 0..end, &bytes, version, frontier)
        .expect("proof");
    (dir, proof.seal_prefix().expect("seal"))
}

#[test]
fn s2a1_source_revision_survives_weak_recreation_and_read_only_observation() {
    let _host = crate::config::pin_runtime_host_for_test();
    let session = "s2a1-weak-recreation";
    let key = session_host::with_tmux_source_authority(session, |authority| authority.pin())
        .expect("initial pin")
        .key;
    let before = SourcePin::capture(key.clone()).expect("pin");
    session_host::with_tmux_source_authority(session, |_| ());
    assert!(before.is_current());
    invalidate_source(&key);
    let after = SourcePin::capture(key).expect("new pin");
    assert_ne!(before, after);
    session_host::with_tmux_source_authority(session, |_| ());
    assert!(after.is_current());
    assert!(!before.is_current());
}

#[cfg(unix)]
pub fn prefix(seal: &PrefixSeal, end: u64) -> PrefixSeal {
    let version = ReadVersion::from_fd(&seal.file).expect("version");
    SourceReadProof::capture(
        seal.file.clone(),
        seal.path.clone(),
        seal.pin.clone(),
        0..end,
        &vec![b'x'; end as usize],
        version,
        (seal.generation, seal.reset),
    )
    .expect("prefix proof")
    .seal_prefix()
    .expect("prefix seal")
}

#[cfg(unix)]
pub fn exhaust_revision(session: &str) {
    let key = session_host::with_tmux_source_authority(session, |authority| authority.pin())
        .expect("pin")
        .key;
    REVISIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key, None);
    assert!(
        session_host::with_tmux_source_authority(session, |authority| authority.pin()).is_none()
    );
}

#[cfg(all(test, unix))]
pub(crate) fn hold_revisions_for_tests() -> impl Drop {
    REVISIONS.lock().unwrap_or_else(|error| error.into_inner())
}
