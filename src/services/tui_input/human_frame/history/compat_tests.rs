use super::*;

#[test]
fn history_v2_update_refuses_without_changing_recognition_evidence() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let path = path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = br#"{"version":2,"live":[],"passive":[{"attempt":"A","row":"native-A"}]}"#;
    std::fs::write(&path, bytes).unwrap();
    let native = tempfile::NamedTempFile::new().unwrap();
    let owner = ("claude", "pane", "abcdef12", "7");
    assert!(
        v2::seed_old_entry(owner, native.path(), 0, "frame").is_err(),
        "an undecodable V2 history refuses this writer"
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}
