use super::*;

#[cfg(unix)]
#[test]
fn policy_file_same_descriptor_rejects_in_place_and_path_replacement() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    for replace in [false, true] {
        std::fs::write(&path, b"old").unwrap();
        let result = snapshot(&path, Some(LIMIT), true, || {
            if replace {
                let replacement = root.path().join("replacement");
                std::fs::write(&replacement, b"new").unwrap();
                std::fs::rename(replacement, &path).unwrap();
            } else {
                std::fs::write(&path, b"longer").unwrap();
            }
        });
        assert!(matches!(result, Err(Unverified::Changed)), "{result:?}");
    }
}

#[cfg(unix)]
#[test]
fn policy_file_token_detects_changed_bytes_with_preserved_mtime() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    std::fs::write(&path, b"false").unwrap();
    let token = read(&path).unwrap().token;
    std::fs::write(&path, b"other").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(token.identity.modified))
        .unwrap();
    assert!(matches!(token.unchanged(), Err(Unverified::Changed)));
    assert!(
        matches!(token.fast_unchanged(), Err(Unverified::Changed)),
        "fast_metadata_ctime_contract"
    );
}

#[cfg(unix)]
#[test]
fn policy_file_same_target_symlink_replacement_invalidates_token_and_read() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("target"), b"policy").unwrap();
    let logical = root.path().join("logical");
    symlink("target", &logical).unwrap();
    let replace = |relative: &str| {
        let replacement = root.path().join("replacement");
        symlink(relative, &replacement).unwrap();
        std::fs::rename(replacement, &logical).unwrap();
    };
    let only_chain_changed = |before: &FileToken, after: &FileToken| {
        assert_eq!(before.logical_path, after.logical_path);
        assert_eq!(before.resolved_path, after.resolved_path);
        assert_eq!(before.identity, after.identity);
        assert_eq!(before.hash, after.hash);
        assert_eq!(before.limit, after.limit);
        assert_ne!(before.symlink_chain, after.symlink_chain);
    };

    let token = read(&logical).unwrap().token;
    replace("./target");
    only_chain_changed(&token, &read(&logical).unwrap().token);
    assert!(
        matches!(token.unchanged(), Err(Unverified::Changed)),
        "symlink chain token contract"
    );

    replace("target");
    let before_read = read(&logical).unwrap().token;
    let result = snapshot(&logical, Some(LIMIT), true, || replace("./target"));
    only_chain_changed(&before_read, &read(&logical).unwrap().token);
    assert!(
        matches!(result, Err(Unverified::Changed)),
        "symlink chain read contract"
    );
}
