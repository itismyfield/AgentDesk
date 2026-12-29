use super::*;

#[path = "runtime/live_state.rs"]
mod live_state;
pub use self::live_state::load_session_runtime_state;
#[path = "runtime/channel_routing.rs"]
mod channel_routing;
#[path = "runtime/restore_cwd.rs"]
pub mod restore_cwd;
#[path = "runtime/worktree.rs"]
mod worktree;

use self::channel_routing::choose_restore_channel_name;
#[cfg(any(test, feature = "test-support"))]
pub use self::channel_routing::remember_thread_parent_for_tests;
pub use self::channel_routing::{
    IntakeChannelObservation, intake_parent_id, observe_intake_channel,
    resolve_intake_channel_binding_status,
};
pub use self::channel_routing::{
    RuntimeChannelBindingStatus, checked_thread_parent, fallback_channel_name, known_thread_parent,
    provider_handles_channel, read_thread_parent, resolve_channel_category, resolve_channel_name,
    resolve_is_dm_channel, resolve_queued_channel_binding_status,
    resolve_runtime_channel_binding_status, resolve_thread_parent,
    resolve_thread_parent_and_record, synthetic_thread_channel_name,
    validate_queued_channel_routing, validate_rest_channel_routing_with_parent,
};
#[cfg(any(test, feature = "test-support"))]
pub use self::restore_cwd::restore_thread_worktree_path_from_db;
pub use self::restore_cwd::{
    db_cwd_is_reusable_worktree, select_restored_session_path, session_path_is_usable,
};
use self::restore_cwd::{
    persist_session_cwd_to_db, restore_hosted_cwd, restore_session_cwd_from_db,
};
pub(crate) use self::worktree::session_workspace;

pub async fn channel_workspace(shared: &SharedData, channel: ChannelId) -> Option<String> {
    let data = shared.core.lock().await;
    data.sessions
        .get(&channel)
        .and_then(session_workspace)
        .map(str::to_owned)
}

pub use self::worktree::{
    WorktreeInfo, create_git_worktree, detect_worktree_conflict,
    reconstruct_managed_worktree_metadata, resolve_reusable_worktree,
};
pub use intake_reads::{
    cached_intake_read, push_intake_read, read_deadline, restart_intake_reads, scope_intake_reads,
    scope_read_deadline, without_intake_cache,
};
#[path = "runtime/intake_reads"]
mod intake_reads {
    use adk_runtime::services::discord_http::REQUEST_LIMIT;
    use tokio::time::Instant;
    tokio::task_local! {
        static INTAKE_READS: Option<std::cell::RefCell<Option<Box<dyn std::any::Any + Send>>>>;
        static INTAKE_DEADLINE: std::cell::Cell<Option<Instant>>;
    }

    pub fn without_intake_cache<F: Future>(handler: F) -> impl Future<Output = F::Output> {
        INTAKE_READS.scope(None, handler)
    }

    pub fn cached_intake_read<T: 'static, R>(find: impl FnOnce(&[T]) -> Option<R>) -> Option<R> {
        INTAKE_READS
            .try_with(|reads| {
                let cache = reads.as_ref()?.borrow();
                find(cache.as_ref()?.downcast_ref::<Vec<T>>()?)
            })
            .ok()
            .flatten()
    }

    pub fn push_intake_read<T: Send + 'static>(make: impl FnOnce() -> T) {
        let _ = INTAKE_READS.try_with(|reads| {
            if let Some(reads) = reads
                && let Some(cache) = reads
                    .borrow_mut()
                    .get_or_insert_with(|| Box::new(Vec::<T>::new()))
                    .downcast_mut::<Vec<T>>()
            {
                cache.push(make());
            }
        });
    }

    pub fn scope_intake_reads<F: Future>(
        enabled: bool,
        handler: F,
    ) -> impl Future<Output = F::Output> {
        scope_read_deadline(enabled.then(|| Instant::now() + REQUEST_LIMIT), handler)
    }

    pub fn scope_read_deadline<F: Future>(
        deadline: Option<Instant>,
        handler: F,
    ) -> impl Future<Output = F::Output> {
        INTAKE_DEADLINE.scope(
            deadline.into(),
            INTAKE_READS.scope(deadline.map(|_| Default::default()), handler),
        )
    }

    pub fn read_deadline() -> Option<Instant> {
        INTAKE_DEADLINE
            .try_with(std::cell::Cell::get)
            .ok()
            .flatten()
    }

    pub fn restart_intake_reads() {
        let _ =
            INTAKE_READS.try_with(|reads| reads.as_ref().map(|cache| cache.borrow_mut().take()));
        if read_deadline().is_some_and(|deadline| deadline <= Instant::now()) {
            let _ = INTAKE_DEADLINE
                .try_with(|deadline| deadline.set(Some(Instant::now() + REQUEST_LIMIT)));
        }
    }
}
use super::shared_state::{ChannelCache, TurnIo};

use crate::logging::intake_stage::{self, Span};
use crate::services::chat::status::state::session::EngineSession;
pub use crate::services::chat::status::state::session::EngineSession as DiscordSession;

