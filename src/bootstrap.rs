use anyhow::{Context, Result};

pub(crate) struct BootstrapState {
    pub(crate) config: crate::config::Config,
}

pub(crate) fn initialize() -> Result<BootstrapState> {
    crate::logging::init_tracing()?;

    let runtime_root = crate::config::runtime_root();
    if let Some(root) = runtime_root.as_ref() {
        crate::runtime_layout::ensure_runtime_layout(root)
            .map_err(|error| anyhow::anyhow!("Failed to prepare runtime layout: {error}"))?;
    }

    let loaded = if let Some(root) = runtime_root.as_ref() {
        crate::services::discord_config_audit::load_runtime_config(root)
            .map_err(|error| anyhow::anyhow!("Failed to load config after layout prep: {error}"))?
    } else {
        let config = crate::config::load().context("Failed to load config")?;
        crate::services::discord_config_audit::LoadedRuntimeConfig {
            config,
            path: crate::config::resolved_config_path(),
            existed: true,
        }
    };

    let config = if let Some(root) = runtime_root.as_ref() {
        crate::services::discord_config_audit::audit_and_reconcile_config_only(
            root,
            loaded.config,
            loaded.path,
            loaded.existed,
            false,
        )
        .config
    } else {
        loaded.config
    };

    let retention = &config.prompt_manifest_retention;
    let cap = |visibility| {
        retention
            .enabled
            .then(|| retention.cap_for(visibility))
            .flatten()
    };
    use crate::config::PromptManifestVisibilityKind::{AdkProvided, UserDerived};
    crate::db::prompt_manifests::install_retention_config(cap(AdkProvided), cap(UserDerived));
    crate::services::provider_hosting::install_provider_hosting_config(&config);

    Ok(BootstrapState { config })
}

pub(crate) fn install_boot_snapshots(
    config: &crate::config::Config,
    selection: crate::config::session_hosts::migration::HostsBootSelection,
) -> Result<()> {
    crate::config::validate_config(config)?;
    crate::services::tui_o::channel_policy::install(config)?;
    crate::services::provider_hosting::install_provider_hosting_config(config);
    crate::config::session_hosts::install_selected(selection)?;
    crate::services::agy_acp::install(config);
    #[cfg(unix)]
    if config.agy_acp.enabled
        && crate::services::tui_o::channel_policy::boot().is_some_and(|boot| boot.agy_home())
    {
        use crate::domain::provider::ProviderKind;
        use crate::services::channel_roles::config_projection::binding_provider;
        use crate::services::turn_host::recorded_seat;

        let mut missing = std::collections::BTreeSet::new();
        for agent in &config.agents {
            for (key, binding) in agent.channels.iter() {
                if binding_provider(agent, key, binding) == Some(ProviderKind::Antigravity)
                    && let Some(channel) = binding.target()
                    && channel
                        .parse()
                        .ok()
                        .and_then(|id| recorded_seat(id, id))
                        .is_none()
                {
                    missing.insert(channel);
                }
            }
        }
        if !missing.is_empty() {
            tracing::warn!(channels = ?missing, "agy_acp.enabled: no local recording endpoint on ACP home");
        }
    }
    crate::config_live_reload::install(config.clone());
    Ok(())
}

async fn prepare_remote_mailbox(
    config: &crate::config::Config,
    pool: Option<&sqlx::PgPool>,
) -> Result<bool> {
    let Some(pool) = pool else {
        anyhow::ensure!(
            config.remote_agents.is_empty(),
            "remote_agents requires PostgreSQL"
        );
        return Ok(false);
    };
    for binding in &config.remote_agents.bindings {
        let channel = binding.channel_id;
        let id = channel.to_string();
        let local = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE channel_id=$1 OR thread_channel_id=$1)
                 OR EXISTS (SELECT 1 FROM intake_outbox WHERE channel_id=$1 AND status IN ('pending','claimed','accepted','spawned'))
                 OR EXISTS (SELECT 1 FROM intake_session_owners WHERE raw_channel_id=$1 AND status='active')",
        )
        .bind(&id)
        .fetch_one(pool)
        .await?;
        let queued =
            tokio::task::spawn_blocking(move || remote_channel_queue_files(channel)).await??;
        anyhow::ensure!(
            !local && !queued,
            "remote_agents v1 requires a new channel without local input custody"
        );
    }
    Ok(!config.remote_agents.is_empty()
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM remote_agent_requests WHERE request_text IS NOT NULL)",
        )
        .fetch_one(pool)
        .await?)
}

