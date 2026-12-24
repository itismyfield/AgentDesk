use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const CONFIG: &str = ".claude.json";
const ACCEPTED: &str = "hasTrustDialogAccepted";
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(10);

pub(super) struct ClaudeConfigLock(PathBuf);

impl ClaudeConfigLock {
    pub(super) fn acquire(config: &Path, wait: Duration) -> io::Result<Self> {
        let path = config.with_added_extension("lock");
        let started = Instant::now();
        loop {
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists && started.elapsed() < wait =>
                {
                    std::thread::sleep(LOCK_RETRY);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for ClaudeConfigLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(super) fn record_before_launch(claude_home: Option<&Path>, cwd: &Path, registered: &[String]) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let Some(workspace) = registered_workspace(cwd, &home, registered) else {
        return;
    };
    let config = claude_home
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or(home)
        .join(CONFIG);
    match record(&config, &workspace, LOCK_WAIT) {
        Ok(false) => {}
        Ok(true) => tracing::info!(workspace, "Claude workspace trust recorded"),
        Err(error) => tracing::warn!(
            workspace,
            config = %config.display(),
            %error,
            "Claude workspace trust not recorded; the launch may stop at its trust dialog"
        ),
    }
}

fn registered_workspace(cwd: &Path, home: &Path, registered: &[String]) -> Option<String> {
    let home = home.canonicalize().ok()?;
    let cwd = cwd.canonicalize().ok()?;
    let below_home = |path: &Path| path != home && path.starts_with(&home);
    if !below_home(&cwd) {
        return None;
    }
    let repository = repository_root(&cwd);
    if repository.as_deref().is_some_and(|root| !below_home(root)) {
        return None;
    }
    let registered: Vec<PathBuf> = registered
        .iter()
        .filter_map(|path| Path::new(path).canonicalize().ok())
        .collect();
    [Some(cwd), repository]
        .into_iter()
        .flatten()
        .find(|path| registered.contains(path))?
        .into_os_string()
        .into_string()
        .ok()
}

fn repository_root(cwd: &Path) -> Option<PathBuf> {
    let checkout = cwd.ancestors().find(|dir| dir.join(".git").exists())?;
    let main_checkout = std::fs::read_to_string(checkout.join(".git"))
        .ok()
        .and_then(|link| {
            let git_dir = checkout.join(link.strip_prefix("gitdir:")?.trim());
            git_dir.canonicalize().ok()
        })
        .filter(|git_dir| {
            git_dir
                .parent()
                .is_some_and(|dir| dir.ends_with(".git/worktrees"))
        })
        .and_then(|git_dir| git_dir.ancestors().nth(3).map(Path::to_path_buf));
    Some(main_checkout.unwrap_or_else(|| checkout.to_path_buf()))
}

pub(super) fn record(config: &Path, workspace: &str, wait: Duration) -> io::Result<bool> {
    let file = crate::utils::secret_file::replacement_target(config)?;
    let read = || -> io::Result<Value> {
        match std::fs::read(&file) {
            Ok(raw) => Ok(serde_json::from_slice(&raw)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(json!({})),
            Err(error) => Err(error),
        }
    };
    let trusted = |value: &Value| value["projects"][workspace][ACCEPTED] == true;
    if trusted(&read()?) {
        return Ok(false);
    }
    let _claude_lock = ClaudeConfigLock::acquire(config, wait)?;
    let _target_lock = config
        .is_symlink()
        .then(|| ClaudeConfigLock::acquire(&file, wait))
        .transpose()?;
    let mut value = read()?;
    if trusted(&value) {
        return Ok(false);
    }
    ["projects", workspace]
        .into_iter()
        .try_fold(&mut value, |parent, field| {
            let object = parent.as_object_mut()?;
            Some(object.entry(field).or_insert_with(|| json!({})))
        })
        .and_then(Value::as_object_mut)
        .ok_or_else(|| io::Error::other("unexpected Claude config shape"))?
        .insert(ACCEPTED.into(), true.into());
    let permissions = match std::fs::metadata(&file) {
        Ok(metadata) => metadata.permissions(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::Permissions::from_mode(0o600)
        }
        Err(error) => return Err(error),
    };
    crate::domain::atomic_write::prepare_with_permissions(
        &file,
        &serde_json::to_string_pretty(&value)?,
        permissions,
    )
    .and_then(|prepared| prepared.publish())
    .map_err(|failure| failure.error)?;
    Ok(true)
}
