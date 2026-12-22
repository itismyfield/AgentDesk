use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const CONFIG: &str = ".claude.json";
const ACCEPTED: &str = "hasTrustDialogAccepted";
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(10);

struct ConfigLock(PathBuf);

impl ConfigLock {
    fn acquire(config: &Path, wait: Duration) -> io::Result<Self> {
        let path = config.with_added_extension("lock");
        let started = Instant::now();
        loop {
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && started.elapsed() < wait => {
                    std::thread::sleep(LOCK_RETRY);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

pub(super) fn record_before_launch(claude_home: Option<&Path>, cwd: &Path) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let Some(key) = approved_key(cwd, &home) else {
        return;
    };
    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty());
    let config = claude_home
        .or_else(|| env_dir.as_deref().map(Path::new))
        .unwrap_or(&home)
        .join(CONFIG);
    match record(&config, &key, LOCK_WAIT) {
        Ok(false) => {}
        Ok(true) => tracing::info!(workspace = key, "Claude workspace trust recorded"),
        Err(error) => tracing::warn!(
            workspace = key,
            config = %config.display(),
            %error,
            "Claude workspace trust not recorded; the launch may stop at its trust dialog"
        ),
    }
}

fn approved_key(cwd: &Path, home: &Path) -> Option<String> {
    let cwd = cwd.canonicalize().ok().filter(|cwd| cwd.is_dir())?;
    let home = home.canonicalize().ok()?;
    let key = cwd.to_str()?;
    (cwd != home
        && crate::services::claude_tui::startup_dialog::workspace_trust_auto_accept_allowed(
            key,
            Some(&home),
        ))
    .then(|| key.to_string())
}

fn read(file: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(file) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn trusted(config: &Value, key: &str) -> bool {
    Path::new(key)
        .ancestors()
        .filter_map(Path::to_str)
        .any(|path| config["projects"][path][ACCEPTED] == true)
}

fn record(config: &Path, key: &str, wait: Duration) -> io::Result<bool> {
    let file = crate::utils::secret_file::replacement_target(config)?;
    if let Some(raw) = read(&file)?
        && trusted(&serde_json::from_slice(&raw)?, key)
    {
        return Ok(false);
    }
    let _lock = ConfigLock::acquire(&file, wait)?;
    for _ in 0..3 {
        let original = read(&file)?;
        let mut value: Value = serde_json::from_slice(original.as_deref().unwrap_or(b"{}"))?;
        if trusted(&value, key) {
            return Ok(false);
        }
        ["projects", key]
            .into_iter()
            .try_fold(&mut value, |parent, field| {
                let object = parent.as_object_mut()?;
                Some(object.entry(field).or_insert_with(|| json!({})))
            })
            .and_then(Value::as_object_mut)
            .ok_or_else(|| io::Error::other("unexpected Claude config shape"))?
            .insert(ACCEPTED.into(), true.into());
        let permissions = if original.is_some() {
            std::fs::metadata(&file)?.permissions()
        } else {
            std::fs::Permissions::from_mode(0o600)
        };
        let prepared = crate::domain::atomic_write::prepare_with_permissions(
            &file,
            &serde_json::to_string_pretty(&value)?,
            permissions,
        )
        .map_err(|failure| failure.error)?;
        if read(&file)? == original {
            prepared.publish().map_err(|failure| failure.error)?;
            return Ok(true);
        }
    }
    Err(io::Error::other("Claude config kept changing"))
}

#[cfg(test)]
#[path = "project_trust_tests.rs"]
mod project_trust_tests;
