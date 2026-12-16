use axum::{
    Json,
    extract::{Path, Query},
    http::StatusCode,
};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, OnceLock};

use crate::cluster_join::{PostgresTarget, RunnerJoin, tailnet_origin, valid_id};
use crate::config::{
    ClusterIntakeRoutingMode, ClusterNodeConfig, ClusterRole, Config, RuntimeProfile,
};
use crate::server::routes::AppState;
use crate::services::cluster::node_registry;
use crate::services::git::GitCommand;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{io::Write, time::Duration};

pub(crate) fn run_async<F>(future: F) -> Result<(), String>
where
    F: Future<Output = Result<(), String>>,
{
    let runtime = tokio::runtime::Runtime::new().map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(future)
}

impl RunnerJoin {
    pub(crate) fn prepare(&self) -> Result<Config, &'static str> {
        if !valid_id(&self.hub_id) || !valid_id(&self.runner_id) || self.hub_id == self.runner_id {
            return Err("runner requires a valid node ID distinct from the hub");
        }
        let hub = tailnet_origin(&self.hub_origin).ok_or("hub requires a Tailnet origin")?;
        let runner = tailnet_origin(&self.runner_origin)
            .filter(|url| url.starts_with("https://") && *url != hub)
            .ok_or("runner requires its own Tailnet HTTPS origin")?;
        let mut config = Config::default();
        config.database.enabled = true;
        config.database.host.clone_from(&self.postgres.host);
        config.database.port = self.postgres.port;
        config.database.dbname.clone_from(&self.postgres.database);
        config.cluster.enabled = true;
        config.cluster.instance_id = Some(self.runner_id.clone());
        config.cluster.api_base_url = Some(runner);
        config.cluster.role = ClusterRole::Runner;
        config.cluster.runtime_profile = RuntimeProfile::Runner;
        config.cluster.intake_routing.enabled = true;
        config.cluster.intake_routing.mode = ClusterIntakeRoutingMode::Enforce;
        config.cluster.nodes.insert(
            self.hub_id.clone(),
            ClusterNodeConfig {
                allow_insecure_http_forwarding: hub.starts_with("http://"),
                trusted_forward_origin: Some(hub),
                allow_private_forwarding: true,
                ..Default::default()
            },
        );
        Ok(config)
    }

    pub(crate) fn verify_registry(&self, nodes: &[Value]) -> Result<(), &'static str> {
        if !node_registry::online_hub(nodes).is_some_and(|hub| {
            hub["instance_id"].as_str() == Some(self.hub_id.as_str())
                && hub["api_base_url"]
                    .as_str()
                    .and_then(tailnet_origin)
                    .is_some_and(|origin| {
                        tailnet_origin(&self.hub_origin).as_ref() == Some(&origin)
                    })
        }) {
            return Err("the shared database does not confirm the requested online hub");
        }
        if nodes
            .iter()
            .any(|node| node["instance_id"].as_str() == Some(self.runner_id.as_str()))
        {
            return Err("the runner ID is already registered; choose a new ID");
        }
        Ok(())
    }
}

