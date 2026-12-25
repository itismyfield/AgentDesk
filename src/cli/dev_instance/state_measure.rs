use crate::config::{self, test_instance};
use crate::db::o_channel_activation::{activation_rows, fenced_activation_rows, owner};
use crate::services::tui_input::human_frame::history;
use crate::services::turn_orchestrator::queued_head::{Waiting, waiting_origin};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    head: String,
    sha256: String,
    nonce: String,
    cache: String,
    provider: String,
    channel: u64,
    local: String,
    generation: i64,
    origins: Vec<String>,
    sessions: Vec<String>,
}

pub(super) fn run() -> Result<()> {
    let witness: Value = serde_json::from_str(&std::env::var("AGENTDESK_TEST_LEASE")?)?;
    let _lease = test_instance::lifecycle::admit_dcserver()
        .map_err(anyhow::Error::msg)?
        .context("lease")?;
    let root = config::runtime_root().context("root")?;
    ensure!(witness["root"] == json!(root) && std::env::current_dir()? == root);
    let request: Request = serde_json::from_reader(io::stdin().lock().take(1 << 20))?;
    ensure!(witness["nonce"] == request.nonce && matches!(request.cache.as_str(), "cold" | "warm"));
    ensure!(
        !request.provider.is_empty()
            && request
                .provider
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
    );
    let mut digest = Sha256::new();
    io::copy(&mut fs::File::open(std::env::current_exe()?)?, &mut digest)?;
    ensure!(format!("{:x}", digest.finalize()) == request.sha256);
    let options = destination(&root, &request)?;
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let data = root.join("postgres/data").to_string_lossy().into_owned();
            let role = options.get_username().to_owned();
            let port = options.get_port().to_string();
            let pool = PgPoolOptions::new()
                .max_connections(1)
                .after_connect(move |conn, _| {
                    let (data, role, port) = (data.clone(), role.clone(), port.clone());
                    Box::pin(async move {
                        let valid: bool = sqlx::query_scalar(
                            "SELECT inet_server_addr() IS NULL AND current_setting('listen_addresses')=''
                        AND current_setting('data_directory')=$1 AND current_setting('port')=$2
                        AND current_user::text=$3 AND current_database()::text=$3",
                        )
                        .bind(data)
                        .bind(port)
                        .bind(role)
                        .fetch_one(conn)
                        .await?;
                        if !valid {
                            return Err(sqlx::Error::Protocol("destination".into()));
                        }
                        Ok(())
                    })
                })
                .connect_with(options)
                .await?;
            if request.cache == "warm" {
                sample(&pool, &request).await?;
            }
            let measured = sample(&pool, &request).await;
            pool.close().await;
            measured
        })?;
    println!("{result}");
    Ok(())
}

fn destination(root: &Path, request: &Request) -> Result<PgConnectOptions> {
    let manifest: Value = serde_json::from_slice(&fs::read(root.join("manifest.json"))?)?;
    ensure!(manifest["head"] == request.head);
    let id = manifest["instance_id"].as_str().context("id")?;
    let role = format!("adktest_{}", id.replace('-', ""));
    let pg = &manifest["postgres"];
    let port = u16::try_from(pg["port"].as_u64().context("port")?)?;
    ensure!((25432..25448).contains(&port) && pg["database"] == role && pg["role"] == role);
    let path = root.join("runtime/keeper.sock");
    let mut stream = UnixStream::connect(&path)?;
    writeln!(
        stream,
        "{}",
        json!({"action":"witness","root":root,"nonce":request.nonce})
    )?;
    let mut line = String::new();
    BufReader::new(stream.take(32768)).read_line(&mut line)?;
    let receipt: Value = serde_json::from_str(&line)?;
    ensure!(
        receipt["root"] == json!(root)
            && receipt["nonce"] == request.nonce
            && receipt["purpose"] == "measure"
            && receipt["state"] == "RUNNING"
            && receipt["postgres"]["port"] == port
            && receipt["postgres"]["user"] == role
            && receipt["postgres"]["database"] == role
            && receipt["postgres"]["data_directory"] == json!(root.join("postgres/data"))
    );
    let leaf = format!(".s.PGSQL.{port}");
    for socket in [
        path,
        root.join(&leaf),
        root.join("postgres/socket").join(&leaf),
    ] {
        let meta = fs::symlink_metadata(&socket)?;
        ensure!(
            meta.file_type().is_socket()
                && receipt["sockets"][socket.to_str().context("socket")?]
                    == json!([meta.dev(), meta.ino()])
        );
    }
    Ok(PgConnectOptions::new()
        .socket(root)
        .port(port)
        .username(&role)
        .database(&role))
}

async fn sample(pool: &sqlx::PgPool, request: &Request) -> Result<Value> {
    let channel = request.channel.to_string();
    let start = Instant::now();
    let rows = activation_rows(pool, &channel, &request.local).await?;
    let mut activation = vec![json!([rows.open_intake, rows.foreign_sessions])];
    for early in [false, true] {
        let (hold, rows, queued) =
            fenced_activation_rows(pool, &channel, &request.local, early.then_some("claude"))
                .await?;
        hold.release().await?;
        activation.push(json!([rows.open_intake, rows.foreign_sessions, queued]));
    }
    let (hold, rows, queued) = owner::facts(
        pool,
        &request.provider,
        &channel,
        &request.local,
        request.generation,
    )
    .await?;
    hold.release().await?;
    activation.push(json!([rows.open_intake, rows.foreign_sessions, queued]));
    let activation_ns = start.elapsed().as_nanos();
    let (history, mut metrics) =
        history::state_measure::measure(&request.sessions).map_err(anyhow::Error::msg)?;
    let start = Instant::now();
    let mut queue = Vec::new();
    for origin in &request.origins {
        queue.push(
            match waiting_origin(&request.provider, request.channel, origin)
                .map_err(anyhow::Error::msg)?
            {
                Some(Waiting::Accepted) => "Accepted",
                Some(Waiting::Running { .. }) => "Running",
                Some(Waiting::Owed(_)) => "Owed",
                None => "None",
            },
        );
    }
    metrics["queue_ns"] = json!(start.elapsed().as_nanos());
    metrics["activation_ns"] = json!(activation_ns);
    Ok(json!({"metrics":metrics,"facts":{"activation":activation,"history":history,"queue":queue}}))
}