pub fn validated_path(
    session: &mut EngineSession,
    channel_id: impl std::fmt::Display,
) -> Option<String> {
    let current_path = session.current_path.as_ref()?;
    if session_path_is_usable(current_path) {
        return Some(current_path.clone());
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] ⚠ Ignoring stale local session path for channel {}: {}",
        channel_id,
        current_path
    );
    session.current_path = None;
    session.worktree = None;
    None
}

pub async fn rebind_channel_session(
    shared: &SharedData,
    channel_id: ChannelId,
    cwd: &str,
    session_id: &str,
) -> (Option<String>, Option<String>) {
    let mut data = shared.core.lock().await;
    let session = data.session_entry(channel_id);
    let previous_path = session.current_path.clone();
    let previous_session_id = session.session_id.clone();
    session.channel_id = Some(channel_id.get());
    session.last_active = tokio::time::Instant::now();
    session.current_path = Some(cwd.to_string());
    session.worktree = None;
    session.restore_provider_session(Some(session_id.to_string()));
    let parent = settings::resolve_workspace(channel_id, session.channel_name.as_deref());
    reconstruct_managed_worktree_metadata(session, cwd, parent.as_deref());
    (previous_path, previous_session_id)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn resume_launch_state_for_tests(
    shared: &SharedData,
    channel_id: ChannelId,
) -> Option<(Option<String>, String)> {
    let mut data = shared.core.lock().await;
    let (session_id, _, cwd) = load_session_runtime_state(&mut data.sessions, channel_id)?;
    Some((session_id, cwd))
}

pub fn missing_workspace_notice(workspace: Option<&str>) -> String {
    let Some(path) = workspace.filter(|p| !p.is_empty()) else {
        return "이 채널에 작업 폴더가 설정되지 않아 시작하지 못했어요. 작업 폴더를 설정한 뒤 요청을 다시 보내 주세요.".into();
    };
    let folder = std::path::Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    let node = crate::config::session_hosts::local_node()
        .unwrap_or_else(crate::services::platform::hostname_short);
    format!(
        "이 컴퓨터(`{node}`)에 `{folder}` 작업 폴더가 없어 시작하지 못했어요. 폴더를 만들거나 `/node`로 다른 컴퓨터를 고른 뒤 요청을 다시 보내 주세요."
    )
}

pub async fn auto_restore_session(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    gateway: &TurnIo,
) -> Option<String> {
    let binding = Span::current("restore_binding");
    let status = resolve_runtime_channel_binding_status(
        shared.turn_io().as_ref().unwrap_or(gateway),
        &shared.provider,
        channel_id,
    )
    .await;
    binding.finish(match status {
        RuntimeChannelBindingStatus::Owned => "owned",
        RuntimeChannelBindingStatus::Unowned => "unowned",
        RuntimeChannelBindingStatus::Unknown => "unknown",
    });
    if status == RuntimeChannelBindingStatus::Unowned {
        return None;
    }

    auto_restore_session_force(shared, channel_id, gateway).await
}

pub async fn auto_restore_session_force(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    gateway: &TurnIo,
) -> Option<String> {
    let deadline = crate::utils::bridge_deadline::current();
    intake_stage::mark_current("restore_start");
    let restore = Span::current("restore");
    let selected = shared.turn_io();
    let io = selected.as_ref().unwrap_or(gateway);
    let (live_ch_name, cat_name) =
        resolve_channel_category(io, shared.http.channel_cache().as_ref(), channel_id).await;
    let (existing_channel_name, current_path, snapshot) = {
        let data = intake_stage::lock_wait("restore_lock", shared.core.lock()).await;
        data.sessions
            .get(&channel_id)
            .map(|session| {
                (
                    session.channel_name.clone(),
                    session.current_path.clone(),
                    Some((session.born_generation, session.selector_generation)),
                )
            })
            .unwrap_or_default()
    };
    let has_path = current_path.is_some();
    let restore_ch_name = choose_restore_channel_name(
        existing_channel_name.as_deref(),
        live_ch_name.as_deref(),
        resolve_thread_parent(io, channel_id).await,
        channel_id,
    )
    .or_else(|| super::adk_session::registered_channel_fallback_name(channel_id, &shared.provider));
    let configured_path = settings::resolve_workspace(channel_id, restore_ch_name.as_deref());
    let (last_path, provider, hosted_reconciled) = {
        let provider = shared.settings.read().await.provider.clone();
        let restored_cwd = if let Some(ch) = restore_ch_name.as_ref() {
            let timing = Span::current("restore_pg_cwd");
            let cwd = restore_session_cwd_from_db(
                shared.pg_pool.as_ref(),
                &shared.token_hash,
                &provider,
                ch,
                channel_id.get(),
                deadline,
            )
            .await;
            timing.finish(if cwd.is_some() {
                "found"
            } else {
                "unavailable_or_missing"
            });
            cwd
        } else {
            None
        };
        let db_cwd_channel_scoped = restored_cwd.as_ref().is_some_and(|r| r.channel_scoped);
        let mut db_cwd = restored_cwd.map(|restored| restored.path).filter(|path| {
            let timing = Span::current("restore_path_probe");
            let usable = !path.is_empty() && session_path_is_usable(path);
            timing.finish(if usable { "usable" } else { "not_usable" });
            usable
        });

        let hosted = restore_hosted_cwd(
            shared,
            &provider,
            channel_id,
            db_cwd.as_deref(),
            current_path.as_deref(),
            configured_path.as_deref(),
            deadline,
        )
        .await;
        let hosted_reconciled = matches!(&hosted, Ok(Some(_)));
        if let Ok(Some(path)) = hosted {
            db_cwd = Some(path);
        }
        let persisted_path = if has_path {
            None
        } else {
            let timing = Span::current("restore_saved_path_lookup");
            let path = load_last_session_path_async(
                shared.pg_pool.as_ref(),
                &shared.token_hash,
                channel_id.get(),
                deadline,
            )
            .await;
            timing.finish(if path.is_some() {
                "found"
            } else {
                "unavailable_or_missing"
            });
            path
        };

        let reusable_worktree = if db_cwd_channel_scoped {
            let timing = Span::current("restore_worktree_validation");
            let reusable =
                db_cwd_is_reusable_worktree(configured_path.as_deref(), db_cwd.as_deref());
            timing.finish(if reusable { "reusable" } else { "not_reusable" });
            reusable
        } else {
            false
        };
        if let (Some(configured), Some(restored)) = (configured_path.as_ref(), db_cwd.as_ref())
            && configured != restored
            && !reusable_worktree
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ⚠ Ignoring restored DB cwd for channel {}: {} (configured workspace: {})",
                channel_id,
                restored,
                configured
            );
        }

        let last_path = if hosted_reconciled {
            db_cwd
        } else {
            select_restored_session_path(
                configured_path.clone(),
                db_cwd,
                persisted_path,
                reusable_worktree,
            )
        };
        (last_path, provider, hosted_reconciled)
    };

    let lock = shared.core.lock();
    let mut data = intake_stage::lock_wait("restore_lock_apply", lock).await;
    if let Some(session) = data.sessions.get_mut(&channel_id) {
        if hosted_reconciled {
            if snapshot != Some((session.born_generation, session.selector_generation))
                || session.current_path != current_path
            {
                restore.finish("restore_superseded");
                return configured_path;
            }
            if session.current_path != last_path {
                session.current_path.clone_from(&last_path);
                session.worktree = None;
            }
        }
        session.channel_id = Some(channel_id.get());
        session.last_active = tokio::time::Instant::now();
        session.channel_name = restore_ch_name.clone();
        session.category_name = cat_name.clone();
        if session.current_path.is_some() || last_path.is_none() {
            let result = if session.current_path.is_some() {
                "reused"
            } else {
                "no_path"
            };
            if let Some(path) = session.current_path.clone() {
                reconstruct_managed_worktree_metadata(session, &path, configured_path.as_deref());
            }
            intake_stage::after(async {
                restore.defer(result);
                drop(data);
            })
            .await;
            return configured_path;
        }
    }

    if let Some(last_path) = last_path
        && session_path_is_usable(&last_path)
    {
        let session = data.session_entry(channel_id);
        session.channel_id = Some(channel_id.get());
        session.last_active = tokio::time::Instant::now();
        session.channel_name = restore_ch_name.clone();
        session.category_name = cat_name.clone();
        session.current_path = Some(last_path.clone());
        reconstruct_managed_worktree_metadata(session, &last_path, configured_path.as_deref());
        intake_stage::after(async {
            restore.defer("restored");
            drop(data);
        })
        .await;

        let skills = Span::current("restore_skills");
        super::skills_scan::merge_restored_project_skills(shared, &provider, &last_path).await;
        skills.finish("completed");
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!("  [{ts}] ↻ Auto-restored session: {last_path}");
    } else {
        intake_stage::after(async {
            restore.defer("no_usable_path");
            drop(data);
        })
        .await;
    }
    configured_path
}