pub(super) fn prepare_runner(
    action: super::cluster_join::ClusterAction,
    token: Option<String>,
    path: Option<std::path::PathBuf>,
) -> Result<String, String> {
    let super::cluster_join::ClusterAction::Join {
        hub_id,
        hub_origin,
        runner_id,
        runner_origin,
        pg_host,
        pg_port,
        pg_database,
    } = action;
    crate::config::test_instance::environment::refuse_service_management()?;
    let token = token
        .filter(|value| !value.trim().is_empty())
        .ok_or("provision the runner's Discord REST credential locally first")?;
    let postgres = PostgresTarget::new(&pg_host, pg_port, &pg_database)
        .ok_or("invalid shared PostgreSQL target")?;
    let request = RunnerJoin {
        hub_id,
        hub_origin,
        runner_id,
        runner_origin,
        postgres,
    };
    let config = request.prepare()?;
    let path = path.ok_or("cannot locate the runner configuration under its runtime root")?;
    match std::fs::symlink_metadata(&path) {
        Ok(_) => return Err("runner join will not replace an existing configuration".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("cannot check the runner configuration location".into()),
    }
    let options = crate::db::postgres::connect_options(&config)
        .map_err(|_| "invalid local PostgreSQL connection settings")?
        .ok_or("local PostgreSQL connection settings required")?;
    if PostgresTarget::from_options(&options).as_ref() != Some(&request.postgres) {
        return Err("local PostgreSQL connection does not match the hub's shared target".into());
    }
    run_async(verify_runner_database(
        &request,
        options,
        config.cluster.lease_ttl_secs,
    ))?;
    install_runner_config(&path, &config)?;
    println!("Runner configuration prepared. Starting the normal registry heartbeat.");
    Ok(token)
}

async fn verify_runner_database(
    request: &RunnerJoin,
    options: PgConnectOptions,
    lease_ttl_secs: u64,
) -> Result<(), String> {
    tokio::time::timeout(Duration::from_secs(8), async {
        let pool = PgPoolOptions::new().max_connections(1).connect_with(options).await
            .map_err(|_| "could not connect to the shared PostgreSQL database with the local credentials")?;
        let nodes = node_registry::list_worker_nodes(&pool, lease_ttl_secs).await
            .map_err(|_| "could not confirm the shared cluster registry")?;
        pool.close().await;
        request.verify_registry(&nodes)
    }).await.map_err(|_| "shared cluster verification timed out")?.map_err(str::to_owned)
}

fn install_runner_config(path: &std::path::Path, config: &Config) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let document = serde_json::json!({
        "database": {"enabled":true,"host":config.database.host,"port":config.database.port,"dbname":config.database.dbname},
        "cluster":config.cluster,
    });
    let text = serde_yaml::to_string(&document)
        .map_err(|_| "could not render the runner configuration")?;
    std::fs::create_dir_all(dir)
        .map_err(|_| "could not prepare the runner configuration directory")?;
    let mut draft = tempfile::NamedTempFile::new_in(dir)
        .map_err(|_| "could not prepare the runner configuration")?;
    draft
        .write_all(text.as_bytes())
        .and_then(|()| draft.as_file().sync_all())
        .map_err(|_| "could not write the runner configuration")?;
    draft.persist_noclobber(path).map_err(
        |_| "runner configuration could not be installed without replacing an existing file",
    )?;
    Ok(())
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
    );
}

/// Apply embedded PostgreSQL migrations before the release binary is activated.
pub(crate) async fn cmd_release_migrate_postgres() -> Result<(), String> {
    let config = crate::config::load().map_err(|error| format!("load release config: {error}"))?;
    if !crate::db::postgres::database_enabled(&config) {
        return Err("PostgreSQL is disabled; release migrations cannot be applied".to_string());
    }
    let pool = crate::db::postgres::connect_for_bootstrap(&config)
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "PostgreSQL connection unavailable".to_string())?;
    crate::db::postgres::with_startup_advisory_lock(&pool, || async {
        crate::db::postgres::migrate(&pool).await
    })
    .await?;
    pool.close().await;
    println!("PostgreSQL release migrations applied");
    Ok(())
}

fn route_json(status: StatusCode, Json(value): Json<Value>) -> Result<Value, String> {
    if status.is_success() {
        Ok(value)
    } else {
        Err(super::utils::reply_error(
            &value,
            "request",
            status.as_u16(),
        ))
    }
}

pub(super) fn maybe_infer_repo_from_git() -> Option<String> {
    let repo_dir = crate::services::platform::resolve_repo_dir()?;
    let output = GitCommand::new()
        .repo(repo_dir)
        .args(["config", "--get", "remote.origin.url"])
        .run_output()
        .ok()?;
    crate::services::platform::shell::parse_github_repo_from_remote(&String::from_utf8_lossy(
        &output.stdout,
    ))
}

