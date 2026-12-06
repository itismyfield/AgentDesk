use super::notice_identity::ExecutionIdentity;
use super::tests::NoticeReaderProbe;

#[tokio::test(flavor = "current_thread")]
async fn a_changed_spawn_nonce_revokes_the_old_notice_publication() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let probe = NoticeReaderProbe::new(6_190_003);
    let label = "notice-reader-6190003";
    let legacy = std::path::PathBuf::from(crate::services::tmux_common::legacy_tmp_session_path(
        label,
        "spawn_nonce",
    ));
    let path = crate::services::tmux_common::persistent_sessions_dir()
        .unwrap()
        .join(legacy.file_name().unwrap());
    assert!(!path.parent().unwrap().exists());
    let cold = probe.read();
    assert!(
        !path.parent().unwrap().exists(),
        "notice reads created a runtime directory"
    );
    assert!(cold.publish_if_current(|| ()).await.is_some());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "nonce-a").unwrap();
    assert!(cold.publish_if_current(|| ()).await.is_none());
    let current = probe.read();
    assert_eq!(
        current.notice_observation().identity,
        ExecutionIdentity::Nonce("nonce-a".into())
    );
    assert!(current.publish_if_current(|| ()).await.is_some());
    std::fs::write(&path, "nonce-b").unwrap();
    assert!(current.publish_if_current(|| ()).await.is_none());
}