pub async fn bootstrap_thread_session(
    shared: &Arc<SharedData>,
    thread_channel_id: ChannelId,
    parent_path: &str,
    io: &TurnIo,
    cache: Option<&ChannelCache>,
) -> bool {
    let deadline = crate::utils::bridge_deadline::current();
    let restore = Span::current("restore_thread");
    let eligibility = Span::current("restore_thread_eligibility");
    let Some((parent_id, parent_name)) =
        resolve_thread_parent_and_record(io, thread_channel_id).await
    else {
        eligibility.finish("refused");
        restore.finish("refused");
        return false;
    };
    if !crate::services::session_host::host_decision::admits_thread_bootstrap(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        &shared.provider,
        thread_channel_id.get(),
    )
    .await
    {
        eligibility.finish("refused");
        restore.finish("refused");
        return false;
    }
    eligibility.finish("eligible");
    let (_, cat_name) = resolve_channel_category(io, cache, thread_channel_id).await;
    let provider_kind = shared.settings.read().await.provider.clone();
    let parent = parent_name.unwrap_or_else(|| format!("{parent_id}"));
    let ch = synthetic_thread_channel_name(&parent, thread_channel_id);
    let exists = {
        let data = intake_stage::lock_wait("restore_thread_lock", shared.core.lock()).await;
        data.sessions.contains_key(&thread_channel_id)
    };
    if exists {
        restore.finish("already_present");
        return false;
    }
    let lookup = Span::current("restore_thread_worktree_lookup");
    let restored_worktree = resolve_reusable_worktree(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        &provider_kind,
        &ch,
        thread_channel_id.get(),
        parent_path,
        deadline,
    )
    .await
    .map(|(worktree, _)| worktree);
    lookup.finish(if restored_worktree.is_some() {
        "found"
    } else {
        "unavailable_or_missing"
    });
    intake_stage::after(apply_thread_bootstrap(
        shared,
        thread_channel_id,
        parent_path,
        provider_kind,
        (Some(ch.clone()), cat_name, ch),
        restored_worktree,
        restore,
    ))
    .await
}