async fn build_app_state(with_health_registry: bool) -> Result<AppState, String> {
    let runtime_root = crate::config::runtime_root();

    if let Some(root) = runtime_root.as_ref() {
        crate::runtime_layout::ensure_runtime_layout(root)
            .map_err(|e| format!("prepare runtime layout: {e}"))?;
    }

    let loaded = if let Some(root) = runtime_root.as_ref() {
        crate::services::discord_config_audit::load_runtime_config(root)
            .map_err(|e| format!("load runtime config: {e}"))?
    } else {
        let config = crate::config::load().map_err(|e| format!("load config: {e}"))?;
        crate::services::discord_config_audit::LoadedRuntimeConfig {
            config,
            path: crate::config::resolved_config_path(),
            existed: true,
        }
    };

    let crate::services::discord_config_audit::LoadedRuntimeConfig {
        mut config,
        path: loaded_path,
        existed: loaded_existed,
    } = loaded;
    if let Some(root) = runtime_root
        .as_ref()
        .filter(|_| !crate::db::postgres::database_enabled(&config))
    {
        config = crate::services::discord_config_audit::audit_and_reconcile_config_only(
            root,
            config,
            loaded_path,
            loaded_existed,
            false,
        )
        .map_err(|e| format!("audit runtime config: {e}"))?
        .config;
    }

    let pg_pool = crate::db::postgres::connect(&config).await?;
    if let Some(pool) = pg_pool.as_ref() {
        crate::db::postgres::with_startup_advisory_lock(pool, || async {
            crate::db::postgres::migrate(pool).await?;
            if let Some(root) = runtime_root.as_ref() {
                let loaded = crate::services::discord_config_audit::load_runtime_config(root)
                    .map_err(|e| format!("reload runtime config after pg migration: {e}"))?;
                config =
                    crate::services::discord_config_audit::audit_and_reconcile_config_with_pool(
                        root, loaded, false, pool,
                    )
                    .await
                    .map_err(|e| format!("persist runtime config audit after pg migration: {e}"))?
                    .config;
            }
            Ok(())
        })
        .await?;
    }

    crate::services::termination_audit::init_audit_db(pg_pool.clone());
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());

    let health_registry = if with_health_registry {
        let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
        registry.init_bot_tokens().await;
        Some(registry)
    } else {
        None
    };

    Ok(AppState {
        pg_pool,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry,
        cluster_instance_id: None,
    })
}

async fn run_command<F, Fut>(
    with_health_registry: bool,
    _writes_db: bool,
    operation: F,
) -> Result<(), String>
where
    F: FnOnce(AppState) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let state = build_app_state(with_health_registry).await?;
    let value = operation(state).await?;
    print_json(&value);
    Ok(())
}

pub(crate) async fn cmd_docs(category: Option<&str>, flat: bool) -> Result<(), String> {
    let value = if let Some(category) = category.map(str::trim).filter(|value| !value.is_empty()) {
        let (status, body) =
            crate::server::routes::docs::api_docs_category(Path(category.to_string())).await;
        route_json(status, body)?
    } else {
        let query = crate::server::routes::docs::ApiDocsQuery {
            format: flat.then(|| "flat".to_string()),
            category: None,
        };
        let (status, body) = crate::server::routes::docs::api_docs(Query(query)).await;
        route_json(status, body)?
    };
    print_json(&value);
    Ok(())
}

/// Phase 5 of intake-node-routing: operator-facing "list recent rows"
/// command. Hits the intake_outbox table directly via the PG pool —
/// no HTTP server required so operators can run it during deploys.
pub(crate) async fn cmd_intake_outbox_status(
    channel_id: Option<&str>,
    limit: i64,
) -> Result<(), String> {
    let state = build_app_state(false).await?;
    let pool = state
        .pg_pool_ref()
        .ok_or_else(|| "postgres pool unavailable for intake_outbox status".to_string())?;
    let rows = crate::db::intake_outbox::list_recent_rows(pool, channel_id, limit)
        .await
        .map_err(|e| format!("list intake_outbox rows: {e}"))?;

    if rows.is_empty() {
        println!("(no intake_outbox rows)");
        return Ok(());
    }

    println!(
        "{:<8} {:<12} {:<22} {:<14} {:<14} attempt parent agent",
        "id", "status", "channel_id", "user_msg_id", "target",
    );
    for row in rows {
        println!(
            "{:<8} {:<12} {:<22} {:<14} {:<14} {:<7} {:<6} {}",
            row.id,
            row.status,
            row.channel_id,
            row.user_msg_id,
            row.target_instance_id,
            row.attempt_no,
            row.parent_outbox_id
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".to_string()),
            row.agent_id,
        );
    }
    Ok(())
}

/// Phase 5 of intake-node-routing: operator transition-12 trigger.
/// Calls `force_fail_and_retry_as_new` against the given stuck row id.
pub(crate) async fn cmd_intake_outbox_force_fail(id: i64, reason: &str) -> Result<(), String> {
    let state = build_app_state(false).await?;
    let pool = state
        .pg_pool_ref()
        .ok_or_else(|| "postgres pool unavailable for intake_outbox force-fail".to_string())?;
    let new_id = crate::db::intake_outbox_force_fail::force_fail_and_retry_as_new(pool, id, reason)
        .await
        .map_err(|e| format!("force_fail_and_retry_as_new(id={id}): {e}"))?;
    println!("force-failed intake_outbox row id={id}; new attempt inserted as id={new_id}");
    Ok(())
}

