use crate::domain::provider::ProviderKind;
use std::path::{Path, PathBuf};

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let result = crate::services::platform::binary_resolver::git_command()
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .args(args)
        .output()
        .ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).ok())?
}

fn common(root: &Path) -> Option<PathBuf> {
    let info = git(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
        ],
    )?;
    let mut lines = info.lines();
    let dir = Path::new(lines.next()?).canonicalize().ok()?;
    let top = Path::new(lines.next()?).canonicalize().ok()?;
    (top == root && lines.next().is_none()).then_some(dir)
}

fn registered(cwd: &Path) -> Option<PathBuf> {
    if !cwd.is_absolute() {
        return None;
    }
    let cwd = cwd.canonicalize().ok().filter(|p| p.is_dir())?;
    let roots = crate::config::configured_workspaces()
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.canonicalize().ok())
        .collect::<Vec<_>>();
    if roots.contains(&cwd) {
        return Some(cwd);
    }
    if !cwd.join(".git").exists() {
        return None;
    }
    let common = common(&cwd)?;
    let root = roots
        .iter()
        .find(|root| self::common(root).as_ref() == Some(&common))?;
    let listed = git(root, &["worktree", "list", "--porcelain", "-z"])?;
    listed
        .split('\0')
        .filter_map(|field| field.strip_prefix("worktree "))
        .any(|path| Path::new(path).canonicalize().is_ok_and(|dir| dir == cwd))
        .then_some(cwd)
}

pub(crate) fn overrides(provider: &ProviderKind, cwd: &Path) -> Option<[String; 2]> {
    if !matches!(provider, ProviderKind::Codex | ProviderKind::Antigravity) {
        return None;
    }
    let path = registered(cwd)?;
    let path = path.to_str()?;
    match provider {
        ProviderKind::Codex => {
            let key = serde_json::to_string(path)
                .ok()?
                .replace('\u{7f}', "\\u007f");
            Some([
                "-c".into(),
                format!("projects={{{key}={{trust_level=\"trusted\"}}}}"),
            ])
        }
        ProviderKind::Antigravity => Some([
            "--settings".into(),
            serde_json::json!({"trustedWorkspaces":[path]}).to_string(),
        ]),
        _ => None,
    }
}
