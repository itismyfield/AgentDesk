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

#[cfg(unix)]
#[test]
fn writers_booting_together_on_an_empty_root_all_raise_the_floor() {
    use crate::services::tui_o::store::{OStore, STORE_DIR_NAME, StoreConfig};
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use std::sync::{Arc, Barrier};
    const WRITERS: usize = 40;
    let (mut failed, mut leftover) = (Vec::new(), Vec::new());
    for _ in 0..10 {
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path().join(STORE_DIR_NAME);
        let start = Arc::new(Barrier::new(WRITERS));
        let boot = |_| {
            let (start, runtime, root) =
                (start.clone(), runtime.path().to_path_buf(), root.clone());
            std::thread::spawn(move || {
                start.wait();
                let open = || OStore::open_if_enabled(&StoreConfig { enabled: true }, &runtime);
                open()?;
                before_append(&root, true)?;
                open()?;
                before_scheduled_append(&root)
            })
        };
        let writers: Vec<_> = (0..WRITERS).map(boot).collect();
        let results = writers
            .into_iter()
            .map(|writer| join_within(writer, WAIT_CAP));
        failed.extend(results.filter_map(Result::err));
        let names = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name());
        leftover.extend(names.filter(|name| name != FILE_NAME && name != SCHEDULED_FILE_NAME));
    }
    assert!(failed.is_empty(), "{failed:?}");
    assert!(leftover.is_empty(), "{leftover:?}");
}

#[test]
fn a_refused_publication_leaves_no_temp_file_behind() {
    let root = tempfile::tempdir().unwrap();
    let floor = root.path().join(FILE_NAME);
    fs::write(&floor, b"1\n").unwrap();
    let error = durable::create_once(&floor, b"1\n").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}
