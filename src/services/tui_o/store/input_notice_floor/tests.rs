use super::*;

#[test]
fn invalid_existing_floor_is_preserved_and_refused() {
    let root = tempfile::tempdir().unwrap();
    for bytes in [b"".as_slice(), b"2\n", b"1", b"not json"] {
        let store = root.path().join("o_store");
        fs::create_dir_all(&store).unwrap();
        let path = store.join(FILE_NAME);
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            before_append(&store, true).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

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
