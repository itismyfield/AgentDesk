use super::*;
use std::cell::RefCell;

type FaultAction = Box<dyn Fn(&Path) -> io::Result<()>>;

thread_local! {
    static FAILURE: RefCell<Option<(PathBuf, Stage, FaultAction)>> = const { RefCell::new(None) };
}

pub struct FaultGuard;

impl FaultGuard {
    pub fn new(path: &Path, stage: Stage, errno: i32) -> Self {
        Self::with_action(path, stage, move |_| {
            Err(io::Error::from_raw_os_error(errno))
        })
    }

    fn with_action(
        path: &Path,
        stage: Stage,
        action: impl Fn(&Path) -> io::Result<()> + 'static,
    ) -> Self {
        FAILURE.with(|failure| {
            assert!(
                failure
                    .replace(Some((path.to_path_buf(), stage, Box::new(action))))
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
    inject_at(path, stage, path)
}

pub(super) fn inject_at(path: &Path, stage: Stage, file: &Path) -> io::Result<()> {
    FAILURE.with(|failure| match &*failure.borrow() {
        Some((target, failed, action)) if path == target && stage == *failed => action(file),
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
    let path = dir.path().join("state.json");
    let original = b"existing temporary file";
    let _collision = FaultGuard::with_action(&path, Stage::CreateTemp, move |temp| {
        fs::write(temp, original).expect("seed the colliding temporary file");
        Ok(())
    });

    let error = prepare(&path, "new").map(drop).unwrap_err();

    assert_eq!(error.stage, Stage::CreateTemp);
    assert_eq!(error.error.kind(), io::ErrorKind::AlreadyExists);
    let mut entries = fs::read_dir(dir.path()).unwrap();
    let temp = entries.next().expect("existing temp file").unwrap().path();
    assert_eq!(fs::read(temp).unwrap().as_slice(), original);
    assert!(entries.next().is_none());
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
fn real_rename_fault_is_at_the_adapter_syscall() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    fs::write(&path, "old").unwrap();
    let fault = rename_fault::Armed::new(&path);
    let error = prepare(&path, "new").unwrap().publish().unwrap_err();
    assert_eq!(error.stage, Stage::Rename);
    assert!(error.error.raw_os_error().is_some());
    assert_eq!(fault.evidence(), (1, vec![error.error.to_string()]));
    assert_eq!(fs::read_to_string(&path).unwrap(), "old");
}
