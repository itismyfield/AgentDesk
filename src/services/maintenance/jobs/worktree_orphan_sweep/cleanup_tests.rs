use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::remove_orphan_worktree_blocking;
use crate::services::git::GitCommand;
use crate::services::process::reaping::CommandReapExt;

fn git(cwd: &Path, args: &[&str]) -> String {
    GitCommand::new()
        .repo(cwd)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Cleaner test")
        .env("GIT_AUTHOR_EMAIL", "cleaner@example.invalid")
        .env("GIT_COMMITTER_NAME", "Cleaner test")
        .env("GIT_COMMITTER_EMAIL", "cleaner@example.invalid")
        .run_text()
        .unwrap()
}

fn with_worktree(test: impl FnOnce(PathBuf)) {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    let path = root.join("claude-cleanup");
    git(
        &repo,
        &["worktree", "add", "-q", "--detach", path.to_str().unwrap()],
    );
    test(path);
}

#[test]
fn guarded_cleanup_preserves_untracked_worktree() {
    with_worktree(|path| {
        let file = path.join("untracked");
        std::fs::write(&file, b"user work").unwrap();
        assert_eq!(
            remove_orphan_worktree_blocking(&path),
            Err("git_remove_failed")
        );
        assert_eq!(std::fs::read(file).unwrap(), b"user work");
    });
}

#[test]
fn guarded_cleanup_preserves_live_process_cwd() {
    with_worktree(|path| {
        let nested = path.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let child = Command::new("/bin/cat")
            .current_dir(&nested)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn_reaping()
            .unwrap();
        assert_eq!(remove_orphan_worktree_blocking(&path), Err("live_cwd"));
        assert!(nested.is_dir());

        let alias = path.with_file_name("claude-alias");
        symlink(&path, &alias).unwrap();
        assert_eq!(remove_orphan_worktree_blocking(&alias), Err("live_cwd"));
        assert!(alias.is_symlink());
        assert!(nested.is_dir());
        drop(child);
    });
}

#[test]
fn guarded_cleanup_removes_clean_unowned_worktree() {
    with_worktree(|path| {
        remove_orphan_worktree_blocking(&path).unwrap();
        assert!(!path.exists());
    });
}

#[test]
fn guarded_cleanup_preserves_unreachable_head() {
    with_worktree(|path| {
        git(&path, &["commit", "--allow-empty", "-qm", "unreferenced"]);
        assert!(git(&path, &["for-each-ref", "--contains=HEAD"]).is_empty());
        assert_eq!(
            remove_orphan_worktree_blocking(&path),
            Err("unreachable_head")
        );
        assert!(path.is_dir());
    });
}

#[test]
fn guarded_cleanup_real_pid_inventory_removes_unowned_worktree() {
    with_worktree(|path| {
        let alias = path.with_file_name("claude-alias");
        symlink(&path, &alias).unwrap();
        remove_orphan_worktree_blocking(&alias).unwrap();
        assert!(!path.exists());
    });
}
