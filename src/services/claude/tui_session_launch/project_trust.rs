use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::services::channel_roles::config_projection::configured_workspaces;

const CONFIG: &str = ".claude.json";
const ACCEPTED: &str = "hasTrustDialogAccepted";
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(10);

struct ClaudeConfigLock(PathBuf);

impl ClaudeConfigLock {
    fn acquire(config: &Path, wait: Duration) -> io::Result<Self> {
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

pub(super) fn record_before_launch(claude_home: Option<&Path>, cwd: &Path) {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let Some(workspace) = registered_workspace(cwd, &home) else {
        return;
    };
    let config = claude_home
        .map(Path::to_path_buf)
        .or_else(|| {
            crate::config::test_instance::environment::provider_home("claude")
                .ok()
                .flatten()
        })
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

fn registered_workspace(cwd: &Path, home: &Path) -> Option<String> {
    let home = home.canonicalize().ok()?;
    let cwd = cwd.canonicalize().ok()?;
    let repository = repository_root(&cwd);
    let below_home = |path: &Path| path != home && path.starts_with(&home);
    if !below_home(&cwd) || repository.as_deref().is_some_and(|root| !below_home(root)) {
        return None;
    }
    let registered: Vec<PathBuf> = configured_workspaces()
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
    let output = crate::services::git::GitCommand::new()
        .repo(cwd)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .run_output()
        .ok()?;
    let common = String::from_utf8(output.stdout).ok()?;
    let common = Path::new(common.trim_end()).canonicalize().ok()?;
    common.parent().map(Path::to_path_buf)
}

fn record(config: &Path, workspace: &str, wait: Duration) -> io::Result<bool> {
    let file = crate::utils::secret_file::replacement_target(config)?;
    let read = || -> io::Result<Value> { Ok(serde_json::from_slice(&std::fs::read(&file)?)?) };
    let trusted = |value: &Value| value["projects"][workspace][ACCEPTED] == true;
    if trusted(&read()?) {
        return Ok(false);
    }
    let _lock = ClaudeConfigLock::acquire(config, wait)?;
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
    crate::domain::atomic_write::prepare_with_permissions(
        &file,
        &serde_json::to_string_pretty(&value)?,
        std::fs::metadata(&file)?.permissions(),
    )
    .and_then(|prepared| prepared.publish())
    .map_err(|failure| failure.error)?;
    Ok(true)
}

#[cfg(test)]
#[path = "project_trust_tests.rs"]
mod project_trust_tests;
