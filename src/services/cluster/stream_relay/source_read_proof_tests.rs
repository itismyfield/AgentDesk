use super::*;
use crate::services::session_host::with_tmux_source_authority;

#[test]
fn s2a1_source_revision_survives_weak_recreation_and_read_only_observation() {
    let _host = crate::config::pin_runtime_host_for_test();
    let session = "s2a1-weak-recreation";
    let revision = || with_tmux_source_authority(session, |authority| authority.revision());
    let before = revision();
    assert_eq!(revision(), before);
    with_tmux_source_authority(session, |authority| authority.invalidate());
    let after = revision();
    assert_ne!(before, after);
    assert_eq!(revision(), after);
}

#[cfg(unix)]
pub(crate) fn hold_revisions_for_tests() -> impl Drop {
    REVISIONS.lock().unwrap_or_else(|error| error.into_inner())
}