async fn apply_thread_bootstrap(
    shared: &Arc<SharedData>,
    thread_channel_id: ChannelId,
    parent_path: &str,
    provider_kind: ProviderKind,
    (ch_name, cat_name, ch): (Option<String>, Option<String>, String),
    restored_worktree: Option<WorktreeInfo>,
    restore: Span,
) -> bool {
    let mut data = intake_stage::lock_wait("restore_thread_lock_apply", shared.core.lock()).await;
    if data.sessions.contains_key(&thread_channel_id) {
        restore.defer("already_present");
        return false;
    }

    let session = data.session_entry(thread_channel_id);
    session.channel_name = ch_name;
    session.category_name = cat_name;
    if let Some(wt_info) = restored_worktree {
        let restored_path = wt_info.worktree_path.clone();
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ↻ Restored thread worktree: {} (branch: {})",
            wt_info.worktree_path,
            wt_info.branch_name
        );
        session.worktree = Some(wt_info);
        session.current_path = Some(restored_path.clone());
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!("  [{ts}] ↻ Bootstrapped thread session: {restored_path}");
        restore.defer("reused_worktree");
        return true;
    }

    let effective_path = {
        let provider_str = provider_kind.as_str().to_string();
        let (repo, channel) = (parent_path.to_string(), ch.clone());
        let git = Span::current("restore_git_worktree");
        let created = tokio::task::spawn_blocking(move || {
            create_git_worktree(&repo, &channel, &provider_str)
        })
        .await
        .unwrap_or_else(|error| Err(format!("worktree task failed: {error}")));
        git.defer(if created.is_ok() { "created" } else { "failed" });
        match created {
            Ok((wt_path, branch)) => {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] 🌿 Thread worktree created: {} (branch: {})",
                    wt_path,
                    branch
                );
                session.worktree = Some(WorktreeInfo {
                    original_path: parent_path.to_string(),
                    worktree_path: wt_path.clone(),
                    branch_name: branch,
                });
                wt_path
            }
            Err(e) => {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] ⚠ Thread worktree creation failed: {e}, falling back to parent path"
                );
                parent_path.to_string()
            }
        }
    };
    session.current_path = Some(effective_path.clone());
    let created_worktree = session.worktree.is_some();
    drop(data);
    if created_worktree {
        let deadline = crate::utils::bridge_deadline::current();
        if let Some(pool) = shared.pg_pool.as_ref()
            && let Some(keys) = restore_cwd::cwd_keys(
                pool,
                &shared.token_hash,
                &provider_kind,
                &ch,
                thread_channel_id.get(),
                deadline,
            )
            .await
        {
            for key in keys {
                if persist_session_cwd_to_db(
                    shared,
                    &provider_kind,
                    &key,
                    thread_channel_id,
                    &effective_path,
                    deadline,
                )
                .await
                {
                    break;
                }
            }
        }
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!("  [{ts}] ↻ Bootstrapped thread session: {effective_path}");
    restore.defer(if created_worktree {
        "created_worktree"
    } else {
        "parent_fallback"
    });
    true
}

#[cfg(test)]
#[path = "runtime/select_restored_session_path_tests"]
mod select_restored_session_path_tests {
    use super::{select_restored_session_path, session_path_is_usable};

    struct FixturePaths {
        _root: tempfile::TempDir,
        base: String,
        wt: String,
        yaml: String,
    }

    fn fixture_paths() -> FixturePaths {
        let root = tempfile::tempdir().expect("temp root");
        let base = root.path().join("workspaces").join("agentdesk");
        let wt = root.path().join("worktrees").join("claude-adk-cc-113822");
        let yaml = root.path().join("yaml").join("path");
        std::fs::create_dir_all(&base).expect("base dir");
        std::fs::create_dir_all(&wt).expect("worktree dir");
        std::fs::create_dir_all(&yaml).expect("yaml dir");
        FixturePaths {
            _root: root,
            base: base.display().to_string(),
            wt: wt.display().to_string(),
            yaml: yaml.display().to_string(),
        }
    }

    #[test]
    fn reusable_worktree_outranks_configured_base() {
        let paths = fixture_paths();
        let selected = select_restored_session_path(
            Some(paths.base.clone()),
            Some(paths.wt.clone()),
            None,
            true,
        );
        assert_eq!(selected.as_deref(), Some(paths.wt.as_str()));
    }

