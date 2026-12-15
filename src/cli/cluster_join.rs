use std::{io::Write, path::Path, time::Duration};

use clap::Subcommand;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::config::Config;
use crate::services::cluster::{
    join::{PostgresTarget, RunnerJoin},
    node_registry,
};

#[derive(Subcommand)]
pub(crate) enum ClusterAction {
    #[command(about = "Prepare a new runner and start its registry heartbeat")]
    Join {
        #[arg(long, help = "Registered hub instance ID")]
        hub_id: String,
        #[arg(long, help = "Approved Tailnet origin of the hub")]
        hub_origin: String,
        #[arg(long, help = "Unused instance ID for the new runner")]
        runner_id: String,
        #[arg(long, help = "The runner's own Tailnet HTTPS origin")]
        runner_origin: String,
        #[arg(long, help = "Shared PostgreSQL host")]
        pg_host: String,
        #[arg(long, help = "Shared PostgreSQL port")]
        pg_port: u16,
        #[arg(long, help = "Shared PostgreSQL database name")]
        pg_database: String,
    },
}

pub(super) fn prepare(action: ClusterAction, token: Option<String>) -> Result<String, String> {
    let ClusterAction::Join {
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
    let path = super::dcserver::instance_agentdesk_config_path()
        .ok_or("cannot locate the runner configuration under its runtime root")?;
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
    super::direct::run_async(verify_database(
        &request,
        options,
        config.cluster.lease_ttl_secs,
    ))?;
    install(&path, &config)?;
    println!("Runner configuration prepared. Starting the normal registry heartbeat.");
    Ok(token)
}

async fn verify_database(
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

fn install(path: &Path, config: &Config) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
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
