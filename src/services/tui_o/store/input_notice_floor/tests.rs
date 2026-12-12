use super::*;

#[test]
fn invalid_existing_floor_is_preserved_and_refused() {
    for bytes in [b"".as_slice(), b"2\n", b"1", b"not json"] {
        refusal_fixture::check_both(
            |path| fs::write(path, bytes).unwrap(),
            |path| assert_eq!(fs::read(path).unwrap(), bytes),
        );
    }
}

#[cfg(unix)]
#[test]
fn a_floor_symlink_is_never_followed_or_replaced() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target");
    fs::write(&target, b"1\n").unwrap();
    refusal_fixture::check_both(
        |floor| std::os::unix::fs::symlink(&target, floor).unwrap(),
        |floor| assert_eq!(fs::read_link(floor).unwrap(), target),
    );
    assert_eq!(fs::read(target).unwrap(), b"1\n");
}
