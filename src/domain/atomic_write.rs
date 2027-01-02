use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    CreateDir,
    CreateTemp,
    Write,
    FileSync,
    Rename,
}

impl Stage {
    pub fn prefix(self) -> &'static str {
        match self {
            Self::CreateDir => "create_dir_all",
            Self::CreateTemp => "create_tmp",
            Self::Write => "write_all",
            Self::FileSync => "sync_all",
            Self::Rename => "rename",
        }
    }

    fn failed(self, error: io::Error) -> NotPublished {
        NotPublished { stage: self, error }
    }
}

#[derive(Debug)]
pub struct NotPublished {
    pub stage: Stage,
    pub error: io::Error,
}

#[derive(Debug)]
pub struct Published;

#[derive(Debug)]
pub struct PreparedWrite<'a> {
    target: &'a Path,
    file: Option<fs::File>,
    temp: UnpublishedTemp,
}

#[derive(Debug)]
pub(crate) struct UnpublishedTemp {
    path: PathBuf,
    published: bool,
}

impl UnpublishedTemp {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            published: false,
        }
    }

    pub(crate) fn published(mut self) {
        self.published = true;
    }
}

impl Drop for UnpublishedTemp {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub fn prepare<'a>(
    path: &'a Path,
    data: impl AsRef<[u8]>,
) -> Result<PreparedWrite<'a>, NotPublished> {
    prepare_file(path, data.as_ref(), None)
}

pub(crate) fn prepare_with_permissions<'a>(
    path: &'a Path,
    data: impl AsRef<[u8]>,
    permissions: fs::Permissions,
) -> Result<PreparedWrite<'a>, NotPublished> {
    prepare_file(path, data.as_ref(), Some(permissions))
}

fn create_temp(path: &Path, permissions: Option<&fs::Permissions>) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    if let Some(permissions) = permissions {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(permissions.mode() & 0o777);
    }
    #[cfg(not(unix))]
    let _ = permissions;
    options.open(path)
}

fn prepare_file<'a>(
    path: &'a Path,
    data: &[u8],
    permissions: Option<fs::Permissions>,
) -> Result<PreparedWrite<'a>, NotPublished> {
    if let Some(parent) = path.parent() {
        #[cfg(test)]
        tests::inject(path, Stage::CreateDir).map_err(|error| Stage::CreateDir.failed(error))?;
        fs::create_dir_all(parent).map_err(|error| Stage::CreateDir.failed(error))?;
    }
    let unique = uuid::Uuid::new_v4().simple();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let temp_path = path.with_file_name(format!(".{file_name}.{unique}.tmp"));
    #[cfg(test)]
    tests::inject(path, Stage::CreateTemp).map_err(|error| Stage::CreateTemp.failed(error))?;
    let file = create_temp(&temp_path, permissions.as_ref())
        .map_err(|error| Stage::CreateTemp.failed(error))?;
    let mut prepared = PreparedWrite {
        target: path,
        file: Some(file),
        temp: UnpublishedTemp::new(&temp_path),
    };
    let file = prepared.file.as_mut().expect("prepared write holds file");
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)
            .map_err(|error| Stage::CreateTemp.failed(error))?;
    }
    #[cfg(test)]
    tests::inject(path, Stage::Write).map_err(|error| Stage::Write.failed(error))?;
    file.write_all(data)
        .map_err(|error| Stage::Write.failed(error))?;
    #[cfg(test)]
    tests::inject(path, Stage::FileSync).map_err(|error| Stage::FileSync.failed(error))?;
    file.sync_all()
        .map_err(|error| Stage::FileSync.failed(error))?;
    Ok(prepared)
}

impl PreparedWrite<'_> {
    pub(crate) fn file(&self) -> &fs::File {
        self.file
            .as_ref()
            .expect("prepared write holds open temp file before publish")
    }

    pub fn publish(mut self) -> Result<Published, NotPublished> {
        #[cfg(test)]
        tests::inject(self.target, Stage::Rename).map_err(|error| Stage::Rename.failed(error))?;
        self.file.take();
        #[cfg(any(test, feature = "test-support"))]
        rename_fault::before(self.target, &self.temp.path);
        let renamed = fs::rename(&self.temp.path, self.target);
        self.temp.published = renamed.is_ok();
        #[cfg(any(test, feature = "test-support"))]
        rename_fault::after(self.target, &renamed);
        renamed
            .map(|()| Published)
            .map_err(|error| Stage::Rename.failed(error))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod rename_fault {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    type Entry = (PathBuf, bool, usize, Vec<String>);
    static ARMED: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

    pub struct Armed(PathBuf);

    impl Armed {
        pub fn new(path: &Path) -> Self {
            let mut armed = ARMED.lock().unwrap_or_else(|e| e.into_inner());
            armed.push((path.to_path_buf(), true, 0, Vec::new()));
            Self(path.to_path_buf())
        }
        pub fn evidence(&self) -> (usize, Vec<String>) {
            let armed = ARMED.lock().unwrap_or_else(|e| e.into_inner());
            armed
                .iter()
                .find(|entry| entry.0 == self.0)
                .map(|entry| (entry.2, entry.3.clone()))
                .unwrap_or_default()
        }
    }

    impl Drop for Armed {
        fn drop(&mut self) {
            let mut armed = ARMED.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(index) = armed.iter().position(|entry| entry.0 == self.0) {
                armed.remove(index);
            }
        }
    }

    pub fn before(path: &Path, tmp: &Path) {
        let mut armed = ARMED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = armed.iter_mut().find(|entry| entry.0 == path) {
            entry.2 += 1;
            if std::mem::take(&mut entry.1) {
                let _ = std::fs::remove_file(tmp);
            }
        }
    }

    pub fn after(path: &Path, renamed: &std::io::Result<()>) {
        let mut armed = ARMED.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(entry), Err(error)) = (armed.iter_mut().find(|entry| entry.0 == path), renamed)
        {
            entry.3.push(error.to_string());
        }
    }
}
#[cfg(test)]
pub mod tests;
