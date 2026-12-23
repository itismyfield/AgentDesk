use adk_runtime::config;
use adk_runtime::services::session_host::{
    HostKind, HostKindMarker, HostMutation, HostRefusal, HostSessionRef, host_for,
    read_host_kind_marker, resolve_session_temp_path, session_temp_path_read_only,
};
use std::{fs, path::PathBuf};

#[test]
fn unknown_host_marker_does_not_fall_back_to_a_host() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let session = "AgentDesk-host-marker-conservation";
    let marker = PathBuf::from(session_temp_path_read_only(session, "host_kind"));
    assert_eq!(read_host_kind_marker(session), HostKindMarker::Absent);
    assert!(!root.path().join("runtime").exists());

    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "unregistered-host").unwrap();
    assert_eq!(
        read_host_kind_marker(session),
        HostKindMarker::Unrecognized("unregistered-host".into())
    );
}

#[cfg(unix)]
#[test]
fn readonly_execution_marker_resolution_does_not_create_or_normalize_sessions() {
    use std::os::unix::fs::PermissionsExt;

    let root = crate::config::TestRuntimeRootGuard::new();
    let session = format!("AgentDesk-execution-marker-{}", uuid::Uuid::new_v4());
    let nonce = PathBuf::from(session_temp_path_read_only(&session, "spawn_nonce"));
    let sessions = root.path().join("runtime/sessions");
    assert_eq!(nonce.parent(), Some(sessions.as_path()));
    assert_eq!(resolve_session_temp_path(&session, "spawn_nonce"), None);
    assert_eq!(read_host_kind_marker(&session), HostKindMarker::Absent);
    assert!(!root.path().join("runtime").exists());

    fs::create_dir_all(&sessions).unwrap();
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&nonce, b"existing-execution").unwrap();
    assert_eq!(
        resolve_session_temp_path(&session, "spawn_nonce").map(PathBuf::from),
        Some(nonce.clone())
    );
    assert_eq!(read_host_kind_marker(&session), HostKindMarker::Absent);
    assert_eq!(fs::read(nonce).unwrap().as_slice(), b"existing-execution");
    assert_eq!(
        fs::metadata(&sessions).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(fs::read_dir(sessions).unwrap().count(), 1);
}

#[test]
fn process_host_cannot_send_interactive_keys() {
    let kind = HostKind::from_persisted("process").unwrap();
    let target = HostSessionRef {
        kind,
        name: "isolated-nonterminal",
    };
    let result = host_for(kind).send_keys(target, &["Enter"]).unwrap();
    assert!(matches!(
        result,
        HostMutation::Refused(HostRefusal::Unsupported {
            kind: HostKind::Process,
            op: "send_keys",
        })
    ));
}
