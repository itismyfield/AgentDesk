//! Routine metadata and session identity helpers for headless turns.
use super::*;
use crate::db::dispatched_session_canonical_identity::resolve_session_key_pg;
use crate::services::discord::adk_session::legacy_session_key_from_namespaced;

pub(super) fn valid_routine_metadata(
    metadata: Option<&serde_json::Value>,
) -> Option<&serde_json::Value> {
    let metadata = metadata?;
    metadata
        .get("routine_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    Some(metadata)
}

pub(super) fn mark_agy_routine(
    context: &mut crate::services::provider_cli::ProviderExecutionContext,
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) {
    if context.provider == ProviderKind::Antigravity.as_str()
        && source == Some("routine")
        && valid_routine_metadata(metadata).is_some()
    {
        context.execution_mode =
            Some(super::super::provider_isolation::ROUTINE_EXECUTION_MODE.into());
    }
}

pub(super) fn routine_metadata_agent_id(metadata: Option<&serde_json::Value>) -> Option<&str> {
    valid_routine_metadata(metadata)?
        .get("agent_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
/// #4658: the isolated session-key basis for a scheduled-snapshot turn. When
/// present, the turn (a) derives its ADK session key from this label instead of
/// the channel name and (b) severs provider/transcript continuity so the frozen
/// snapshot is the only conversation context. Absent for every other caller.
pub(super) fn scheduled_snapshot_session_label(
    metadata: Option<&serde_json::Value>,
) -> Option<String> {
    metadata?
        .get("scheduled_snapshot_session_label")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}
/// Select the session-key basis for isolated headless turns. Fresh routine
/// turns already receive a synthetic per-routine tmux label; using that same
/// label for the persisted session key prevents an old agent-channel row from
/// owning the new routine's heartbeat and model metadata.
pub(super) fn session_key_basis_override<'a>(
    scheduled_snapshot_label: Option<&'a str>,
    metadata: Option<&serde_json::Value>,
    tmux_session_label: Option<&'a str>,
) -> Option<&'a str> {
    scheduled_snapshot_label.or_else(|| {
        fresh_routine_turn(metadata)
            .then_some(tmux_session_label)
            .flatten()
    })
}
/// Whether an explicit routine turn must sever provider and transcript continuity.
/// Only `persistent` routines retain continuity; absent strategy preserves the
/// legacy routine default of `fresh`. Non-routine metadata must never reset a
/// provider session.
pub(super) fn fresh_routine_turn(metadata: Option<&serde_json::Value>) -> bool {
    let Some(metadata) = valid_routine_metadata(metadata) else {
        return false;
    };
    metadata
        .get("execution_strategy")
        .and_then(|value| value.as_str())
        != Some("persistent")
}
/// The session-key basis a headless turn's host judgement uses: the snapshot label, else a fresh
/// routine's tmux label.
pub(super) fn headless_session_basis(
    metadata: Option<&serde_json::Value>,
    tmux_session_label: Option<&str>,
) -> Option<String> {
    let snapshot = scheduled_snapshot_session_label(metadata);
    session_key_basis_override(snapshot.as_deref(), metadata, tmux_session_label).map(str::to_owned)
}
/// The model a routine pinned for its run; it outranks the channel model setting.
fn routine_model(metadata: Option<&serde_json::Value>) -> Option<String> {
    valid_routine_metadata(metadata)?
        .get("model")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub(super) async fn models_for_turn(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    provider: &ProviderKind,
    metadata: Option<&serde_json::Value>,
    session_key: Option<&str>,
    native_session: Option<&str>,
) -> (Option<String>, Option<String>) {
    let persistent = valid_routine_metadata(metadata).is_some() && !fresh_routine_turn(metadata);
    if let Some(session) = native_session.filter(|_| persistent) {
        // Claude keeps its own resumed model. Other resumes reuse a recorded model
        // from the matching conversation when available.
        let model = if *provider == ProviderKind::Claude {
            None
        } else {
            resumed_model(shared, provider, session_key, session)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(provider = provider.as_str(), %error, "could not read resumed session model");
                    None
                })
        };
        return (model, None);
    }

    let requested = match routine_model(metadata) {
        Some(model) => Some(model),
        None => {
            // Routine model inheritance starts at the agent's parent channel.
            let model_channel = metadata_parent_channel_id(metadata).unwrap_or(channel);
            super::super::super::super::commands::resolve_model_for_turn(
                shared,
                model_channel,
                provider,
            )
            .await
        }
    };
    // A new default-model conversation can occupy the previous conversation's row.
    let published = requested
        .clone()
        .or_else(|| persistent.then(|| "default".to_string()));
    (requested, published)
}

async fn resumed_model(
    shared: &SharedData,
    provider: &ProviderKind,
    session_key: Option<&str>,
    native_session: &str,
) -> Result<Option<String>, String> {
    let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), session_key) else {
        return Ok(None);
    };
    let legacy = legacy_session_key_from_namespaced(key);
    for key in std::iter::once(key).chain(legacy.as_deref()) {
        let Some(resolved) = resolve_session_key_pg(pool, key)
            .await
            .map_err(|error| format!("{error:?}"))?
        else {
            continue;
        };
        let model = sqlx::query_scalar::<_, Option<String>>(
            "SELECT model FROM sessions WHERE session_key=$1 AND provider=$2
             AND $3 IN (claude_session_id, raw_provider_session_id)",
        )
        .bind(resolved)
        .bind(provider.as_str())
        .bind(native_session)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
        if let Some(model) = model {
            return Ok(model.filter(|value| {
                !value.trim().is_empty() && !value.eq_ignore_ascii_case("default")
            }));
        }
    }
    Ok(None)
}