async fn announce_http_for_cli(
    state: &AppState,
) -> Result<Arc<poise::serenity_prelude::Http>, String> {
    let registry = state
        .health_registry
        .as_ref()
        .ok_or_else(|| "Discord health registry not available".to_string())?;
    registry
        .announce_http_clone()
        .await
        .ok_or_else(|| "announce bot HTTP not initialized (missing announce token?)".to_string())
}

fn resolve_guild_id(
    state: &AppState,
    override_guild_id: Option<&str>,
) -> Result<poise::serenity_prelude::GuildId, String> {
    let raw = override_guild_id
        .or_else(|| {
            state
                .config
                .onboarding
                .effective_guild_id(&state.config.discord)
        })
        .ok_or_else(|| "guild id not configured; pass --guild-id".to_string())?;
    raw.parse::<u64>()
        .map(poise::serenity_prelude::GuildId::new)
        .map_err(|err| format!("invalid guild id {raw:?}: {err}"))
}

#[cfg(test)]
mod guild_tests {
    use super::*;

    #[tokio::test]
    async fn discord_create_guild_resolution_prefers_explicit_then_onboarding() {
        for discord in [None, Some(""), Some("123"), Some("444")] {
            let mut config = crate::config::Config::default();
            config.discord.guild_id = discord.map(str::to_string);
            config.onboarding.guild_id = Some("222".into());
            let broadcast_tx = crate::eventbus::new_broadcast();
            let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
            let mut state = AppState {
                pg_pool: None,
                config: Arc::new(config),
                broadcast_tx,
                batch_buffer,
                health_registry: None,
                cluster_instance_id: None,
            };
            assert_eq!(resolve_guild_id(&state, None).unwrap().get(), 222);
            assert_eq!(resolve_guild_id(&state, Some("333")).unwrap().get(), 333);
            let config = Arc::make_mut(&mut state.config);
            config.onboarding.guild_id = None;
            config.discord.guild_id = None;
            assert!(resolve_guild_id(&state, None).is_err());
            Arc::make_mut(&mut state.config).discord.guild_id = Some("444".into());
            assert_eq!(resolve_guild_id(&state, None).unwrap().get(), 444);
        }
    }
}

pub(crate) async fn cmd_discord_category_create(
    name: &str,
    guild_id_override: Option<&str>,
) -> Result<(), String> {
    use poise::serenity_prelude as serenity;
    let state = build_app_state(true).await?;
    let http = announce_http_for_cli(&state).await?;
    let guild_id = resolve_guild_id(&state, guild_id_override)?;

    let existing = guild_id
        .channels(&*http)
        .await
        .map_err(|err| format!("list channels for guild {guild_id}: {err}"))?;
    for (id, channel) in existing.iter() {
        if channel.kind == serenity::ChannelType::Category && channel.name == name {
            print_json(&json!({
                "id": id.get().to_string(),
                "name": channel.name,
                "kind": "category",
                "created": false,
            }));
            return Ok(());
        }
    }

    let builder = serenity::builder::CreateChannel::new(name).kind(serenity::ChannelType::Category);
    let channel = guild_id
        .create_channel(&*http, builder)
        .await
        .map_err(|err| format!("create category {name:?}: {err}"))?;
    print_json(&json!({
        "id": channel.id.get().to_string(),
        "name": channel.name,
        "kind": "category",
        "created": true,
    }));
    Ok(())
}

