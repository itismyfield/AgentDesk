use super::*;
use crate::services::chat::session_runtime::{
    ReusableFolder, reconstruct_managed_worktree_metadata, resolve_reusable_folder,
    restore_cwd::persist_session_cwd_to_db,
};

pub fn execution_context(
    provider: &ProviderKind,
    role: Option<&settings::RoleBinding>,
    channel_id: u64,
    session_key: Option<String>,
    tmux_session: Option<String>,
    channel_name: Option<String>,
) -> crate::services::provider_cli::ProviderExecutionContext {
    crate::services::provider_cli::ProviderExecutionContext {
        provider: provider.as_str().to_string(),
        agent_id: role.map(|binding| binding.role_id.clone()),
        channel_id: Some(channel_id.to_string()),
        project_account: None,
        project_model_specified: false,
        session_key,
        tmux_session,
        channel_name,
        execution_mode: Some("discord_turn".to_string()),
    }
}

pub fn metadata_parent_channel_id(
    metadata: Option<&serde_json::Value>,
) -> Option<crate::domain::ids::ChannelId> {
    metadata
        .and_then(|value| value.get("parent_channel_id"))
        .and_then(|value| value.as_str())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|id| *id > 0)
        .map(crate::domain::ids::ChannelId::new)
}
#[derive(Debug, Clone)]
pub struct ResolvedThreadRoleBinding {
    pub role_binding: Option<settings::RoleBinding>,
    inherited_parent: Option<ChannelId>,
}
impl ResolvedThreadRoleBinding {
    pub fn memory_channel_id(&self, channel_id: ChannelId) -> ChannelId {
        self.inherited_parent.unwrap_or(channel_id)
    }
}
fn inheritable_thread_parent(
    thread_parent: Option<&(ChannelId, Option<String>)>,
) -> Option<&(ChannelId, Option<String>)> {
    thread_parent.filter(|(parent_id, parent_name)| {
        super::super::super::agentdesk_config::thread_inheritance_enabled(
            *parent_id,
            parent_name.as_deref(),
        )
    })
}
pub fn resolve_thread_role_binding(
    channel_id: ChannelId,
    channel_name: Option<&str>,
    thread_parent: Option<&(ChannelId, Option<String>)>,
) -> ResolvedThreadRoleBinding {
    let settings = settings::SettingsChannel::under(channel_id, channel_name, thread_parent);
    let role_binding = settings::resolve_role_binding(&settings);
    ResolvedThreadRoleBinding {
        inherited_parent: settings
            .inherited_parent()
            .filter(|_| role_binding.is_some()),
        role_binding,
    }
}
pub fn resolve_thread_workspace(
    channel_id: ChannelId,
    channel_name: Option<&str>,
    thread_parent: Option<&(ChannelId, Option<String>)>,
) -> Option<String> {
    settings::resolve_workspace(channel_id, channel_name).or_else(|| {
        inheritable_thread_parent(thread_parent).and_then(|(parent_id, parent_name)| {
            settings::resolve_workspace(*parent_id, parent_name.as_deref())
        })
    })
}
pub fn metadata_delivery_bot(metadata: Option<&serde_json::Value>) -> Option<String> {
    metadata
        .and_then(|value| value.get("delivery_bot"))
        .and_then(|value| value.as_str())
        .and_then(normalize_delivery_bot_name)
}

pub fn prelaunch_runtime_kind(
    provider: &ProviderKind,
    channel: u64,
    logical: Option<&str>,
) -> Option<RuntimeHandoffKind> {
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy_for};
    use crate::services::turn_host::ExecutionMode;
    (ExecutionMode::for_request(provider, channel, logical) == ExecutionMode::Interactive
        && matches!(
            parent_policy_for(channel, provider.as_str()),
            PolicyHost::Hosted { .. }
        ))
    .then(|| crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str()))
    .flatten()
}

#[cfg(unix)]
pub async fn restore_live_tui_provider_session_from_binding(
    shared: &Arc<SharedData>,
    channel_id: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    tmux_session_name: Option<&str>,
    adk_session_key: Option<&str>,
    generation: Option<u64>,
) -> Option<(String, bool)> {
    let (path, id) = super::live_tui_binding::verified_session(
        provider,
        channel_id.get(),
        tmux_session_name,
        shared
            .pg_pool
            .as_ref()
            .zip(adk_session_key)
            .map(|(pool, key)| (pool, key, shared.token_hash.as_str())),
    )
    .await?;
    let memento_context_loaded = {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            if generation.is_some_and(|g| g != session.selector_generation) {
                return None;
            }
            session.restore_provider_session(Some(id.clone()));
            session.memento_context_loaded
        } else {
            false
        }
    };
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] ↻ Recovered provider session_id from live TUI runtime binding for channel {}: tmux={} transcript={}",
        channel_id.get(),
        tmux_session_name.unwrap_or("(none)"),
        path.display()
    );
    Some((id, memento_context_loaded))
}