fn remote_channel_queue_files(channel: u64) -> Result<bool> {
    use std::fs;
    use std::io::ErrorKind;

    let root = crate::services::discord::runtime_store::discord_pending_queue_root()
        .ok_or_else(|| anyhow::anyhow!("remote_agents requires a runtime root"))?;
    let providers = match fs::read_dir(root) {
        Ok(providers) => providers,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let files = [format!("{channel}.json"), format!("{channel}.dispatch")];
    for provider in providers {
        let provider = provider?;
        if !provider.file_type()?.is_dir() {
            continue;
        }
        for bot in fs::read_dir(provider.path())? {
            let bot = bot?;
            if !bot.file_type()?.is_dir() {
                continue;
            }
            for filename in &files {
                match fs::symlink_metadata(bot.path().join(filename)) {
                    Ok(_) => return Ok(true),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    Ok(false)
}

pub(crate) async fn prepare_session_hosts_boot(
    candidate: crate::config::session_hosts::BootSessionHosts,
    pool: Option<&sqlx::PgPool>,
) -> crate::config::session_hosts::migration::HostsBootSelection {
    use crate::config::session_hosts::{approval_store::FileApprovalStore, migration};
    migration::select_for_boot(
        candidate,
        &FileApprovalStore::runtime(crate::services::discord::runtime_store::atomic_write),
        &crate::services::settings::startup::PgRows(pool),
    )
    .await
}

pub(crate) async fn prepare_and_install_boot_snapshots(
    config: &crate::config::Config,
    pool: Option<&sqlx::PgPool>,
) -> Result<()> {
    crate::config::validate_config(config)?;
    crate::config::retired_providers::warn_retired_provider_refs(config);
    let candidate = crate::config::session_hosts::BootSessionHosts::from_config(config)?;
    let selection = prepare_session_hosts_boot(candidate, pool).await;
    let mailbox_work = prepare_remote_mailbox(config, pool).await?;
    install_boot_snapshots(config, selection)?;
    if let Some(pool) = pool {
        #[cfg(windows)]
        use crate::services::discord::runtime_store::channel_prefs::restore_direct_choices as restore_choices;
        #[cfg(unix)]
        use crate::services::session_host::terminal_switch::restore_choices;
        #[cfg(unix)]
        crate::services::discord::external_adopt::binding::retire_released(pool).await?;
        if let Err(error) = restore_choices(pool).await {
            tracing::warn!(%error, "saved channel choices were not restored");
        }
        crate::services::turn_summary_line::quota::restore_profile_quotas_on_startup(pool).await;
    }
    for sync in [
        crate::services::mcp_config::sync_codex_mcp_servers,
        crate::services::mcp_config::sync_claude_mcp_servers,
        crate::services::mcp_config::sync_antigravity_mcp_servers,
    ] {
        if let Err(error) = sync(config) {
            tracing::warn!(%error, "  [mcp] Failed to sync MCP servers");
        }
    }
    adk_runtime::services::remote_agent_mailbox::install(config, mailbox_work, pool.is_some());
    crate::cli::dcserver::decision_boot::initialize_staged()
        .await
        .map_err(anyhow::Error::msg)
}

pub(crate) async fn prepare_dcserver_boot(
    config: &crate::config::Config,
    pool: &sqlx::PgPool,
) -> Option<crate::config_live_reload::ConfigHotReloadGuard> {
    if let Err(error) = prepare_and_install_boot_snapshots(config, Some(pool)).await {
        eprintln!("  ✖ Failed to install boot snapshots: {error:#}");
        std::process::exit(1);
    }
    crate::cli::dcserver::startup::spawn_skill_manifest_audit(config, pool);
    crate::config_live_reload::start(
        crate::config::resolved_config_path(),
        config.config_hot_reload,
        crate::services::tui_o::channel_policy::writer_boot,
    )
}

#[cfg(all(test, unix))]
#[path = "config/session_hosts/boot_pg_tests.rs"]
mod tests;