pub(crate) async fn cmd_discord_channel_create(
    name: &str,
    kind: super::discord_channel_create::ChannelKind,
    category_id: Option<&str>,
    topic: Option<&str>,
    guild_id_override: Option<&str>,
) -> Result<(), String> {
    use poise::serenity_prelude as serenity;
    let state = build_app_state(true).await?;
    let http = announce_http_for_cli(&state).await?;
    let guild_id = resolve_guild_id(&state, guild_id_override)?;
    if kind == super::discord_channel_create::ChannelKind::Forum {
        let forum = super::discord_channel_create::create_forum(
            &state,
            &http,
            guild_id,
            name,
            category_id,
            topic,
        );
        print_json(&forum.await?);
        return Ok(());
    }

    let category = category_id
        .map(|raw| {
            raw.parse::<u64>()
                .map(serenity::ChannelId::new)
                .map_err(|err| format!("invalid category id {raw:?}: {err}"))
        })
        .transpose()?;

    let existing = guild_id
        .channels(&*http)
        .await
        .map_err(|err| format!("list channels for guild {guild_id}: {err}"))?;
    for (id, channel) in existing.iter() {
        if channel.kind == serenity::ChannelType::Text
            && channel.name == name
            && channel.parent_id == category
        {
            print_json(&json!({
                "id": id.get().to_string(),
                "name": channel.name,
                "kind": "text",
                "category_id": category.map(|c| c.get().to_string()),
                "created": false,
            }));
            return Ok(());
        }
    }

    let mut builder = serenity::builder::CreateChannel::new(name).kind(serenity::ChannelType::Text);
    if let Some(category) = category {
        builder = builder.category(category);
    }
    if let Some(topic) = topic {
        builder = builder.topic(topic);
    }
    let channel = guild_id
        .create_channel(&*http, builder)
        .await
        .map_err(|err| format!("create channel {name:?}: {err}"))?;
    print_json(&json!({
        "id": channel.id.get().to_string(),
        "name": channel.name,
        "kind": "text",
        "category_id": category.map(|c| c.get().to_string()),
        "created": true,
    }));
    Ok(())
}

pub(crate) async fn cmd_discord_thread_create(
    parent_channel_id: &str,
    name: &str,
    message: Option<&str>,
    tag_ids: &[u64],
    auto_archive_minutes: u16,
) -> Result<(), String> {
    let state = build_app_state(true).await?;
    let http = announce_http_for_cli(&state).await?;
    let result = super::discord_thread_create::create(
        &http,
        parent_channel_id,
        name,
        message,
        tag_ids,
        auto_archive_minutes,
    )
    .await?;
    print_json(&result);
    Ok(())
}

pub(crate) async fn cmd_discord_thread_archive(
    thread: &str,
    expect_parent: &str,
) -> Result<(), String> {
    run_command(true, false, |state| async move {
        let http = announce_http_for_cli(&state).await?;
        super::discord_thread_archive::archive(&http, thread, expect_parent).await
    })
    .await
}

pub(crate) async fn cmd_discord_read(
    channel_id: &str,
    limit: Option<u32>,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<(), String> {
    let query = crate::server::routes::discord::MessagesQuery {
        limit,
        before: before.map(str::to_string),
        after: after.map(str::to_string),
    };
    let (status, body) =
        crate::server::routes::discord::read_channel_messages_direct(channel_id, &query)
            .await
            .map_err(|error| error.message().to_string())?;
    let value = route_json(status, body)?;
    print_json(&value);
    Ok(())
}

#[derive(Clone, Debug, Default)]
struct WorktreeEntry {
    path: String,
    branch: Option<String>,
}

fn parse_worktree_list(text: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current = WorktreeEntry::default();
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current.path = path.to_string();
        } else if let Some(branch) = line.strip_prefix("branch ") {
            current.branch = Some(
                branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch)
                    .to_string(),
            );
        } else if line.trim().is_empty() {
            if !current.path.is_empty() {
                entries.push(current.clone());
            }
            current = WorktreeEntry::default();
        }
    }
    if !current.path.is_empty() {
        entries.push(current);
    }
    entries
}

fn git_output(dir: &str, args: &[&str]) -> Result<String, String> {
    GitCommand::new()
        .repo(dir)
        .args(args)
        .run_text()
        .map(|stdout| stdout.trim().to_string())
        .map_err(|error| format!("git {}: {error}", args.join(" ")))
}

fn extract_issue_numbers(text: &str) -> Vec<String> {
    static ISSUE_RE: OnceLock<Regex> = OnceLock::new();
    let regex = ISSUE_RE.get_or_init(|| Regex::new(r"#(\d+)").expect("valid issue regex"));
    let mut issues = BTreeSet::new();
    for capture in regex.captures_iter(text) {
        if let Some(issue) = capture.get(1) {
            issues.insert(issue.as_str().to_string());
        }
    }
    issues.into_iter().collect()
}

fn maybe_restore_stash(main_worktree: &str, stash_created: bool) -> Result<Option<String>, String> {
    if !stash_created {
        return Ok(None);
    }
    let output = GitCommand::new()
        .repo(main_worktree)
        .args(["stash", "pop"])
        .run_output();
    match output {
        Ok(_) => Ok(Some("stash restored".to_string())),
        Err(error) if error.status_code().is_none() => Err(format!("git stash pop: {error}")),
        Err(error) => {
            let stderr = error.stderr_text();
            if stderr.is_empty() {
                Ok(Some(
                    "stash created but restore needs manual check".to_string(),
                ))
            } else {
                Ok(Some(format!(
                    "stash created but restore reported conflicts: {stderr}"
                )))
            }
        }
    }
}

