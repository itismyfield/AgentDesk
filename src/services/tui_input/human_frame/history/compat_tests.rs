use super::*;

#[test]
fn history_v2_update_refuses_without_changing_recognition_evidence() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let path = path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = br#"{"version":2,"live":[],"passive":[{"attempt":"A","row":"native-A"}]}"#;
    std::fs::write(&path, bytes).unwrap();
    let applied = std::cell::Cell::new(false);
    let result = update(|store| {
        applied.set(true);
        store.entries.clear();
        Ok(())
    });
    assert!(
        result.is_err(),
        "an undecodable V2 history refuses this writer"
    );
    assert!(
        !applied.get(),
        "the refusal must precede the mutation callback"
    );
    assert_eq!(std::fs::read(path).unwrap(), bytes);
}
