use super::*;
use std::cell::RefCell;

thread_local! {
    static FAILURE: RefCell<Option<(PathBuf, Stage, i32)>> = const { RefCell::new(None) };
}

pub struct FaultGuard;

impl FaultGuard {
    pub fn new(path: &Path, stage: Stage, errno: i32) -> Self {
        FAILURE.with(|failure| {
            assert!(
                failure
                    .replace(Some((path.to_path_buf(), stage, errno)))
                    .is_none()
            );
        });
        Self
    }
}

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAILURE.with(|failure| failure.replace(None));
    }
}

pub(super) fn inject(path: &Path, stage: Stage) -> io::Result<()> {
    FAILURE.with(|failure| match &*failure.borrow() {
        Some((target, failed, errno)) if path == target && stage == *failed => {
            Err(io::Error::from_raw_os_error(*errno))
        }
        _ => Ok(()),
    })
}

#[test]
fn preparation_and_failed_stages_keep_original_bytes_and_raw_errno() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    fs::write(&path, "old").unwrap();
    for stage in [
        Stage::CreateDir,
        Stage::CreateTemp,
        Stage::Write,
        Stage::FileSync,
        Stage::Rename,
    ] {
        let fault = FaultGuard::new(&path, stage, 28);
        let error = match prepare(&path, "new") {
            Err(error) => error,
            Ok(prepared) => prepared.publish().unwrap_err(),
        };
        assert_eq!(error.stage, stage);
        assert_eq!(error.error.raw_os_error(), Some(28));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "{stage:?}");
        drop(fault);
    }
    let prepared = prepare(&path, "new").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    prepared.publish().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
}

#[test]
fn preparation_preserves_an_existing_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let temp = dir.path().join(".state.json.tmp");
    fs::write(&temp, "existing temporary file").unwrap();

    let error = create_temp(&temp, None).unwrap_err();

    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read_to_string(&temp).unwrap(),
        "existing temporary file"
    );
}

#[test]
fn dropping_prepared_write_removes_its_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    fs::write(&path, "old").unwrap();

    let prepared = prepare(&path, "new").unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    drop(prepared);

    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn failed_rename_removes_the_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    fs::create_dir(&path).unwrap();

    let error = prepare(&path, "new").unwrap().publish().unwrap_err();

    assert_eq!(error.stage, Stage::Rename);
    assert!(path.is_dir());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn prepare_accepts_non_utf8_bytes_and_applies_permissions_on_replace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blob.bin");
    fs::write(&path, [0xffu8, 0x00, 0xfe]).unwrap();

    let next = [0x80u8, 0xff, 0x01, 0x02];
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let prepared =
            prepare_with_permissions(&path, &next, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            prepared.file().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        prepared.publish().unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    #[cfg(not(unix))]
    {
        prepare(&path, &next).unwrap().publish().unwrap();
    }

    assert_eq!(fs::read(&path).unwrap(), next);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
