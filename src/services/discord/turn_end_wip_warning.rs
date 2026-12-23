use std::path::Path;

use crate::services::provider::ProviderKind;
use crate::utils::wip_detect::{WipWarning, check_wip_uncommitted_files};

const WIP_WARNING_MARKER: &str = "⚠️ **턴을 완료하기 전에 커밋되지 않은 변경사항을 확인하세요.**";

pub fn stash_key(provider: &ProviderKind, channel: u64) -> String {
    format!("turn_end_wip_warning:{}:{channel}", provider.as_str())
}

pub async fn store(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel: u64,
    warning: &str,
) -> Result<(), String> {
    let pool = pool.ok_or("WIP warning stash requires PostgreSQL")?;
    sqlx::query(
        "INSERT INTO kv_meta (key, value, expires_at)
         VALUES ($1, $2, NULL)
         ON CONFLICT (key) DO UPDATE
         SET value = EXCLUDED.value,
             expires_at = EXCLUDED.expires_at",
    )
    .bind(stash_key(provider, channel))
    .bind(warning.trim())
    .execute(pool)
    .await
    .map(drop)
    .map_err(|error| error.to_string())
}

pub async fn consume(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel: u64,
    warning: &str,
) -> Result<(), String> {
    let pool = pool.ok_or("WIP warning settlement requires PostgreSQL")?;
    // Delete only the borrowed value: a newer channel stash belongs to the next input.
    sqlx::query("DELETE FROM kv_meta WHERE key = $1 AND value = $2")
        .bind(stash_key(provider, channel))
        .bind(warning)
        .execute(pool)
        .await
        .map(drop)
        .map_err(|error| error.to_string())
}

pub(in crate::services::discord) fn turn_end_wip_warning_text(
    worktree_path: &str,
) -> Option<String> {
    let worktree_path = worktree_path.trim();
    if worktree_path.is_empty() {
        return None;
    }
    let workspace = Path::new(worktree_path);
    if !workspace.is_dir() {
        return None;
    }
    let warning = check_wip_uncommitted_files(workspace)?;
    Some(format_turn_end_wip_warning(&warning))
}

fn format_turn_end_wip_warning(warning: &WipWarning) -> String {
    format!(
        "{WIP_WARNING_MARKER}\n\
         작업공간: `{}`\n\
         파일 수: 스테이징됨 {}개 · 스테이징 안 됨 {}개 · 추적되지 않음 {}개\n\
         턴을 끝내기 전에 변경사항을 커밋하거나 명시적으로 폐기하세요.",
        warning.workspace.display().to_string().replace('`', "\\`"),
        warning.staged.len(),
        warning.unstaged.len(),
        warning.untracked.len()
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    use super::*;
    use crate::services::git::GitCommand;

    fn warning_for(workspace: &Path) -> Option<String> {
        turn_end_wip_warning_text(&workspace.display().to_string())
    }

    fn git_available() -> bool {
        GitCommand::new().arg("--version").run_output().is_ok()
    }

    fn init_git_repo() -> Option<TempDir> {
        if !git_available() {
            return None;
        }
        let temp = tempfile::tempdir().expect("tempdir");
        GitCommand::new()
            .repo(temp.path())
            .arg("init")
            .run_output()
            .expect("git init");
        Some(temp)
    }

    fn git(repo: &Path, args: &[&str]) {
        GitCommand::new()
            .repo(repo)
            .args(args.iter().copied())
            .run_output()
            .unwrap_or_else(|error| panic!("git {args:?} failed: {error}"));
    }

    fn committed_repo() -> Option<TempDir> {
        let temp = init_git_repo()?;
        fs::write(temp.path().join("tracked.txt"), "base\n").expect("seed tracked file");
        git(temp.path(), &["add", "tracked.txt"]);
        git(
            temp.path(),
            &[
                "-c",
                "user.name=AgentDesk Test",
                "-c",
                "user.email=agentdesk-test@example.invalid",
                "commit",
                "-m",
                "initial",
            ],
        );
        Some(temp)
    }

    #[test]
    fn dirty_warning_text_includes_path_and_counts() {
        let Some(temp) = committed_repo() else {
            return;
        };
        fs::write(temp.path().join("tracked.txt"), "modified\n").expect("modify tracked file");
        fs::write(temp.path().join("staged.txt"), "staged\n").expect("write staged file");
        git(temp.path(), &["add", "staged.txt"]);
        fs::write(temp.path().join("untracked.txt"), "untracked\n").expect("write untracked");

        let text = warning_for(temp.path()).expect("dirty warning text");

        assert!(text.contains("커밋되지 않은 변경사항"));
        assert!(text.contains(&format!("작업공간: `{}`", temp.path().display())));
        assert!(text.contains("파일 수: 스테이징됨 1개 · 스테이징 안 됨 1개 · 추적되지 않음 1개"));
        assert!(!text.contains("WARNING:"));
    }

    #[test]
    fn clean_non_git_missing_and_missing_workspace_suppress_warning() {
        let Some(clean) = committed_repo() else {
            return;
        };
        assert_eq!(warning_for(clean.path()), None);

        let non_git = tempfile::tempdir().expect("non git tempdir");
        assert_eq!(warning_for(non_git.path()), None);

        assert_eq!(warning_for(&non_git.path().join("missing")), None);

        assert_eq!(turn_end_wip_warning_text(" "), None);
    }
}