pub(crate) fn cmd_cherry_merge(branch: &str, close_issue: bool) -> Result<(), String> {
    let repo_dir = crate::services::platform::resolve_repo_dir()
        .ok_or_else(|| "could not resolve AgentDesk repo dir".to_string())?;
    let worktree_output = git_output(&repo_dir, &["worktree", "list", "--porcelain"])?;
    let worktrees = parse_worktree_list(&worktree_output);

    let source = worktrees
        .iter()
        .find(|entry| entry.branch.as_deref() == Some(branch))
        .cloned();
    let main_worktree = worktrees
        .iter()
        .find(|entry| matches!(entry.branch.as_deref(), Some("main") | Some("master")))
        .cloned()
        .or_else(|| worktrees.first().cloned())
        .ok_or_else(|| "could not locate main worktree".to_string())?;

    let main_branch = main_worktree
        .branch
        .clone()
        .unwrap_or_else(|| "main".to_string());
    let branch_range = format!("{main_branch}..{branch}");
    let commits_output = git_output(
        &main_worktree.path,
        &["rev-list", "--reverse", &branch_range],
    )?;
    let commits: Vec<String> = commits_output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if commits.is_empty() {
        return Err(format!("no commits to cherry-pick from branch '{branch}'"));
    }

    let has_local_changes =
        !git_output(&main_worktree.path, &["status", "--porcelain"])?.is_empty();
    let stash_created = if has_local_changes {
        git_output(
            &main_worktree.path,
            &[
                "stash",
                "push",
                "-u",
                "-m",
                &format!("agentdesk cherry-merge {branch}"),
            ],
        )?;
        true
    } else {
        false
    };

    let cherry_pick_result = git_output(
        &main_worktree.path,
        &std::iter::once("cherry-pick")
            .chain(commits.iter().map(String::as_str))
            .collect::<Vec<_>>(),
    );
    if let Err(error) = cherry_pick_result {
        let _ = git_output(&main_worktree.path, &["cherry-pick", "--abort"]);
        let stash_note = maybe_restore_stash(&main_worktree.path, stash_created)?;
        let mut response = json!({
            "ok": false,
            "branch": branch,
            "main_branch": main_branch,
            "error": error,
        });
        if let Some(stash_note) = stash_note {
            response["stash"] = json!(stash_note);
        }
        print_json(&response);
        return Err("cherry-pick failed; main worktree rollback attempted".to_string());
    }

    git_output(&main_worktree.path, &["push", "origin", &main_branch])?;

    let close_issue_result = if close_issue {
        let log = git_output(&main_worktree.path, &["log", "--format=%s", &branch_range])?;
        let issues = extract_issue_numbers(&log);
        if issues.len() == 1 {
            let repo_id = maybe_infer_repo_from_git()
                .ok_or_else(|| "could not infer repo for gh issue close".to_string())?;
            let issue_number = issues[0]
                .parse::<i64>()
                .map_err(|e| format!("invalid issue number '{}': {e}", issues[0]))?;
            crate::github::close_issue(&repo_id, issue_number)?;
            Some(json!({
                "repo": repo_id,
                "issue_number": issue_number,
                "closed": true,
            }))
        } else {
            Some(json!({
                "closed": false,
                "reason": "issue number could not be inferred uniquely from branch commits",
                "candidates": issues,
            }))
        }
    } else {
        None
    };

    let worktree_removed = source
        .filter(|source| source.path != main_worktree.path)
        .is_some_and(|source| {
            crate::services::git::worktree_cleanup::cleanup(
                std::path::Path::new(&source.path),
                crate::services::git::worktree_cleanup::Removal::Git(
                    std::path::Path::new(&repo_dir),
                    true,
                    None,
                ),
            )
            .is_ok()
        });

    let stash_note = maybe_restore_stash(&main_worktree.path, stash_created)?;
    let value = json!({
        "ok": true,
        "branch": branch,
        "main_branch": main_branch,
        "commits": commits,
        "worktree_removed": worktree_removed,
        "closed_issue": close_issue_result,
        "stash": stash_note,
    });
    print_json(&value);
    Ok(())
}