/// Process mode is explicit and only honored on fresh routine metadata.
pub(super) fn routine_process_turn(metadata: Option<&serde_json::Value>) -> bool {
    fresh_routine_turn(metadata)
        && valid_routine_metadata(metadata)
            .and_then(|value| value.get("execution_mode"))
            .and_then(serde_json::Value::as_str)
            == Some("process")
}

pub(super) fn explicit_thread_process(metadata: Option<&serde_json::Value>) -> bool {
    routine_process_turn(metadata)
        && valid_routine_metadata(metadata)
            .and_then(|value| value.get("routine_run_mode"))
            .and_then(serde_json::Value::as_str)
            == Some("thread")
}

pub(super) fn routine_tmux_session_name(
    provider: &ProviderKind,
    metadata: Option<&serde_json::Value>,
    label: Option<&str>,
    channel_name: Option<&str>,
) -> Option<String> {
    (provider.uses_managed_tmux_backend() && !routine_process_turn(metadata))
        .then(|| {
            label
                .or(channel_name)
                .map(|name| provider.build_tmux_session_name(name))
        })
        .flatten()
}

pub(super) fn routine_metadata_role_binding(
    metadata: Option<&serde_json::Value>,
    provider: &ProviderKind,
    channel_binding: Option<&settings::RoleBinding>,
) -> Option<settings::RoleBinding> {
    let metadata = valid_routine_metadata(metadata)?;
    let agent_id = routine_metadata_agent_id(Some(metadata))?;
    // The thread (or inherited parent) binding of the same agent carries its prompt_file;
    // agents whose role prompt lives only there have no IDENTITY.md to fall back to.
    let prompt_file = channel_binding
        .filter(|binding| binding.role_id == agent_id && !binding.prompt_file.is_empty())
        .map(|binding| binding.prompt_file.clone())
        .or_else(|| {
            crate::services::channel_roles::config_projection::default_prompt_path(agent_id)
        })
        .unwrap_or_default();

    Some(settings::RoleBinding {
        role_id: agent_id.to_string(),
        prompt_file,
        provider: Some(provider.clone()),
        model: None,
        reasoning_effort: None,
        peer_agents_enabled: true,
        memory: settings::memory_settings_for_role(agent_id),
    })
}

pub(super) async fn persist_boundary_before_provider_clear<B, BFut, C, CFut, E>(
    persist_boundary: bool,
    clear_provider: bool,
    boundary: B,
    clear: C,
) -> Result<(), E>
where
    B: FnOnce() -> BFut,
    BFut: std::future::Future<Output = Result<(), E>>,
    C: FnOnce() -> CFut,
    CFut: std::future::Future<Output = ()>,
{
    if persist_boundary {
        boundary().await?;
    }
    if clear_provider {
        clear().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind(root: &std::path::Path, parent: ChannelId, thread: Option<ChannelId>) {
        let mut channels = serde_json::json!({
            "claude": {"id": parent.to_string(), "prompt_file": root.join("family-agent.prompt.md")},
        });
        if let Some(thread) = thread {
            channels["codex"] = serde_json::json!({
                "id": thread.to_string(), "prompt_file": root.join("thread.prompt.md"),
            });
        }
        crate::services::discord::agentdesk_config::write_bindings_for_test(
            root,
            serde_json::json!([{"id": "personal-obiseo", "name": "Obiseo", "provider": "claude",
                "channels": channels}]),
        );
    }

    fn routine_prompt(thread: ChannelId, parent: &(ChannelId, Option<String>)) -> String {
        let metadata = serde_json::json!({"routine_id": "r1", "agent_id": "personal-obiseo"});
        let resolved = resolve_thread_role_binding(thread, Some("routine"), Some(parent));
        let binding = routine_metadata_role_binding(
            Some(&metadata),
            &ProviderKind::Claude,
            resolved.role_binding.as_ref(),
        )
        .expect("routine binding");
        assert_eq!(binding.role_id, "personal-obiseo");
        binding.prompt_file
    }

    #[test]
    fn routine_thread_uses_parent_prompt_file_and_thread_binding_wins() {
        let root = tempfile::tempdir().unwrap();
        let _env = crate::config::set_agentdesk_root_for_test(root.path());
        let thread = ChannelId::new(43_892_701);
        let parent = (
            ChannelId::new(43_892_702),
            Some("personal-obiseo".to_string()),
        );

        bind(root.path(), parent.0, None);
        let inherited = routine_prompt(thread, &parent);
        assert_eq!(
            inherited,
            root.path()
                .join("family-agent.prompt.md")
                .display()
                .to_string()
        );

        bind(root.path(), parent.0, Some(thread));
        let explicit = routine_prompt(thread, &parent);
        assert_eq!(
            explicit,
            root.path().join("thread.prompt.md").display().to_string()
        );
    }
}
