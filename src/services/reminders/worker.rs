use std::{
    path::Path,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgListener};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::{MissedTickBehavior, interval, sleep, timeout},
};

use crate::{
    config::RemindersConfig,
    db::{
        my_tasks::{self, DeviceSnapshot, DeviceTask, Outcome},
        postgres::AdvisoryLockLease,
    },
};

const OPERATION_LIMIT: Duration = Duration::from_secs(30);
const RECONCILE_INTERVAL: Duration = Duration::from_secs(300);
const LEASE_PULSE: Duration = Duration::from_secs(15);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
struct Reply {
    kind: String,
    snapshot: Option<DeviceSnapshot>,
    item: Option<DeviceTask>,
}

struct Bridge {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    partial: Vec<u8>,
    changed: bool,
}

impl Bridge {
    async fn open(path: &Path) -> Result<Self, ()> {
        let mut command = Command::new(path);
        command.env_clear();
        for key in ["HOME", "USER", "LOGNAME", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| ())?;
        let input = child.stdin.take().ok_or(())?;
        let output = BufReader::new(child.stdout.take().ok_or(())?);
        let mut bridge = Self {
            child,
            input,
            output,
            partial: Vec::new(),
            changed: false,
        };
        let ready = timeout(OPERATION_LIMIT, bridge.read())
            .await
            .map_err(|_| ())??;
        if ready.kind != "ready" {
            return Err(());
        }
        Ok(bridge)
    }

    async fn read(&mut self) -> Result<Reply, ()> {
        const MAX_FRAME: usize = 32 * 1024 * 1024;
        loop {
            let buffer = self.output.fill_buf().await.map_err(|_| ())?;
            if buffer.is_empty() {
                return Err(());
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let count = newline.unwrap_or(buffer.len());
            if self.partial.len().saturating_add(count) > MAX_FRAME {
                return Err(());
            }
            self.partial.extend_from_slice(&buffer[..count]);
            self.output
                .consume(count + if newline.is_some() { 1 } else { 0 });
            if newline.is_some() {
                let result = serde_json::from_slice(&self.partial).map_err(|_| ());
                self.partial.clear();
                return result;
            }
        }
    }

    async fn close(mut self) {
        let _ = timeout(OPERATION_LIMIT, self.child.kill()).await;
    }

    async fn request(&mut self, value: Value) -> Result<Reply, ()> {
        timeout(OPERATION_LIMIT, async {
            let mut bytes = serde_json::to_vec(&value).map_err(|_| ())?;
            bytes.push(b'\n');
            self.input.write_all(&bytes).await.map_err(|_| ())?;
            self.input.flush().await.map_err(|_| ())?;
            loop {
                let reply = self.read().await?;
                if reply.kind == "changed" {
                    self.changed = true;
                } else {
                    return Ok(reply);
                }
            }
        })
        .await
        .map_err(|_| ())?
    }

    async fn snapshot(&mut self, verified: bool) -> Result<DeviceSnapshot, ()> {
        let reply = self
            .request(json!({ "action": "snapshot", "marker_verified": verified }))
            .await?;
        if reply.kind != "snapshot" {
            return Err(());
        }
        reply.snapshot.ok_or(())
    }
}

async fn registered(pool: &PgPool, config: &RemindersConfig) -> Result<(), ()> {
    let authorized: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM worker_nodes WHERE instance_id = $1 AND process_id = $2
           AND status = 'online' AND capabilities->'reminders' = 'true'::jsonb)",
    )
    .bind(&config.worker_instance_id)
    .bind(std::process::id() as i32)
    .fetch_one(pool)
    .await
    .map_err(|_| ())?;
    authorized.then_some(()).ok_or(())
}

