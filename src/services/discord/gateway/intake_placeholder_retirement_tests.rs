use super::*;

#[test]
fn intake_post_and_edit_expose_processing_not_standalone_dots() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let (_, calls) = placeholder_tests::runtime().block_on(placeholder_tests::exercise(false));
    let [
        (post_method, post_path, post),
        (patch_method, patch_path, patch),
    ] = calls.as_slice()
    else {
        panic!("expected one placeholder POST and one PATCH: {calls:?}");
    };
    assert_eq!(post_method, "POST");
    assert_eq!(post_path, "/api/v10/channels/7/messages");
    assert_eq!(patch_method, "PATCH");
    assert_eq!(patch_path, "/api/v10/channels/7/messages/99");
    for body in [post, patch] {
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        let content = body["content"].as_str().unwrap();
        assert_eq!(content, "⠋ 계속 처리 중");
        assert!(
            crate::services::discord::placeholder_sweeper::is_message_still_placeholder(content)
        );
        assert!(!matches!(content.trim(), "..." | "…"));
    }
}
