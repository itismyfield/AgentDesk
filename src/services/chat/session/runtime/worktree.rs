use super::super::runtime_store::worktrees_root;
use super::restore_cwd::restore_thread_worktree_path_from_db;
use super::*;
use crate::services::git::{
    BaseRefUse, GitCommand, record_worktree_workspace, upstream_base_ref, workspace_for_worktree,
};
pub(super) use crate::services::git::{
    is_managed_worktree_path, restored_worktree_belongs_to_parent,
};

pub use crate::services::chat::status::state::session::WorktreeInfo;

pub fn session_workspace(session: &DiscordSession) -> Option<&str> {
    let path = session.current_path.as_deref()?;
    let wt = session
        .worktree
        .as_ref()
        .filter(|wt| wt.worktree_path == path);
    Some(wt.map_or(path, |wt| &wt.original_path))
}

pub fn detect_worktree_conflict(
    sessions: &HashMap<ChannelId, DiscordSession>,
    path: &str,
    my_channel: ChannelId,
) -> Option<String> {
    let norm = path.trim_end_matches('/');
    sessions.iter().find_map(|(id, session)| {
        if *id == my_channel || session_workspace(session)?.trim_end_matches('/') != norm {
            return None;
        }
        session
            .channel_name
            .clone()
            .or_else(|| Some(id.to_string()))
    })
}

pub fn create_git_worktree(
    repo_path: &str,
    channel_name: &str,
    provider: &str,
) -> Result<(String, String), String> {
    let source = workspace_for_worktree(repo_path, None)?;
    let repo_path = source.as_deref().unwrap_or(repo_path);
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let safe_name = channel_name.replace(|c: char| !c.is_alphanumeric() && c != '-', "_");
    let name = format!("{provider}-{safe_name}-{ts}");
    let branch = format!("wt/{name}");

    let wt_base = worktrees_root().ok_or("Cannot determine worktree root")?;
    std::fs::create_dir_all(&wt_base)
        .map_err(|e| format!("Failed to create worktree base dir: {}", e))?;
    let wt_path = wt_base.join(name).display().to_string();
    let base_ref = upstream_base_ref(repo_path, BaseRefUse::NewSession)?;

    GitCommand::new()
        .repo(repo_path)
        .args(["worktree", "add", "-b", &branch, &wt_path, &base_ref])
        .run_output()
        .map_err(|e| format!("git worktree add failed: {}", e))?;

    record_worktree_workspace(&wt_path, repo_path).map_err(|e| e.to_string())?;
    tracing::info!("🌿 Created worktree: {wt_path} (branch: {branch})");
    Ok((wt_path, branch))
}

pub fn create_thread_worktree(
    repo: &str,
    channel: &str,
    provider: &str,
) -> Result<Option<(String, String)>, String> {
    let result = create_git_worktree(repo, channel, provider);
    if result.is_err()
        && let Err(error) = GitCommand::new()
            .repo(repo)
            .env("LC_ALL", "C")
            .args(["rev-parse", "--git-dir"])
            .run_output()
        && error.status_code() == Some(128)
        && error
            .stderr_text()
            .starts_with("fatal: not a git repository (or any ")
    {
        return Ok(None);
    }
    result.map(Some)
}

pub(super) fn restored_worktree_info(
    parent: Option<&str>,
    worktree_path: &str,
) -> Option<WorktreeInfo> {
    let original_path = workspace_for_worktree(worktree_path, parent).ok()??;
    let branch_name = GitCommand::new()
        .repo(worktree_path)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .run_text()
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|b| !b.is_empty() && b != "HEAD")?;
    Some(WorktreeInfo {
        original_path,
        worktree_path: worktree_path.to_string(),
        branch_name,
    })
}

pub async fn resolve_reusable_worktree(
    pg_pool: Option<&sqlx::PgPool>,
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
    channel_id: u64,
    parent_path: &str,
    deadline: Option<std::time::Instant>,
) -> Option<(WorktreeInfo, bool)> {
    let restored = restore_thread_worktree_path_from_db(
        pg_pool,
        token_hash,
        provider,
        channel_name,
        channel_id,
        deadline,
    )
    .await
    .filter(|cwd| is_managed_worktree_path(&cwd.path))
    .filter(|cwd| restored_worktree_belongs_to_parent(parent_path, &cwd.path))?;
    restored_worktree_info(Some(parent_path), &restored.path)
        .map(|worktree| (worktree, restored.channel_scoped))
}

pub fn reconstruct_managed_worktree_metadata(
    session: &mut DiscordSession,
    path: &str,
    parent: Option<&str>,
) {
    if session.worktree.is_none()
        && let Some(wt) = restored_worktree_info(parent, path)
    {
        tracing::info!(
            "↻ Restored worktree metadata: {path} (branch: {})",
            wt.branch_name
        );
        session.worktree = Some(wt);
    }
}