#[cfg(not(unix))]
pub async fn restore_live_tui_provider_session_from_binding(
    _shared: &Arc<SharedData>,
    _channel_id: crate::domain::ids::ChannelId,
    _provider: &ProviderKind,
    _tmux_session_name: Option<&str>,
    _adk_session_key: Option<&str>,
    _generation: Option<u64>,
) -> Option<(String, bool)> {
    None
}

pub(super) fn has_delivery_options(metadata: Option<&serde_json::Value>) -> bool {
    metadata_silent_flag(metadata) || metadata_delivery_bot(metadata).is_some()
}

pub(in crate::services::chat) fn can_steer(
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> bool {
    use crate::domain::agent_handoff::{InterruptPolicy, is_routine_input};
    !has_delivery_options(metadata)
        && !InterruptPolicy::waits_for_turn(metadata)
        && !is_routine_input(source, metadata)
}

pub fn metadata_silent_flag(metadata: Option<&serde_json::Value>) -> bool {
    metadata
        .and_then(|value| value.get("silent"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

pub fn normalize_delivery_bot_name(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 64
        || !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return None;
    }
    Some(value.to_string())
}

pub fn resolve_headless_workspace(
    channel_id: crate::domain::ids::ChannelId,
    channel_name_hint: Option<&str>,
    thread_parent: Option<&(ChannelId, Option<String>)>,
    metadata: Option<&serde_json::Value>,
) -> Option<String> {
    resolve_thread_workspace(channel_id, channel_name_hint, thread_parent).or_else(|| {
        thread_parent.is_none().then(|| {
            metadata_parent_channel_id(metadata)
                .and_then(|parent_id| settings::resolve_workspace(parent_id, None))
        })?
    })
}
mod feature_settings;
pub use feature_settings::{feature_key, native_fast_mode_override_for_turn};

pub fn should_force_provider_worktree_isolation(
    non_main_provider_channel: bool,
    isolate_override: Option<bool>,
) -> bool {
    isolate_override.unwrap_or(non_main_provider_channel)
}

pub fn requires_provider_worktree_isolation(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> bool {
    super::super::super::agentdesk_config::resolve_worktree_isolation_policy(
        channel_id,
        channel_name,
    )
    .as_ref()
    .is_some_and(|policy| {
        should_force_provider_worktree_isolation(
            policy.non_main_provider_channel,
            policy.isolate_override,
        )
    })
}

#[derive(Debug, Default)]
pub struct ProviderWorktreeIsolationOutcome {
    pub applied: bool,
    stale_session_id: Option<String>,
}

pub async fn ensure_provider_worktree_isolation(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    current_path: &mut String,
    provider: &ProviderKind,
    channel_name: Option<&str>,
) -> ProviderWorktreeIsolationOutcome {
    let Some(policy) = super::super::super::agentdesk_config::resolve_worktree_isolation_policy(
        channel_id,
        channel_name,
    ) else {
        return ProviderWorktreeIsolationOutcome::default();
    };
    if !should_force_provider_worktree_isolation(
        policy.non_main_provider_channel,
        policy.isolate_override,
    ) {
        return ProviderWorktreeIsolationOutcome::default();
    }

    let path = std::path::Path::new(current_path);
    if !path.is_dir() {
        return ProviderWorktreeIsolationOutcome::default();
    }
    let canonical = path
        .canonicalize()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| current_path.clone());

    let (session_channel_name, conflict) = {
        let mut data = shared.core.lock().await;
        let conflict = detect_worktree_conflict(&data.sessions, &canonical, channel_id);
        let name = if let Some(session) = data.sessions.get_mut(&channel_id) {
            if conflict.is_none() && session.worktree.is_none() {
                let name = session.channel_name.as_deref().or(channel_name);
                let parent = settings::resolve_workspace(channel_id, name);
                reconstruct_managed_worktree_metadata(session, &canonical, parent.as_deref());
            }
            if session.worktree.is_some() {
                return ProviderWorktreeIsolationOutcome::default();
            }
            session.channel_name.clone()
        } else {
            None
        };
        (name, conflict)
    };

    let worktree_channel_name = session_channel_name
        .as_deref()
        .or(channel_name)
        .unwrap_or("unknown");
    let reusable = resolve_reusable_folder(
        (shared.pg_pool.as_ref(), &shared.token_hash, provider),
        (worktree_channel_name, channel_id.get(), channel_id.get()),
        (&canonical, false),
        None,
        crate::utils::bridge_deadline::current(),
    )
    .await;
    let reusable = match reusable {
        Some(ReusableFolder::Workspace(_)) => return ProviderWorktreeIsolationOutcome::default(),
        Some(ReusableFolder::Worktree(worktree, true)) => Some(worktree),
        Some(ReusableFolder::Worktree(worktree, false)) if conflict.is_none() => {
            let sessions = &shared.core.lock().await.sessions;
            detect_worktree_conflict(sessions, &worktree.worktree_path, channel_id)
                .is_none()
                .then_some(worktree)
        }
        _ => None,
    };
    if let Some(worktree) = reusable {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id)
            && session.worktree.is_none()
            && session.current_path.as_deref() == Some(current_path.as_str())
        {
            current_path.clone_from(&worktree.worktree_path);
            session.current_path = Some(current_path.clone());
            session.worktree = Some(worktree);
        }
        return ProviderWorktreeIsolationOutcome::default();
    }
    let Ok((worktree_path, branch_name)) =
        create_git_worktree(&canonical, worktree_channel_name, provider.as_str())
    else {
        return ProviderWorktreeIsolationOutcome::default();
    };

    let mut stale_session_id = None;
    {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            stale_session_id = session.session_id.clone();
            session.clear_provider_session();
            session.current_path = Some(worktree_path.clone());
            session.worktree = Some(WorktreeInfo {
                original_path: canonical.clone(),
                worktree_path: worktree_path.clone(),
                branch_name: branch_name.clone(),
            });
        }
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    if let Some(conflict) = conflict {
        tracing::info!(
            "  [{ts}] 🌿 Provider-channel worktree isolation (also conflicted with {conflict}): {} → {}",
            canonical,
            worktree_path
        );
    } else {
        tracing::info!(
            "  [{ts}] 🌿 Provider-channel worktree isolation: {} → {}",
            canonical,
            worktree_path
        );
    }
    if let Some(key) = build_adk_session_key(shared, channel_id, provider, None).await {
        persist_session_cwd_to_db(
            shared,
            provider,
            &key,
            channel_id,
            &worktree_path,
            crate::utils::bridge_deadline::current(),
        )
        .await;
    }
    *current_path = worktree_path;
    ProviderWorktreeIsolationOutcome {
        applied: true,
        stale_session_id,
    }
}

pub async fn reset_provider_session_after_worktree_isolation(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
    outcome: ProviderWorktreeIsolationOutcome,
    session_id: &mut Option<String>,
    memento_context_loaded: &mut bool,
    session_strategy_reason: &mut &'static str,
) {
    if !outcome.applied {
        return;
    }
    if let Some(key) = build_adk_session_key(shared, channel_id, provider, None).await {
        super::super::super::adk_session::clear_provider_session_id(&key, shared.api_port).await;
    }
    if let Some(stale_session_id) = outcome.stale_session_id.as_deref() {
        let _ = super::super::super::local_api::clear_stale_session_id(stale_session_id).await;
    }
    *session_id = None;
    *memento_context_loaded = false;
    *session_strategy_reason = "provider_channel_worktree_isolated";
}

#[cfg(test)]
pub(in crate::services::chat) mod thread_role_inheritance_tests {
    use super::*;

    pub(in crate::services::chat) fn thread_inheritance_for_tests(
        child: ChannelId,
        child_name: Option<&str>,
        parent: &(ChannelId, Option<String>),
    ) -> (bool, Option<String>, ChannelId) {
        let role = resolve_thread_role_binding(child, child_name, Some(parent));
        (
            role.role_binding.is_some(),
            resolve_thread_workspace(child, child_name, Some(parent)),
            role.memory_channel_id(child),
        )
    }

    fn bind_parent(
        root: &std::path::Path,
        id: ChannelId,
        prompt: &std::path::Path,
        workspace: &std::path::Path,
        thread_inherit: Option<bool>,
    ) {
        let mut channel = serde_json::json!({
            "id": id.to_string(), "prompt_file": prompt, "workspace": workspace,
        });
        if let Some(enabled) = thread_inherit {
            channel["thread_inherit"] = serde_json::Value::Bool(enabled);
        }
        crate::services::chat::agentdesk_config::write_bindings_for_test(
            root,
            serde_json::json!([{"id": "parent-role", "name": "Parent", "provider": "claude",
                "channels": {"claude": channel}}]),
        );
    }
    #[test]
    fn explicit_thread_binding_precedes_its_explicit_parent() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let parent = (ChannelId::new(43_170_201), Some("parent".into()));
        let child = ChannelId::new(43_170_202);
        let agent = |id: &str, channel: ChannelId| {
            serde_json::json!({
                "id": id, "name": id, "provider": "claude",
                "channels": {"claude": {"id": channel.to_string(), "thread_inherit": true,
                    "prompt_file": root.path().join(format!("{id}.md")), "workspace": root.path().join(id)}}
            })
        };
        let agents =
            serde_json::json!([agent("parent-role", parent.0), agent("child-role", child)]);
        let mut config = crate::config::Config::default();
        config.agents = serde_json::from_value(agents).unwrap();
        crate::config_live_reload::install(config);

        let inherited =
            resolve_thread_role_binding(ChannelId::new(43_170_203), None, Some(&parent));
        assert_eq!(inherited.role_binding.unwrap().role_id, "parent-role");
        let direct = resolve_thread_role_binding(child, None, Some(&parent));
        assert_eq!(direct.memory_channel_id(child), child);
        let binding = direct.role_binding.unwrap();
        assert_eq!(binding.role_id, "child-role");
        assert_eq!(
            std::path::Path::new(&binding.prompt_file),
            root.path().join("child-role.md")
        );
        assert_eq!(
            resolve_thread_workspace(child, None, Some(&parent)).as_deref(),
            root.path().join("child-role").to_str()
        );
    }

    #[test]
    fn thread_inherits_parent_role_workspace_and_memory_scope_by_default() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let _config =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let memory_prompt = "prompts/proactive-memory-guidance.md";
        std::fs::create_dir_all(root.path().join("prompts")).unwrap();
        std::fs::copy(
            std::path::Path::new(crate::runtime_layout::REPO_ROOT).join(memory_prompt),
            root.path().join(memory_prompt),
        )
        .unwrap();
        let prompt = root.path().join("parent-role.md");
        let workspace = root.path().join("parent-memory-workspace");
        std::fs::write(&prompt, "PARENT ROLE PROMPT").unwrap();
        std::fs::create_dir(&workspace).unwrap();
        let child = ChannelId::new(43_170_101);
        let parent = (ChannelId::new(43_170_102), Some("parent".to_string()));
        bind_parent(root.path(), parent.0, &prompt, &workspace, None);
        let (config, _) = crate::config::config_path::load_runtime_config_file().unwrap();
        crate::config_live_reload::install(config);
        let resolved = resolve_thread_role_binding(child, Some("thread"), Some(&parent));
        let binding = resolved.role_binding.as_ref().expect("parent role");
        assert_eq!(binding.role_id, "parent-role");
        assert_eq!(
            resolve_thread_workspace(child, Some("thread"), Some(&parent)).as_deref(),
            workspace.to_str()
        );
        assert_eq!(resolved.memory_channel_id(child), parent.0);
        let memory = crate::domain::memory::ResolvedMemorySettings {
            backend: crate::domain::memory::MemoryBackendKind::Memento,
            ..Default::default()
        };
        let built = super::super::super::super::prompt::build_system_prompt_with_manifest(
            "discord",
            None,
            workspace.to_str().unwrap(),
            child,
            parent.0,
            "token",
            Some(binding),
            super::super::super::super::prompt::PromptProfiles::foreground(DispatchProfile::Full),
            None,
            None,
            Some(&memory),
            true,
            true,
            None,
            None,
        );
        assert!(built.system_prompt.contains("PARENT ROLE PROMPT"));
        assert!(
            built
                .system_prompt
                .contains("workspace=agentdesk-parent-memory-workspace")
        );
        let unbound_parent = (ChannelId::new(43_170_103), Some("unbound".to_string()));
        let unbound = resolve_thread_role_binding(child, Some("thread"), Some(&unbound_parent));
        assert!(unbound.role_binding.is_none());
        assert_eq!(unbound.memory_channel_id(child), child);
    }
}

#[cfg(all(test, unix))]
#[path = "provider_isolation_host_tests.rs"]
mod host_tests;
