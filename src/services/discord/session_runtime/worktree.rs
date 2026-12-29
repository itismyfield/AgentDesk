use super::super::runtime_store::worktrees_root;
use super::restore_cwd::restore_thread_worktree_path_from_db;
use super::*;
use crate::services::git::worktree_resolver::workspace_for_worktree;
pub(super) use crate::services::git::worktree_resolver::{
    is_managed_worktree_path, restored_worktree_belongs_to_parent,
};
use crate::services::git::{BaseRefUse, GitCommand, upstream_base_ref};

pub use crate::services::discord::health::state::session::WorktreeInfo;

pub fn detect_worktree_conflict(
    sessions: &HashMap<ChannelId, DiscordSession>,
    path: &str,
    my_channel: ChannelId,
) -> Option<String> {
    let norm = path.trim_end_matches('/');
    for (cid, session) in sessions {
        if *cid == my_channel {
            continue;
        }
        let other_path = if let Some(ref wt) = session.worktree {
            &wt.original_path
        } else {
            match &session.current_path {
                Some(p) => p.as_str(),
                None => continue,
            }
        };
        if other_path.trim_end_matches('/') == norm {
            return session
                .channel_name
                .clone()
                .or_else(|| Some(cid.get().to_string()));
        }
    }
    None
}

pub fn create_git_worktree(
    repo_path: &str,
    channel_name: &str,
    provider: &str,
) -> Result<(String, String), String> {
    GitCommand::new()
        .repo(repo_path)
        .args(["rev-parse", "--is-inside-work-tree"])
        .run_output()
        .map_err(|_| format!("{repo_path} is not a git repository"))?;

    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let safe_name = channel_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let branch = format!("wt/{}-{}-{}", provider, safe_name, ts);

    let wt_base = worktrees_root().ok_or("Cannot determine worktree root")?;
    std::fs::create_dir_all(&wt_base)
        .map_err(|e| format!("Failed to create worktree base dir: {}", e))?;
    let wt_dir = wt_base.join(format!("{}-{}-{}", provider, safe_name, ts));
    let wt_path = wt_dir.display().to_string();
    let base_ref = upstream_base_ref(repo_path, BaseRefUse::NewSession)?;

    GitCommand::new()
        .repo(repo_path)
        .args(["worktree", "add", "-b"])
        .arg(&branch)
        .arg(&wt_path)
        .arg(&base_ref)
        .run_output()
        .map_err(|e| format!("git worktree add failed: {}", e))?;

    let ts_log = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts_log}] 🌿 Created worktree: {} (branch: {})",
        wt_path,
        branch
    );
    Ok((wt_path, branch))
}

pub(super) fn restored_worktree_info(
    parent_path: &str,
    worktree_path: &str,
) -> Option<WorktreeInfo> {
    let branch_name = GitCommand::new()
        .repo(worktree_path)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .run_text()
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|b| !b.is_empty() && b != "HEAD")?;
    Some(WorktreeInfo {
        original_path: parent_path.to_owned(),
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
    restored_worktree_info(parent_path, &restored.path)
        .map(|worktree| (worktree, restored.channel_scoped))
}

pub fn reconstruct_managed_worktree_metadata(session: &mut DiscordSession, path: &str) {
    if session.worktree.is_none()
        && let Ok(Some(parent)) = workspace_for_worktree(path)
        && let Some(wt_info) = restored_worktree_info(&parent, path)
    {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ↻ Restored worktree metadata: {} (branch: {})",
            wt_info.worktree_path,
            wt_info.branch_name
        );
        session.worktree = Some(wt_info);
    }
}