    #[test]
    fn non_reusable_db_cwd_keeps_configured_priority() {
        let paths = fixture_paths();
        let selected = select_restored_session_path(
            Some(paths.base.clone()),
            Some(paths.wt.clone()),
            None,
            false,
        );
        assert_eq!(selected.as_deref(), Some(paths.base.as_str()));
    }

    #[test]
    fn falls_back_to_db_cwd_then_yaml_when_no_configured() {
        let paths = fixture_paths();
        let selected = select_restored_session_path(
            None,
            Some(paths.wt.clone()),
            Some(paths.yaml.clone()),
            false,
        );
        assert_eq!(selected.as_deref(), Some(paths.wt.as_str()));

        let selected = select_restored_session_path(None, None, Some(paths.yaml.clone()), true);
        assert_eq!(selected.as_deref(), Some(paths.yaml.as_str()));
    }

    #[test]
    fn legacy_remote_profile_names_do_not_bypass_local_path_validation() {
        let missing = "/agentdesk/remote-only/path";
        assert!(
            !session_path_is_usable(missing),
            "remote-profile compatibility names must not make remote-only paths usable"
        );
        let selected = select_restored_session_path(
            Some(missing.into()),
            Some("~/remote-shell-cwd".into()),
            None,
            true,
        );
        assert_eq!(
            selected, None,
            "restored paths must be real local directories while remote SSH is disabled"
        );
    }
}

#[cfg(test)]
#[path = "runtime/worktree_reuse_channel_isolation_tests"]
mod worktree_reuse_channel_isolation_tests {
    use super::{restore_session_cwd_from_db, restore_thread_worktree_path_from_db};
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::adk_session::build_namespaced_session_key;

    #[test]
    fn new_worktrees_and_issue_scans_follow_the_project_remote() {
        use crate::services::git::{GitCommand, git_mainline_issue_numbers};

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let repo = root.path().join("mobile-dive");
        std::fs::create_dir(&repo).unwrap();
        let repo = repo.to_str().unwrap();
        let git = |path: &str, command: &str| {
            GitCommand::new()
                .repo(path)
                .args(command.split_whitespace())
                .run_text()
                .unwrap()
        };
        for command in [
            "init -b main",
            "config branch.autoSetupMerge true",
            "config user.name Test",
            "config user.email test@example.invalid",
            "remote add origin .",
            "commit --allow-empty -m #1",
            "fetch origin",
            "remote set-head origin main",
            "switch -c device-build --track origin/main",
        ] {
            git(repo, command);
        }
        let start = |dir: &str, name: &str, provider: &str| {
            super::create_git_worktree(dir, name, provider).unwrap().0
        };
        let subject = |dir: &str| git(dir, "log -1 --format=%s").trim().to_owned();
        let origin = start(repo, "origin-only", "claude");
        assert_eq!(subject(&origin), "#1");
        git(repo, "remote add fork .");
        git(repo, "commit --allow-empty -m #2");
        git(repo, "fetch fork device-build:refs/remotes/fork/main");
        git(
            repo,
            "worktree add -b independent ../mobile-dive-independent fork/main",
        );
        let main = repo;
        let workspace = root.path().join("mobile-dive-independent");
        let repo = workspace.to_str().unwrap();
        git(repo, "commit --allow-empty -m local");
        crate::services::chat::agentdesk_config::write_bindings_for_test(
            root.path(),
            serde_json::json!([{"id":"app","name":"App","provider":"codex",
                "channels":{"codex":{"id":"123","workspace":repo},
                            "claude":{"id":"124","workspace":main}}}]),
        );
        let thread = start(repo, "thread", "claude");
        let channel = start(repo, "channel", "codex");
        git(&channel, "switch -c wt/without-upstream");
        let nested = start(&channel, "nested", "codex");
        let gemini = start(repo, "channel", "gemini");
        assert_eq!(
            [&thread, &channel, &nested, &gemini].map(|dir| subject(dir)),
            ["#2"; 4]
        );
        assert_eq!(subject(&start(&origin, "original", "claude")), "#1");
        assert_eq!(git_mainline_issue_numbers(&origin).unwrap(), [1]);
        assert_eq!(git_mainline_issue_numbers(&nested).unwrap(), [1, 2]);
        let mut restored = super::DiscordSession::new(super::ChannelId::new(123));
        restored.current_path = Some(channel.clone());
        super::reconstruct_managed_worktree_metadata(&mut restored, &channel, None);
        assert_eq!(super::session_workspace(&restored), Some(repo));
        restored.current_path = Some(main.to_owned());
        assert_eq!(super::session_workspace(&restored), Some(main));
        git(
            main,
            "worktree add -b legacy ../worktrees/legacy origin/main",
        );
        let old = root.path().join("worktrees/legacy");
        let old = old.to_str().unwrap();
        assert_eq!(git_mainline_issue_numbers(old).unwrap(), [1]);
        restored.current_path = Some(old.to_owned());
        restored.worktree = None;
        super::reconstruct_managed_worktree_metadata(&mut restored, old, Some(repo));
        assert_eq!(super::session_workspace(&restored), Some(repo));
        for command in [
            "switch main",
            "merge --ff-only fork/main",
            "branch topic",
            "commit --allow-empty -m #3",
            "switch -c trunk",
            "commit --allow-empty -m #4",
            "fetch fork",
            "remote set-head fork trunk",
            "switch -c feature",
            "commit --allow-empty -m #5",
            "branch --set-upstream-to=fork/topic",
        ] {
            git(repo, command);
        }
        let check = |parent: &str, name: &str, expected: i64| {
            let path = start(parent, name, "codex");
            assert_eq!(subject(&path), format!("#{expected}"), "{name}");
            let issues = (1..=expected).collect::<Vec<_>>();
            for dir in [parent, path.as_str()] {
                assert_eq!(
                    git_mainline_issue_numbers(dir).unwrap(),
                    issues,
                    "{name} {dir}"
                );
            }
            path
        };
        check(repo, "fork-head", 4);
        git(repo, "branch --set-upstream-to=origin/main");
        let old = check(repo, "origin-feature", 1);
        git(repo, "branch --set-upstream-to=fork/topic");
        git(repo, "remote set-head fork -d");
        check(repo, "fork-main", 3);
        check(&old, "old-origin", 3);
        git(&old, "switch -c feat/task");
        check(&old, "feature-parent", 3);
        git(&old, "switch --detach");
        check(&old, "detached-parent", 3);
        git(&old, "switch -c wt/untracked");
        check(&old, "untracked-parent", 3);
        git(repo, "branch -rd fork/main");
        let topic = check(repo, "fork-topic", 2);
        git(repo, "branch --set-upstream-to=fork/trunk");
        check(&topic, "changed-upstream", 4);
        git(repo, "branch --set-upstream-to=topic");
        check(repo, "local-upstream", 1);
        git(repo, "switch main");
        git(repo, "branch --set-upstream-to=origin/main");
        check(repo, "origin-main", 1);
        check(&topic, "reverse-remote", 1);
        git(repo, "fetch origin trunk");
        git(repo, "remote set-head origin trunk");
        git(repo, "switch --detach");
        check(repo, "detached", 4);
    }

