use axum::{Json, http::StatusCode};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;

use crate::cluster_join::{PostgresTarget, RunnerJoin, tailnet_origin, valid_id};
use crate::config::{
    ClusterIntakeRoutingMode, ClusterNodeConfig, ClusterRole, Config, RuntimeProfile,
};
use crate::server::routes::AppState;
use crate::services::cluster::node_registry;
use crate::services::settings::join::{self, JoinSettings};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{io::Write, path::Path, time::Duration};

pub(crate) fn run_async<F>(future: F) -> Result<(), String>
where
    F: Future<Output = Result<(), String>>,
{
    let runtime = tokio::runtime::Runtime::new().map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(future)
}

const RUNNER_PROVIDERS: [&str; 3] = ["claude", "codex", "antigravity"];

impl RunnerJoin {
    pub(crate) fn prepare(&self) -> Result<Config, &'static str> {
        let mut config = Config::default();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some(self.runner_id.clone());
        config.cluster.instance_id = config.cluster.node_name();
        let runner_id = config.cluster.instance_id.as_deref().unwrap_or_default();
        if !valid_id(&self.hub_id)
            || !valid_id(&self.runner_id)
            || self.hub_id == self.runner_id
            || !valid_id(runner_id)
            || self.hub_id == runner_id
        {
            return Err("runner requires a valid node ID distinct from the hub");
        }
        let hub = tailnet_origin(&self.hub_origin).ok_or("hub requires a Tailnet origin")?;
        let runner = tailnet_origin(&self.runner_origin)
            .filter(|url| url.starts_with("https://") && *url != hub)
            .ok_or("runner requires its own Tailnet HTTPS origin")?;
        config.database.enabled = true;
        config.database.host.clone_from(&self.postgres.host);
        config.database.port = self.postgres.port;
        config.database.dbname.clone_from(&self.postgres.database);
        config.database.pool_max = 8;
        config.database.foreground_reserve = 2;
        config.agy_acp.enabled = true;
        for provider in RUNNER_PROVIDERS {
            let bot = config.discord.bots.entry(provider.into()).or_default();
            bot.provider = Some(provider.into());
        }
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
) -> Result<Option<String>, String> {
    let super::cluster_join::ClusterAction::Join {
        hub_id,
        hub_origin,
        runner_id,
        runner_origin,
        pg_host,
        pg_port,
        pg_database,
        pg_tunnel,
    } = action;
    crate::config::test_instance::environment::refuse_service_management()?;
    let postgres = PostgresTarget::new(&pg_host, pg_port, &pg_database, pg_tunnel)
        .ok_or("invalid shared PostgreSQL target; use --pg-tunnel with a loopback host only")?;
    let mut request = RunnerJoin {
        hub_id,
        hub_origin,
        runner_id,
        runner_origin,
        postgres,
    };
    let mut config = request.prepare()?;
    request.runner_id = config.cluster.instance_id.clone().unwrap_or_default();
    let token = token.filter(|value| !value.trim().is_empty());
    let database = crate::services::settings::startup::database_summary(&config);
    if pg_tunnel && (token.is_some() || database == "env:DATABASE_URL") {
        return Err("unset AGENTDESK_TOKEN and DATABASE_URL; a tunnel join starts only from its saved settings and credential files".into());
    }
    let path = path.ok_or("cannot locate the runner configuration under its runtime root")?;
    match std::fs::symlink_metadata(&path) {
        Ok(_) => return Err("runner join will not replace an existing configuration".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("cannot check the runner configuration location".into()),
    }
    if token.is_none() {
        require_bot_credentials()?;
    }
    let options = crate::services::settings::startup::connect_options(&config)
        .map_err(|_| "invalid local PostgreSQL connection settings")?
        .ok_or("local PostgreSQL connection settings required")?;
    if PostgresTarget::from_options(&options, pg_tunnel).as_ref() != Some(&request.postgres) {
        return Err("local PostgreSQL connection does not match the hub's shared target".into());
    }
    #[cfg(windows)]
    run_async(async {
        use crate::services::onboarding::{dependencies, require_provider};
        for program in dependencies::windows_programs().await {
            if program.state != dependencies::ProgramState::Ready {
                return Err(format!("{}: {}", program.name, program.manual));
            }
        }
        for provider in RUNNER_PROVIDERS {
            require_provider(provider).await?;
        }
        Ok(())
    })?;
    run_async(async {
        let settings =
            verify_runner_database(&request, options, config.cluster.lease_ttl_secs).await?;
        install_runner_config(&path, &mut config, &settings)?;
        settings.report_missing(&request.runner_id).await;
        Ok(())
    })?;
    println!(
        "Runner configuration prepared. Starting the normal registry heartbeat.\n\
         On every computer that can become the gateway (runtime_profile: full), including standbys, \
         set cluster.nodes.<runner-id>.trusted_forward_origin to the runner's approved HTTPS origin."
    );
    Ok(token)
}

fn require_bot_credentials() -> Result<(), String> {
    let root = crate::config::runtime_root().ok_or("cannot locate the runner's runtime root")?;
    let tokens = RUNNER_PROVIDERS.map(crate::credential::read_bot_token);
    let rejected = RUNNER_PROVIDERS
        .iter()
        .zip(&tokens)
        .filter(|(_, token)| {
            token.is_none() || tokens.iter().filter(|other| other == token).count() > 1
        })
        .map(|(name, _)| crate::runtime_layout::credential_token_path(&root, name))
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if rejected.is_empty() {
        return Ok(());
    }
    Err(format!(
        "place a separate approved credential file for each bot first; missing, empty, unreadable or duplicated: {rejected}"
    ))
}

async fn verify_runner_database(
    request: &RunnerJoin,
    options: PgConnectOptions,
    lease_ttl_secs: u64,
) -> Result<JoinSettings, String> {
    tokio::time::timeout(Duration::from_secs(8), async {
        let pool = PgPoolOptions::new().max_connections(1).connect_with(options).await
            .map_err(|_| "could not connect to the shared PostgreSQL database with the local credentials")?;
        let nodes = node_registry::list_worker_nodes(&pool, lease_ttl_secs).await
            .map_err(|_| "could not confirm the shared cluster registry")?;
        request.verify_registry(&nodes)?;
        let settings = join::read(&pool, &request.runner_id).await;
        pool.close().await;
        settings
    }).await.map_err(|_| "shared cluster verification timed out")?.map_err(str::to_owned)
}

fn install_runner_config(path: &Path, cfg: &mut Config, hub: &JoinSettings) -> Result<(), String> {
    if !cfg.cluster.enabled || cfg.cluster.role != ClusterRole::Runner {
        return Err("join writes only a cluster.role=runner configuration".into());
    }
    let dir = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)
        .map_err(|_| "could not prepare the runner configuration directory")?;
    hub.fill(cfg, path)?;
    let document = serde_json::json!({
        "server": {},
        "database": cfg.database,
        "discord": {"bots": cfg.discord.bots},
        "agents": cfg.agents,
        "workspaces": cfg.workspaces,
        "projects": {"resources": cfg.projects.resources},
        "agy_acp": cfg.agy_acp,
        "cluster": cfg.cluster,
        "session_hosts": cfg.session_hosts,
    });
    let text = serde_yaml::to_string(&document)
        .map_err(|_| "could not render the runner configuration")?;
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

pub(crate) async fn cmd_release_migrate_postgres() -> Result<(), String> {
    let config = crate::config::load().map_err(|error| format!("load release config: {error}"))?;
    if !crate::services::settings::startup::database_enabled(&config) {
        return Err("PostgreSQL is disabled; release migrations cannot be applied".to_string());
    }
    let pool = crate::services::settings::startup::connect_for_bootstrap(&config)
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
        .filter(|_| !crate::services::settings::startup::database_enabled(&config))
    {
        config = crate::services::discord_config_audit::audit_and_reconcile_config_only(
            root,
            config,
            loaded_path,
            loaded_existed,
            false,
        )
        .config;
    }

    let pg_pool = crate::services::settings::startup::connect(&config).await?;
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
                    .config;
            }
            Ok(())
        })
        .await?;
    }

    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());

    let health_registry = if with_health_registry {
        let registry = Arc::new(adk_discord::new_registry());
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

async fn command_http_for_cli(
    state: &AppState,
) -> Result<Arc<poise::serenity_prelude::Http>, String> {
    let registry = state
        .health_registry
        .as_ref()
        .ok_or_else(|| "Discord health registry not available".to_string())?;
    crate::services::chat::outbound::bot_http::clients(&registry)
        .utility_bot(crate::domain::bot_role::UtilityBotRole::Command)
        .client()
        .http
        .clone()
        .ok_or_else(|| "command bot HTTP not initialized (missing command token?)".to_string())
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

    fn runner_join(hub_id: &str) -> RunnerJoin {
        RunnerJoin {
            hub_id: hub_id.into(),
            hub_origin: "https://node-a.tail1234.ts.net".into(),
            runner_id: "runner-a".into(),
            runner_origin: "https://100.64.0.11:8443".into(),
            postgres: PostgresTarget::new("127.0.0.1", 15433, "agentdesk", true).unwrap(),
        }
    }

    #[test]
    fn joined_config_reloads_with_every_provider_and_names_missing_credentials() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        for provider in ["claude", "codex", "antigravity"] {
            let missing = require_bot_credentials().unwrap_err();
            let file = crate::runtime_layout::credential_token_path(root.path(), provider);
            assert!(missing.contains(&*file.to_string_lossy()), "{missing}");
            crate::utils::secret_file::write_secret_file(&file, format!("fixture-{provider}"))
                .unwrap();
        }
        let agy = crate::runtime_layout::credential_token_path(root.path(), "antigravity");
        crate::utils::secret_file::write_secret_file(&agy, "fixture-codex").unwrap();
        let shared = require_bot_credentials().unwrap_err();
        assert!(shared.contains("codex_bot_token"), "{shared}");
        assert!(shared.contains("antigravity_bot_token"), "{shared}");
        assert!(!shared.contains("claude_bot_token"), "{shared}");
        crate::utils::secret_file::write_secret_file(&agy, "fixture-antigravity").unwrap();
        require_bot_credentials().unwrap();
        let path = root.path().join("config/agentdesk.yaml");
        let mut config = runner_join("hub").prepare().unwrap();
        config.cluster.role = ClusterRole::Hub;
        install_runner_config(&path, &mut config, &Default::default()).unwrap_err();
        assert!(!path.exists());
        config.cluster.role = ClusterRole::Runner;
        install_runner_config(&path, &mut config, &Default::default()).unwrap();

        let saved = crate::config::load_from_path(&path).unwrap();
        let mut providers: Vec<_> = crate::services::chat::load_discord_bot_launch_configs(&saved)
            .into_iter()
            .map(|bot| bot.provider.as_str().to_owned())
            .collect();
        providers.sort();
        assert_eq!(providers, ["antigravity", "claude", "codex"]);
        assert!(saved.agy_acp.enabled);
        assert_eq!((saved.database.port, saved.database.pool_max), (15433, 8));
        let mut standalone = runner_join("hub");
        standalone.runner_id = "single-node".into();
        crate::services::platform::shell::with_hostname_for_test("desk.example", || {
            let joined = standalone.prepare().unwrap().cluster.instance_id;
            assert_eq!(joined.as_deref(), Some("desk"));
            standalone.hub_id = "desk".into();
            assert_eq!(
                standalone.prepare().unwrap_err(),
                "runner requires a valid node ID distinct from the hub"
            );
        });
    }

    #[test]
    fn direct_join_with_one_local_token_reaches_the_target_check() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let url = root.set_value("DATABASE_URL", "postgres://db.invalid/other");
        let join = |pg_host: &str, pg_tunnel| {
            let request = runner_join("hub");
            let action = crate::cli::cluster_join::ClusterAction::Join {
                hub_id: request.hub_id,
                hub_origin: request.hub_origin,
                runner_id: request.runner_id,
                runner_origin: request.runner_origin,
                pg_host: pg_host.into(),
                pg_port: 5432,
                pg_database: "agentdesk".into(),
                pg_tunnel,
            };
            let path = root.path().join("config/agentdesk.yaml");
            prepare_runner(action, Some("fixture".into()), Some(path)).unwrap_err()
        };
        assert_eq!(
            join("db.invalid", false),
            "local PostgreSQL connection does not match the hub's shared target"
        );
        drop(url);
        assert!(join("127.0.0.1", true).contains("AGENTDESK_TOKEN"));
    }

    #[tokio::test]
    async fn join_installs_project_settings_into_an_empty_directory_pg() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let request = runner_join("hub");
        let mut hub = Config::default();
        hub.cluster.enabled = true;
        hub.cluster.instance_id = Some(request.hub_id.clone());
        hub.cluster.role = ClusterRole::Hub;
        hub.cluster.api_base_url = Some(request.hub_origin.clone());
        hub.agents = serde_json::from_value(json!([
            {"id": "worker", "name": "Worker", "provider": "claude",
             "channels": {"claude": {"id": "123", "workspace": "lab"}}},
            {"id": "spare", "name": "Spare", "channels": {"claude": "124"}}
        ]))
        .unwrap();
        hub.workspaces = serde_json::from_value(json!({
            "lab": {
                "name": "Lab", "decision_agent": "worker", "tools_dir": "tools", "nodes": [request.runner_id],
                "tools": {"check": {"argv": ["check"], "resource": "slot"}}
            },
            "unassigned": {"name": "Spare", "decision_agent": "spare", "tools_dir": "elsewhere"}
        }))
        .unwrap();
        hub.projects.resources.insert("slot".into(), 2);
        let dir = root.path().join("config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("org.yaml"), "version: 1\nagents: {}\nprovider_auth_profiles:\n  build: {provider: claude, cswap_account: builder}\nprovider_auth_fallbacks:\n  claude: {project_profiles: [build]}\n").unwrap();
        join::publish(&pool, &hub).await.unwrap();
        node_registry::register_boot_for_tests(&pool, &hub, ClusterRole::Hub)
            .await
            .unwrap();
        let mut runner = request.prepare().unwrap();
        let settings = verify_runner_database(
            &request,
            (*pool.connect_options()).clone(),
            runner.cluster.lease_ttl_secs,
        )
        .await
        .unwrap();
        let empty = tempfile::tempdir().unwrap();
        let path = empty.path().join("config/agentdesk.yaml");
        install_runner_config(&path, &mut runner, &settings).unwrap();
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.workspaces["lab"], hub.workspaces["lab"]);
        assert_eq!(saved.projects.resources, hub.projects.resources);
        assert_eq!(saved.agents, hub.agents[..1]);
        let org = adk_runtime::services::org_catalog::parse_org_schema(
            &std::fs::read_to_string(path.with_file_name("org.yaml")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            org.provider_auth_fallbacks["claude"].project_profiles,
            ["build"]
        );
        assert_eq!(
            org.provider_auth_profiles.unwrap()["build"]
                .cswap_account
                .as_deref(),
            Some("builder")
        );
        pool.close().await;
        fixture.drop().await;
    }

    #[tokio::test]
    async fn tunnel_to_another_database_is_refused_pg() {
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        let options = (*pool.connect_options()).clone();
        let mut hub = Config::default();
        hub.cluster.enabled = true;
        hub.cluster.instance_id = Some("hub".into());
        hub.cluster.role = ClusterRole::Hub;
        hub.cluster.api_base_url = Some(runner_join("hub").hub_origin);
        node_registry::register_boot_for_tests(&pool, &hub, ClusterRole::Hub)
            .await
            .unwrap();
        let verify = async |hub_id, options| {
            verify_runner_database(&runner_join(hub_id), options, hub.cluster.lease_ttl_secs).await
        };
        assert!(
            verify("hub", options.clone())
                .await
                .unwrap_err()
                .contains("허브 설정 게시")
        );
        join::publish(&pool, &hub).await.unwrap();
        verify("hub", options.clone()).await.unwrap();
        verify("hub", options.clone().database("postgres"))
            .await
            .unwrap_err();
        verify("other-hub", options.clone()).await.unwrap_err();
        sqlx::query("UPDATE worker_nodes SET last_heartbeat_at = NOW() - INTERVAL '1 day'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            verify("hub", options).await.unwrap_err(),
            "the shared database does not confirm the requested online hub"
        );
        pool.close().await;
        fixture.drop().await;
    }
}

