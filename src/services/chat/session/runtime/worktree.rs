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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReusableFolder {
    Workspace(String),
    Worktree(WorktreeInfo, bool),
}

fn classify_reusable(
    parent_path: &str,
    candidate: &str,
    channel_scoped: bool,
    allow_workspace: bool,
) -> Option<ReusableFolder> {
    let path = std::path::Path::new(candidate);
    if !path.is_dir() {
        return None;
    }
    if allow_workspace
        && let (Ok(left), Ok(right)) = (
            std::path::Path::new(parent_path).canonicalize(),
            path.canonicalize(),
        )
        && left == right
    {
        return Some(ReusableFolder::Workspace(right.display().to_string()));
    }
    if is_managed_worktree_path(candidate)
        && restored_worktree_belongs_to_parent(parent_path, candidate)
    {
        return restored_worktree_info(Some(parent_path), candidate)
            .map(|wt| ReusableFolder::Worktree(wt, channel_scoped));
    }
    None
}

async fn live_session_cwd(
    (pg_pool, token_hash, provider): (Option<&sqlx::PgPool>, &str, &ProviderKind),
    (channel_id, logical): (u64, u64),
    resident: Option<&crate::db::dispatched_sessions::hosted_execution::HostedExecution>,
    deadline: Option<std::time::Instant>,
) -> Option<String> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    use crate::services::agy_acp::relay::launch::Spec;
    use crate::services::chat::session_canonical_identity::lookup_hosted;
    use crate::services::chat::session_locator::before_deadline;
    use crate::services::session_host::{
        HostSessionRef, InteractiveSessionHost, registry,
        thread_host::{RecordedSeat, recorded_seat},
    };

    let (record, db_unreadable) = if let Some(record) = resident {
        (Some(record.clone()), false)
    } else if let Some(pool) = pg_pool {
        let ch = channel_id.to_string();
        match before_deadline(
            deadline,
            lookup_hosted(pool, token_hash, provider.as_str(), &ch),
        )
        .await
        {
            Some(HostedLookup::Found(row)) => match row.record {
                HostedRecord::Known(r) if r.state == HostedState::Bound => (Some(*r), false),
                _ => (None, false),
            },
            Some(HostedLookup::Missing) => (None, false),
            _ => (None, true),
        }
    } else {
        (None, true)
    };
    let provider = provider.as_str().to_owned();
    tokio::task::spawn_blocking(move || {
        let local = crate::config::session_hosts::local_node();
        if let Some(record) = record {
            if local.as_deref().is_some_and(|node| {
                node != record.owner.owner_node
                    || record
                        .location
                        .as_ref()
                        .is_some_and(|loc| loc.execution_node != node)
            }) {
                return None;
            }
            if record.is_recorded() {
                let spec = crate::services::hosted_launch::relay_spec(&record)?;
                return (spec.writer_active() == Ok(true))
                    .then(|| spec.cwd().display().to_string());
            }
            return registry::working_dir(&record).map(|p| p.display().to_string());
        }
        if let Some(root) = crate::config::runtime_root()
            && let Some(cwd) = Spec::live_cwd(&root, channel_id, &provider)
        {
            return Some(cwd.display().to_string());
        }
        if db_unreadable
            && let Some(RecordedSeat::Core(ep)) = recorded_seat(channel_id, logical, &provider)
            && local.as_deref().is_none_or(|n| n == ep.execution_node)
            && let Ok(Some(host)) = registry::core_host(ep.host, &ep.socket_path)
            && let Ok(Some(cwd)) = host.current_working_dir(HostSessionRef {
                kind: ep.host,
                name: &ep.session_name,
            })
        {
            return Some(cwd.display().to_string());
        }
        None
    })
    .await
    .ok()
    .flatten()
}

pub async fn resolve_reusable_folder(
    db: (Option<&sqlx::PgPool>, &str, &ProviderKind),
    (channel_name, channel_id, logical_channel): (&str, u64, u64),
    (parent_path, allow_workspace): (&str, bool),
    resident: Option<&crate::db::dispatched_sessions::hosted_execution::HostedExecution>,
    deadline: Option<std::time::Instant>,
) -> Option<ReusableFolder> {
    if let Some(live) =
        live_session_cwd(db, (channel_id, logical_channel), resident, deadline).await
        && let Some(folder) = classify_reusable(parent_path, &live, true, true)
    {
        return Some(folder);
    }
    let restored =
        restore_thread_worktree_path_from_db(db.0, db.1, db.2, channel_name, channel_id, deadline)
            .await?;
    classify_reusable(
        parent_path,
        &restored.path,
        restored.channel_scoped,
        allow_workspace,
    )
}

pub async fn select_auto_start_folder(
    db: (Option<&sqlx::PgPool>, &str, &ProviderKind),
    core: &tokio::sync::Mutex<crate::services::chat::status::state::session::CoreState>,
    (channel_id, logical_channel, is_thread): (ChannelId, u64, bool),
    (channel_name, canonical_workspace, fixed_cwd, isolate): (
        Option<&str>,
        &str,
        Option<&str>,
        bool,
    ),
    resident: Option<&crate::db::dispatched_sessions::hosted_execution::HostedExecution>,
    deadline: Option<std::time::Instant>,
) -> (Option<WorktreeInfo>, bool) {
    if fixed_cwd.is_some() {
        return (None, false);
    }
    let conflict =
        detect_worktree_conflict(&core.lock().await.sessions, canonical_workspace, channel_id)
            .is_some();
    let ch = channel_name.unwrap_or("unknown");
    match resolve_reusable_folder(
        db,
        (ch, channel_id.get(), logical_channel),
        (canonical_workspace, !isolate),
        resident,
        deadline,
    )
    .await
    {
        Some(ReusableFolder::Worktree(wt, _)) => (Some(wt), false),
        Some(ReusableFolder::Workspace(_)) => (None, false),
        None if is_thread || conflict || isolate => {
            if core
                .lock()
                .await
                .sessions
                .get(&channel_id)
                .and_then(|s| s.current_path.as_deref())
                .is_some()
            {
                return (None, false);
            }
            match create_git_worktree(canonical_workspace, ch, db.2.as_str()) {
                Ok((worktree_path, branch_name)) => (
                    Some(WorktreeInfo {
                        original_path: canonical_workspace.to_owned(),
                        worktree_path,
                        branch_name,
                    }),
                    isolate,
                ),
                Err(_) => (None, false),
            }
        }
        None => (None, false),
    }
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