    async fn seed_session(
        pool: &sqlx::PgPool,
        session_key: &str,
        channel_id: Option<&str>,
        cwd: &str,
    ) {
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, cwd, channel_id, last_heartbeat)
             VALUES ($1, 'claude', 'idle', $2, $3, NOW())",
        )
        .bind(session_key)
        .bind(cwd)
        .bind(channel_id)
        .execute(pool)
        .await
        .expect("seed sessions row");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn name_collision_does_not_cross_channels() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3207";
        let collide_name = "shared-name";
        let tmux_name = provider.build_tmux_session_name(collide_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let channel_a: u64 = 111_111_111_111_111_111;
        let channel_b: u64 = 222_222_222_222_222_222;
        let owner_cwd = "/home/u/.adk/release/worktrees/claude-shared-name-20260101-000000";

        seed_session(&pool, &session_key, Some(&channel_a.to_string()), owner_cwd).await;

        let owner = restore_thread_worktree_path_from_db(
            Some(&pool),
            token_hash,
            &provider,
            collide_name,
            channel_a,
            None,
        )
        .await
        .map(|restored| restored.path);
        assert_eq!(
            owner.as_deref(),
            Some(owner_cwd),
            "the owning channel must resolve its own persisted worktree"
        );

        let cross = restore_thread_worktree_path_from_db(
            Some(&pool),
            token_hash,
            &provider,
            collide_name,
            channel_b,
            None,
        )
        .await
        .map(|restored| restored.path);
        assert_eq!(
            cross, None,
            "a different channel sharing the same session_key must NOT resolve \
             another channel's persisted worktree"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_null_channel_id_single_row_is_reused() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3216-legacy";
        let channel_name = "legacy-chan";
        let tmux_name = provider.build_tmux_session_name(channel_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let channel_id: u64 = 333_333_333_333_333_333;
        let cwd = "/home/u/.adk/release/worktrees/claude-legacy-chan-20260101-000000";

        seed_session(&pool, &session_key, None, cwd).await;

        let resolved = restore_thread_worktree_path_from_db(
            Some(&pool),
            token_hash,
            &provider,
            channel_name,
            channel_id,
            None,
        )
        .await
        .map(|restored| restored.path);
        assert_eq!(
            resolved.as_deref(),
            Some(cwd),
            "a single legacy NULL-channel_id row must be reused via the #3216 \
             safe fallback so the legacy session keeps its transcript worktree"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fallback_refused_when_single_row_has_different_channel() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3216-wrongchan";
        let channel_name = "wrong-chan";
        let tmux_name = provider.build_tmux_session_name(channel_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let owner_channel: u64 = 121_212_121_212_121_212;
        let requester_channel: u64 = 343_434_343_434_343_434;

        seed_session(
            &pool,
            &session_key,
            Some(&owner_channel.to_string()),
            "/home/u/.adk/release/worktrees/claude-wrong-chan-owner",
        )
        .await;

        let resolved = restore_thread_worktree_path_from_db(
            Some(&pool),
            token_hash,
            &provider,
            channel_name,
            requester_channel,
            None,
        )
        .await
        .map(|restored| restored.path);
        assert_eq!(
            resolved, None,
            "a single row with a different non-null channel_id must not be \
             reused by another channel"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restart_restore_cwd_does_not_cross_channels() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3207-restore";
        let collide_name = "shared-restore-name";
        let tmux_name = provider.build_tmux_session_name(collide_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let channel_a: u64 = 444_444_444_444_444_444;
        let channel_b: u64 = 555_555_555_555_555_555;
        let owner_cwd = "/home/u/.adk/release/worktrees/claude-shared-restore-20260101-000000";

        seed_session(&pool, &session_key, Some(&channel_a.to_string()), owner_cwd).await;

        let owner = restore_session_cwd_from_db(
            Some(&pool),
            token_hash,
            &provider,
            collide_name,
            channel_a,
            None,
        )
        .await;
        assert_eq!(
            owner.as_ref().map(|r| r.path.as_str()),
            Some(owner_cwd),
            "the owning channel must resolve its own restart-restore cwd"
        );
        assert!(
            owner.as_ref().map(|r| r.channel_scoped).unwrap_or(false),
            "an exact channel-id match must be marked channel_scoped (#3219)"
        );

        let cross = restore_session_cwd_from_db(
            Some(&pool),
            token_hash,
            &provider,
            collide_name,
            channel_b,
            None,
        )
        .await;
        assert!(
            cross.is_none(),
            "a different channel sharing the same session_key must NOT resolve \
             another channel's restart-restore cwd"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restart_restore_cwd_legacy_null_single_row_is_reused() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3216-restore-legacy";
        let channel_name = "legacy-restore-chan";
        let tmux_name = provider.build_tmux_session_name(channel_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let channel_id: u64 = 666_666_666_666_666_666;
        let cwd = "/home/u/.adk/release/worktrees/claude-legacy-restore-20260101-000000";

        seed_session(&pool, &session_key, None, cwd).await;

        let resolved = restore_session_cwd_from_db(
            Some(&pool),
            token_hash,
            &provider,
            channel_name,
            channel_id,
            None,
        )
        .await;
        assert_eq!(
            resolved.as_ref().map(|r| r.path.as_str()),
            Some(cwd),
            "a single legacy NULL-channel_id row must be reused for restart \
             restore via the #3216 safe fallback"
        );
        assert!(
            !resolved.as_ref().map(|r| r.channel_scoped).unwrap_or(true),
            "a NULL-channel_id legacy fallback must NOT be channel_scoped, so it \
             is never elevated over the configured base (#3219)"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn exact_owned_row_with_null_cwd_is_channel_scoped_empty_path() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3219-null-cwd";
        let channel_name = "null-cwd-owner";
        let tmux_name = provider.build_tmux_session_name(channel_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let channel_id: u64 = 777_777_777_777_777_777;

        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, cwd, channel_id, last_heartbeat)
             VALUES ($1, 'claude', 'idle', NULL, $2, NOW())",
        )
        .bind(&session_key)
        .bind(channel_id.to_string())
        .execute(&pool)
        .await
        .expect("seed NULL-cwd owned row");

        let resolved = restore_session_cwd_from_db(
            Some(&pool),
            token_hash,
            &provider,
            channel_name,
            channel_id,
            None,
        )
        .await;
        assert!(
            resolved.as_ref().map(|r| r.channel_scoped).unwrap_or(false),
            "an exact channel-owned row must be channel_scoped even when its cwd \
             is NULL (#3219 ownership from row existence)"
        );
        assert_eq!(
            resolved.as_ref().map(|r| r.path.as_str()),
            Some(""),
            "a NULL cwd resolves to an empty path; the caller's usability filter \
             then drops it from db_cwd while preserving ownership"
        );

        pool.close().await;
        pg_db.drop().await;
    }

    #[test]
    fn reconcile_refused_when_tmux_cwd_not_managed_or_unusable() {
        let db = "/home/u/.adk/release/worktrees/claude-chan-DB";
        let transient = "/tmp/some-transient-path";
        assert_eq!(
            super::restore_cwd::reconcile_recovery_cwd(Some(db), Some(transient), false, true),
            None,
            "an unmanaged tmux cwd must never override the DB cwd"
        );
        assert_eq!(
            super::restore_cwd::reconcile_recovery_cwd(Some(db), Some(transient), true, false),
            None,
            "an unusable tmux cwd must never override the DB cwd"
        );
        assert_eq!(
            super::restore_cwd::reconcile_recovery_cwd(Some(db), None, false, false),
            None,
            "absent live tmux must keep existing behavior"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconcile_corrects_db_cwd_and_stamps_channel() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3216-reconcile";
        let channel_id: u64 = 999_999_999_999_999_999;
        let phantom = "/home/u/.adk/release/worktrees/claude-reconcile-PHANTOM";
        let live = "/home/u/.adk/release/worktrees/claude-reconcile-LIVE";

        let scoped_key = build_namespaced_session_key(
            token_hash,
            &provider,
            &provider.build_tmux_session_name("scoped-reconcile-chan"),
        );
        seed_session(&pool, &scoped_key, Some(&channel_id.to_string()), phantom).await;
        use crate::domain::ids::ChannelId;
        let selector = uuid::Uuid::new_v4().to_string();
        sqlx::query("UPDATE sessions SET claude_session_id = $1 WHERE session_key = $2")
            .bind(&selector)
            .bind(&scoped_key)
            .execute(&pool)
            .await
            .unwrap();
        let shared =
            crate::services::chat::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let persist = |channel| {
            super::restore_cwd::persist_session_cwd_to_db(
                &shared,
                &provider,
                &scoped_key,
                ChannelId::new(channel),
                live,
                None,
            )
        };
        assert!(!persist(channel_id - 1).await);
        assert!(persist(channel_id).await);
        assert_eq!(
            super::restore_cwd::prior_selector_cwd(
                &shared,
                ChannelId::new(channel_id),
                &provider,
                &scoped_key,
                &selector
            )
            .await
            .as_deref(),
            Some(phantom),
        );
        assert_eq!(
            super::restore_cwd::prior_selector_cwd(
                &shared,
                ChannelId::new(channel_id),
                &provider,
                &scoped_key,
                "different-selector"
            )
            .await,
            None,
        );

        pool.close().await;
        pg_db.drop().await;
    }
}

#[cfg(test)]
#[path = "runtime/engine_session_value_tests"]
mod engine_session_value_tests {
    use super::*;
    use crate::services::cluster::attachment_transfer::{
        AttachmentMessageIdentity,
        uploads::{BundleRef, Upload},
    };

    fn session_value() -> DiscordSession {
        DiscordSession {
            session_id: Some("session-a".into()),
            memento_context_loaded: true,
            selector_generation: 0,
            memento_reflected: true,
            current_path: Some("worktree".into()),
            history: vec![HistoryItem {
                item_type: HistoryType::User,
                content: "history".into(),
            }],
            pending_uploads: vec![
                Upload::Local("local-upload".into()),
                Upload::Bundle(BundleRef {
                    bundle_id: uuid::Uuid::from_u128(8192),
                    identity: AttachmentMessageIdentity {
                        provider: "claude".into(),
                        channel_id: "8192".into(),
                        user_msg_id: "42".into(),
                    },
                    source_count: 1,
                }),
            ],
            cleared: true,
            channel_id: Some(8192),
            channel_name: Some("channel".into()),
            category_name: Some("category".into()),
            last_active: tokio::time::Instant::now(),
            worktree: Some(WorktreeInfo {
                original_path: "original".into(),
                worktree_path: "worktree".into(),
                branch_name: "branch".into(),
            }),
            born_generation: 81,
        }
    }

    #[test]
    fn restore_and_clear_preserve_pending_uploads_and_session_metadata() {
        let mut session = session_value();
        let uploads = session.pending_uploads.clone();
        let storage = session.pending_uploads.as_ptr();
        session.restore_provider_session(Some("session-a".into()));
        assert!(session.memento_context_loaded);
        assert!(!session.memento_reflected);
        session.restore_provider_session(Some("session-b".into()));
        assert!(!session.memento_context_loaded);
        session.note_memento_context_loaded();
        session.clear_provider_session();
        assert!(session.session_id.is_none());
        assert!(!session.memento_context_loaded);
        assert!(!session.memento_reflected);
        assert_eq!(session.pending_uploads, uploads);
        assert_eq!(session.pending_uploads.as_ptr(), storage);
        session.restore_provider_session(None);
        assert!(session.session_id.is_none());
        assert!(!session.memento_context_loaded);
        assert_eq!(session.pending_uploads, uploads);
        assert_eq!(session.current_path.as_deref(), Some("worktree"));
        assert_eq!(session.history[0].content, "history");
        assert_eq!(session.worktree.as_ref().unwrap().branch_name, "branch");
        assert_eq!(session.born_generation, 81);
        assert!(session.cleared);
    }

    #[test]
    fn clone_preserves_all_session_values_and_both_upload_formats() {
        let session = session_value();
        let cloned = session.clone();
        let canonical: &crate::services::chat::status::state::session::EngineSession = &cloned;
        assert_eq!(canonical.session_id, session.session_id);
        assert_eq!(
            canonical.memento_context_loaded,
            session.memento_context_loaded
        );
        assert_eq!(canonical.memento_reflected, session.memento_reflected);
        assert_eq!(canonical.current_path, session.current_path);
        assert_eq!(canonical.history[0].item_type, session.history[0].item_type);
        assert_eq!(canonical.history[0].content, session.history[0].content);
        assert_eq!(canonical.pending_uploads, session.pending_uploads);
        assert_eq!(canonical.cleared, session.cleared);
        assert_eq!(canonical.channel_id, session.channel_id);
        assert_eq!(canonical.channel_name, session.channel_name);
        assert_eq!(canonical.category_name, session.category_name);
        assert_eq!(canonical.last_active, session.last_active);
        let worktree = canonical.worktree.as_ref().unwrap();
        let original = session.worktree.as_ref().unwrap();
        assert_eq!(worktree.original_path, original.original_path);
        assert_eq!(worktree.worktree_path, original.worktree_path);
        assert_eq!(worktree.branch_name, original.branch_name);
        assert_eq!(canonical.born_generation, session.born_generation);
    }
}
