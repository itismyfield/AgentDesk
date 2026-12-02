use super::*;

#[cfg(unix)]
#[test]
fn a_floor_symlink_is_never_followed_or_replaced() {
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("o_store");
    fs::create_dir(&store).unwrap();
    let target = root.path().join("target");
    fs::write(&target, CONTENT).unwrap();
    let floor = store.join(FILE_NAME);
    std::os::unix::fs::symlink(&target, &floor).unwrap();
    assert_eq!(
        before_append(&store, true).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(
        fs::symlink_metadata(floor)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(target).unwrap(), CONTENT);
}