pub(crate) async fn cmd_discord_category_create(
    name: &str,
    guild_id_override: Option<&str>,
) -> Result<(), String> {
    let state = build_app_state(true).await?;
    create_discord_channel(&state, name, None, None, None, guild_id_override).await
}

async fn forum_audience(
    state: &AppState,
    forum_id: std::num::NonZeroU64,
    guild_override: Option<&str>,
) -> Result<(), String> {
    let http = command_http_for_cli(state).await?;
    let guild = resolve_guild_id(state, guild_override)?;
    let config = &state.config.discord.decisions;
    let report = crate::services::chat::decision_forums::audience::inspect(
        &http,
        guild,
        forum_id.into(),
        config,
        None,
    )
    .await
    .map_err(|err| err.to_string())?;
    print_json(&serde_json::to_value(report).map_err(|err| err.to_string())?);
    Ok(())
}

pub(crate) enum ChannelAction<'a> {
    Create {
        name: &'a str,
        kind: super::discord_channel_create::ChannelKind,
        category_id: Option<&'a str>,
        topic: Option<&'a str>,
        guild_id: Option<&'a str>,
    },
    ForumAudience(std::num::NonZeroU64, Option<&'a str>),
    Topic(u64, &'a str),
}

pub(crate) async fn cmd_discord_channel_create(action: ChannelAction<'_>) -> Result<(), String> {
    let state = build_app_state(true).await?;
    match action {
        ChannelAction::Create {
            name,
            kind,
            category_id,
            topic,
            guild_id,
        } => create_discord_channel(&state, name, Some(kind), category_id, topic, guild_id).await,
        ChannelAction::ForumAudience(id, guild) => forum_audience(&state, id, guild).await,
        ChannelAction::Topic(id, topic) => update_channel_topic(&state, id, topic).await,
    }
}

async fn create_discord_channel(
    state: &AppState,
    name: &str,
    kind: Option<super::discord_channel_create::ChannelKind>,
    category_id: Option<&str>,
    topic: Option<&str>,
    guild_id_override: Option<&str>,
) -> Result<(), String> {
    use poise::serenity_prelude as serenity;
    let http = command_http_for_cli(state).await?;
    let guild_id = resolve_guild_id(state, guild_id_override)?;
    if kind == Some(super::discord_channel_create::ChannelKind::Forum) {
        let forum = super::discord_channel_create::create_forum(
            state,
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
    let (channel_kind, kind_name, create_name) = if kind.is_none() {
        (serenity::ChannelType::Category, "category", "category")
    } else {
        (serenity::ChannelType::Text, "text", "channel")
    };
    let existing = guild_id
        .channels(&*http)
        .await
        .map_err(|err| format!("list channels for guild {guild_id}: {err}"))?;
    let (id, channel, created) = if let Some((id, channel)) =
        existing.into_iter().find(|(_, channel)| {
            channel.kind == channel_kind
                && channel.name == name
                && (kind.is_none() || channel.parent_id == category)
        }) {
        (id, channel, false)
    } else {
        let mut builder = serenity::builder::CreateChannel::new(name).kind(channel_kind);
        if let Some(category) = category {
            builder = builder.category(category);
        }
        if let Some(topic) = topic {
            builder = builder.topic(topic);
        }
        let channel = guild_id
            .create_channel(&*http, builder)
            .await
            .map_err(|err| format!("create {create_name} {name:?}: {err}"))?;
        (channel.id, channel, true)
    };
    let mut result = json!({
        "id": id.get().to_string(),
        "name": channel.name,
        "kind": kind_name,
    });
    if kind.is_some() {
        result["category_id"] = json!(category.map(|c| c.get().to_string()));
    }
    result["created"] = json!(created);
    print_json(&result);
    Ok(())
}

async fn update_channel_topic(state: &AppState, id: u64, topic: &str) -> Result<(), String> {
    if topic.trim().is_empty() {
        return Err("channel topic must not be empty".into());
    }
    let guild = resolve_guild_id(state, None)?;
    let http = command_http_for_cli(state).await?;
    let channel = poise::serenity_prelude::ChannelId::new(id);
    let read = || async {
        http.get_channel(channel)
            .await
            .map_err(|err| err.to_string())?
            .guild()
            .filter(|c| c.guild_id == guild && c.id == channel)
            .ok_or_else(|| "channel outside configured guild".to_string())
    };
    let current = read().await?;
    if !state
        .config
        .remote_agents
        .bindings
        .iter()
        .any(|binding| binding.channel_id == id)
        && crate::services::chat::settings::direct_role_binding(
            crate::domain::ids::ChannelId::new(id),
            Some(&current.name),
        )
        .is_none()
    {
        return Err("channel not registered".into());
    }
    http.edit_channel(channel, &json!({"topic": topic}), None)
        .await
        .map_err(|err| err.to_string())?;
    let updated = read().await?;
    if updated.topic.as_deref().unwrap_or_default() != topic {
        return Err("channel topic verification failed".into());
    }
    print_json(
        &json!({"id": id.to_string(), "name": current.name, "previous_topic": current.topic, "topic": updated.topic}),
    );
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
    let http = command_http_for_cli(&state).await?;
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
    remove_owner: bool,
) -> Result<(), String> {
    let state = build_app_state(true).await?;
    let http = command_http_for_cli(&state).await?;
    let result = super::discord_thread_archive::archive(
        &http,
        thread,
        expect_parent,
        remove_owner,
        state.config.discord.owner_id,
    )
    .await?;
    print_json(&result);
    Ok(())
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

#[cfg(windows)]
pub(crate) async fn relay_ready(provider: &str) -> bool {
    use crate::services::agy_acp::dialect::Dialect;
    use crate::services::onboarding::{dependencies, require_provider};
    let Some(dialect) = Dialect::named(provider) else {
        return false;
    };
    if require_provider(dialect.id()).await.is_err() {
        return false;
    }
    if !dialect.streams() {
        return true;
    }
    static ADAPTERS: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *ADAPTERS
        .get_or_init(|| async {
            dependencies::windows_programs()
                .await
                .iter()
                .all(|row| row.state == dependencies::ProgramState::Ready)
        })
        .await
}
