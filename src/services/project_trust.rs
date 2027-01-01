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

fn git_dirs(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let info = git(
        root,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--git-dir",
            "--show-toplevel",
        ],
    )?;
    let mut lines = info.lines();
    let dir = Path::new(lines.next()?).canonicalize().ok()?;
    let local = Path::new(lines.next()?).canonicalize().ok()?;
    let top = Path::new(lines.next()?).canonicalize().ok()?;
    (top == root && lines.next().is_none()).then_some((dir, local))
}

fn common(root: &Path) -> Option<PathBuf> {
    git_dirs(root).map(|(dir, _)| dir)
}

pub(crate) fn commit_dirs(cwd: &Path) -> Option<Vec<PathBuf>> {
    let root = cwd.canonicalize().ok()?;
    let (common, local) = git_dirs(&root)?;
    if common == local {
        return (common == root.join(".git")).then_some(vec![common]);
    }
    if common.file_name()? != ".git" || local.parent()? != common.join("worktrees") {
        return None;
    }
    let backlink = std::fs::read_to_string(local.join("gitdir")).ok()?;
    let target = local.join(backlink.trim_end()).canonicalize().ok()?;
    (target == root.join(".git")).then_some(vec![local, common])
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
