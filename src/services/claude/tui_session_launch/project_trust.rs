use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

#[cfg(test)]
pub(super) use crate::utils::secret_file::ConfigLock as ClaudeConfigLock;

const CONFIG: &str = ".claude.json";
const ACCEPTED: &str = "hasTrustDialogAccepted";
const LOCK_WAIT: Duration = Duration::from_secs(2);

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
    crate::utils::secret_file::update_private_config(config, wait, |raw| {
        let mut value: Value = serde_json::from_str(if raw.is_empty() { "{}" } else { raw })?;
        if value["projects"][workspace][ACCEPTED] == true {
            return Ok(None);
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
        Ok(Some(serde_json::to_string_pretty(&value)?))
    })
}
