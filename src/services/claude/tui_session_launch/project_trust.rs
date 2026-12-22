use std::io;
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
        let path = config.with_file_name(format!("{CONFIG}.lock"));
        let started = Instant::now();
        loop {
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error)
                    if error.kind() != io::ErrorKind::AlreadyExists
                        || started.elapsed() >= wait =>
                {
                    return Err(error);
                }
                Err(_) => std::thread::sleep(LOCK_RETRY),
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
    let config = claude_home
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| home.clone())
        .join(CONFIG);
    let Some(key) = approved_key(cwd, &home) else {
        return;
    };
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

fn read(file: &Path) -> io::Result<(Vec<u8>, Value)> {
    let raw = std::fs::read(file)?;
    let config = serde_json::from_slice(&raw)?;
    Ok((raw, config))
}

fn trusted(config: &Value, key: &str) -> bool {
    Path::new(key)
        .ancestors()
        .filter_map(Path::to_str)
        .any(|path| config["projects"][path][ACCEPTED] == true)
}

fn record(config: &Path, key: &str, wait: Duration) -> io::Result<bool> {
    let file = crate::utils::secret_file::replacement_target(config)?;
    if trusted(&read(&file)?.1, key) {
        return Ok(false);
    }
    let _lock = ConfigLock::acquire(config, wait)?;
    for _ in 0..3 {
        let (original, mut value) = read(&file)?;
        if trusted(&value, key) {
            return Ok(false);
        }
        value
            .as_object_mut()
            .and_then(|root| {
                root.entry("projects")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
            })
            .and_then(|projects| {
                projects
                    .entry(key)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
            })
            .ok_or_else(|| io::Error::other("unexpected Claude config shape"))?
            .insert(ACCEPTED.into(), true.into());
        let prepared = crate::domain::atomic_write::prepare_with_permissions(
            &file,
            &serde_json::to_string_pretty(&value)?,
            std::fs::metadata(&file)?.permissions(),
        )
        .map_err(|failure| failure.error)?;
        if std::fs::read(&file)? == original {
            prepared.publish().map_err(|failure| failure.error)?;
            return Ok(true);
        }
    }
    Err(io::Error::other("Claude config kept changing"))
}

#[cfg(test)]
#[path = "project_trust_tests.rs"]
mod project_trust_tests;
