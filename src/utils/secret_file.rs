use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(unix)]
pub mod private_directory;

#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

#[cfg(unix)]
const SECRET_FILE_MODE: u32 = 0o600;
#[cfg(unix)]
const SECRET_DIR_MODE: u32 = 0o700;

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
fn ensure_secret_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        set_mode(parent, SECRET_DIR_MODE)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_secret_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub(crate) fn read_trimmed_token(path: &Path) -> Option<String> {
    if !audit_or_harden_secret_file(path, "discord-bot-token") {
        return None;
    }
    let token = std::fs::read_to_string(path).ok()?;
    let trimmed = token.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        super::redact::register_known_secret(&trimmed);
        Some(trimmed)
    }
}

pub fn is_valid_bot_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn write_secret_file(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    write_secret_file_with_policy(path, contents, SecretFilePolicy::Replace)
}

pub enum SecretFilePolicy {
    Replace,
    #[cfg(unix)]
    FreshPrivate,
}

pub fn write_secret_file_with_policy(
    path: &Path,
    contents: impl AsRef<[u8]>,
    policy: SecretFilePolicy,
) -> io::Result<()> {
    #[cfg(unix)]
    if matches!(policy, SecretFilePolicy::FreshPrivate) {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid secret path"))?;
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("invalid secret filename"))?;
        let directory = private_directory::PrivateDirectory::open(parent)
            .map_err(|_| io::Error::other("private secret directory rejected"))?;
        let file = directory
            .create_new(filename)
            .map_err(|_| io::Error::other("fresh secret file rejected"))?;
        return write_secret_contents(file, contents.as_ref());
    }
    #[cfg(not(unix))]
    let _ = policy;
    ensure_secret_parent(path)?;
    write_secret_file_after_parent(path, contents)
}

#[cfg(unix)]
fn write_secret_contents(mut file: fs::File, contents: &[u8]) -> io::Result<()> {
    file.set_permissions(fs::Permissions::from_mode(SECRET_FILE_MODE))?;
    file.write_all(contents)?;
    file.sync_all()
}

pub(crate) fn replacement_target(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(target) => Ok(target),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && fs::symlink_metadata(path).is_err() =>
        {
            Ok(path.to_path_buf())
        }
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("cannot resolve {}: {error}", path.display()),
        )),
    }
}

pub(crate) fn replace_secret_file(path: &Path, contents: impl AsRef<str>) -> io::Result<()> {
    ensure_secret_parent(path)?;
    publish_private(&replacement_target(path)?, contents.as_ref())
}

const CONFIG_LOCK_RETRY: Duration = Duration::from_millis(10);
const CONFIG_LOCK_STALE: Duration = Duration::from_secs(10);

pub(crate) struct ConfigLock(PathBuf);