async fn fenced(lease: &mut AdvisoryLockLease) -> Result<(), ()> {
    timeout(OPERATION_LIMIT, lease.ping())
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn reconcile(
    pool: &PgPool,
    config: &RemindersConfig,
    lease: &mut AdvisoryLockLease,
    bridge: &mut Bridge,
) -> Result<(), ()> {
    registered(pool, config).await?;
    fenced(lease).await?;
    bridge.changed = false;
    let mut snapshot = bridge.snapshot(config.command_marker_verified).await?;
    if !config.command_marker_verified {
        for task in &mut snapshot.tasks {
            task.marker = None;
        }
    }
    fenced(lease).await?;
    my_tasks::ingest_snapshot(pool, &config.owner_id, snapshot)
        .await
        .map_err(|_| ())
}

async fn drain(
    pool: &PgPool,
    config: &RemindersConfig,
    lease: &mut AdvisoryLockLease,
    bridge: &mut Bridge,
    shutdown: &AtomicBool,
) -> Result<(), ()> {
    while !shutdown.load(Ordering::Acquire) {
        registered(pool, config).await?;
        fenced(lease).await?;
        let Some(command) = my_tasks::pending_claim(pool, &config.owner_id)
            .await
            .map_err(|_| ())?
        else {
            return Ok(());
        };
        registered(pool, config).await?;
        fenced(lease).await?;
        let mut reply = bridge.request(json!({
            "action": "command", "command": &command, "marker_verified": config.command_marker_verified,
        })).await?;
        if !config.command_marker_verified {
            if let Some(item) = reply.item.as_mut() {
                item.marker = None;
            }
        }
        let unavailable = reply.kind == "unavailable";
        let outcome = match reply.kind.as_str() {
            "applied" if (command.op == "delete") == reply.item.is_none() => {
                Outcome::Applied(reply.item)
            }
            "changed_on_device" => reply
                .item
                .map_or(Outcome::Indeterminate, Outcome::ChangedOnDevice),
            "indeterminate" => Outcome::Indeterminate,
            "unavailable" => Outcome::DeviceUnavailable,
            _ => return Err(()),
        };
        fenced(lease).await?;
        my_tasks::settle_command(pool, &config.owner_id, &command, outcome)
            .await
            .map_err(|_| ())?;
        if unavailable {
            return Err(());
        }
        reconcile(pool, config, lease, bridge).await?;
    }
    Ok(())
}

async fn session(pool: &PgPool, config: &RemindersConfig, shutdown: &AtomicBool) -> Result<(), ()> {
    registered(pool, config).await?;
    let mut lease = timeout(
        OPERATION_LIMIT,
        AdvisoryLockLease::try_acquire_named_expiring_observed(
            pool,
            my_tasks::WORKER_LOCK,
            "reminders",
            "agentdesk-reminders",
            Some(Duration::from_secs(90)),
            |_| {},
        ),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?
    .ok_or(())?;
    my_tasks::mark_unavailable(pool, &config.owner_id)
        .await
        .map_err(|_| ())?;
    let result = active_session(pool, config, shutdown, &mut lease).await;
    if fenced(&mut lease).await.is_ok() {
        let _ = my_tasks::mark_unavailable(pool, &config.owner_id).await;
    }
    result
}

async fn active_session(
    pool: &PgPool,
    config: &RemindersConfig,
    shutdown: &AtomicBool,
    lease: &mut AdvisoryLockLease,
) -> Result<(), ()> {
    let mut listener = PgListener::connect_with(pool).await.map_err(|_| ())?;
    listener.eager_reconnect(false);
    listener
        .listen("adk_reminders_commands")
        .await
        .map_err(|_| ())?;
    let mut bridge = Bridge::open(&config.bridge_path).await?;
    let result = watch(pool, config, shutdown, lease, &mut listener, &mut bridge).await;
    bridge.close().await;
    result
}

async fn watch(
    pool: &PgPool,
    config: &RemindersConfig,
    shutdown: &AtomicBool,
    lease: &mut AdvisoryLockLease,
    listener: &mut PgListener,
    bridge: &mut Bridge,
) -> Result<(), ()> {
    reconcile(pool, config, lease, bridge).await?;
    drain(pool, config, lease, bridge, shutdown).await?;
    let mut pulse = interval(LEASE_PULSE);
    pulse.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut refresh = interval(RECONCILE_INTERVAL);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
    pulse.tick().await;
    refresh.tick().await;
    while !shutdown.load(Ordering::Acquire) {
        if bridge.changed {
            reconcile(pool, config, lease, bridge).await?;
        }
        tokio::select! {
            biased;
            _ = pulse.tick() => {
                registered(pool, config).await?;
                fenced(lease).await?;
            }
            _ = refresh.tick() => {
                reconcile(pool, config, lease, bridge).await?;
                drain(pool, config, lease, bridge, shutdown).await?;
            }
            signal = listener.try_recv() => {
                signal.map_err(|_| ())?.ok_or(())?;
                drain(pool, config, lease, bridge, shutdown).await?;
            }
            event = bridge.read() => {
                if event?.kind != "changed" { return Err(()); }
                bridge.changed = true;
            }
        }
    }
    Ok(())
}

pub(crate) async fn run(pool: Arc<PgPool>, config: RemindersConfig, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Acquire) {
        if session(&pool, &config, &shutdown).await.is_err() {
            tracing::warn!(
                "reminders worker unavailable; pending commands retained until reconciliation"
            );
        }
        let mut elapsed = Duration::ZERO;
        while !shutdown.load(Ordering::Acquire) && elapsed < RECONNECT_INTERVAL {
            sleep(LEASE_PULSE).await;
            elapsed += LEASE_PULSE;
        }
    }
}
