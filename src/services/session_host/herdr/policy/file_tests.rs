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