impl ConfigLock {
    pub(crate) fn acquire(config: &Path, wait: Duration) -> io::Result<Self> {
        let path = config.with_added_extension("lock");
        let started = Instant::now();
        loop {
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists && started.elapsed() < wait =>
                {
                    let held = fs::metadata(&path).and_then(|lock| lock.modified());
                    let held = held.ok().and_then(|since| since.elapsed().ok());
                    if held.is_some_and(|held| held > CONFIG_LOCK_STALE) {
                        let _ = fs::remove_dir(&path);
                    }
                    std::thread::sleep(CONFIG_LOCK_RETRY);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

pub(crate) fn update_private_config(
    config: &Path,
    wait: Duration,
    mut edit: impl FnMut(&str) -> io::Result<Option<String>>,
) -> io::Result<bool> {
    let file = replacement_target(config)?;
    let mut next = || match fs::read_to_string(&file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => edit(""),
        raw => edit(&raw?),
    };
    if next()?.is_none() {
        return Ok(false);
    }
    let _lock = ConfigLock::acquire(config, wait)?;
    let _target_lock = config
        .is_symlink()
        .then(|| ConfigLock::acquire(&file, wait))
        .transpose()?;
    let Some(contents) = next()? else {
        return Ok(false);
    };
    publish_private(&file, &contents)?;
    Ok(true)
}

fn publish_private(target: &Path, contents: &str) -> io::Result<()> {
    #[cfg(unix)]
    let prepared = crate::domain::atomic_write::prepare_with_permissions(
        target,
        contents,
        fs::Permissions::from_mode(SECRET_FILE_MODE),
    );
    #[cfg(not(unix))]
    let prepared = crate::domain::atomic_write::prepare(target, contents);
    prepared
        .and_then(|prepared| prepared.publish())
        .map(drop)
        .map_err(|failure| failure.error)
}

pub fn write_secret_file_preserving_parent_mode(
    path: &Path,
    contents: impl AsRef<[u8]>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    write_secret_file_after_parent(path, contents)
}

fn write_secret_file_after_parent(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    #[cfg(unix)]
    {
        if path.exists() {
            set_mode(path, SECRET_FILE_MODE)?;
        }
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(SECRET_FILE_MODE)
            .open(path)?;
        write_secret_contents(file, contents.as_ref())?;
        set_mode(path, SECRET_FILE_MODE)?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        fs::write(path, contents)
    }
}

#[cfg(all(test, unix))]
#[path = "secret_file/fresh_tests.rs"]
mod fresh_tests;

pub fn audit_or_harden_secret_file(path: &Path, label: &str) -> bool {
    #[cfg(unix)]
    {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            tracing::warn!(
                credential_file = %path.display(),
                label,
                "refusing to harden secret symlink"
            );
            return false;
        }
        if !file_type.is_file() {
            tracing::warn!(
                credential_file = %path.display(),
                label,
                "refusing to harden non-file secret path"
            );
            return false;
        }
        let mode = metadata.permissions().mode() & 0o777;
        if mode != SECRET_FILE_MODE {
            match set_mode(path, SECRET_FILE_MODE) {
                Ok(()) => tracing::warn!(
                    credential_file = %path.display(),
                    label,
                    previous_mode = format_args!("{mode:03o}"),
                    corrected_mode = "600",
                    "corrected unsafe secret file permissions"
                ),
                Err(error) => tracing::warn!(
                    credential_file = %path.display(),
                    label,
                    previous_mode = format_args!("{mode:03o}"),
                    "secret file permissions are unsafe and could not be corrected: {error}"
                ),
            }
        }
        true
    }

    #[cfg(not(unix))]
    {
        let _ = (path, label);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn write_secret_file_creates_owner_only_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("credential").join("token");
        write_secret_file(&path, "secret\n").unwrap();

        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let dir_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(dir_mode, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn replace_secret_file_through_a_symlink_keeps_the_target_directory_mode() {
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("shared");
        fs::create_dir_all(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        let target = shared.join("agentdesk.yaml");
        fs::write(&target, "old\n").unwrap();
        let link = temp.path().join("config").join("agentdesk.yaml");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        replace_secret_file(&link, "secret\n").unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "secret\n");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&target), mode(&shared)), (0o600, 0o755));
    }

    #[cfg(unix)]
    #[test]
    fn audit_or_harden_secret_file_corrects_existing_mode() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("token");
        fs::write(&path, "secret\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        assert!(audit_or_harden_secret_file(&path, "test-token"));

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn audit_or_harden_secret_file_refuses_symlink_without_chmoding_target() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("outside-token");
        let link = temp.path().join("token-link");
        fs::write(&target, "secret\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(!audit_or_harden_secret_file(&link, "test-token"));

        let target_mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(target_mode, 0o644);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_secret_file_preserving_parent_mode_keeps_existing_parent_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("runtime-root");
        fs::create_dir_all(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let path = root.join("docker-compose.postgres.yml");

        write_secret_file_preserving_parent_mode(&path, "secret\n").unwrap();

        let parent_mode = fs::metadata(&root).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(parent_mode, 0o755);
        assert_eq!(file_mode, 0o600);
    }
}
