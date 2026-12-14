use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, http_force::herdr_execution,
};
use crate::services::provider::ProviderKind;
use serde_json::Value;
use std::collections::HashMap;
#[cfg(unix)]
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

type Execution = (u64, String);
type SessionRow = ([Option<String>; 4], Value);
type Discovery = Mutex<HashMap<(PathBuf, String), Arc<RecordedBoot>>>;

#[derive(Debug, Default)]
struct RecordedBoot {
    preserved: Vec<Execution>,
    held: Vec<Execution>,
    failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedVerdict {
    Preserve,
    Hold,
    Existing,
}

fn discovered() -> &'static Discovery {
    static DISCOVERED: OnceLock<Discovery> = OnceLock::new();
    DISCOVERED.get_or_init(Default::default)
}

fn published(root: &Path, provider: &ProviderKind) -> Option<Arc<RecordedBoot>> {
    let key = (root.to_path_buf(), provider.as_str().to_owned());
    let map = discovered().lock().unwrap_or_else(|p| p.into_inner());
    map.get(&key).cloned()
}

fn publish(root: PathBuf, provider: &ProviderKind, boot: RecordedBoot) {
    let key = (root, provider.as_str().to_owned());
    let mut map = discovered().lock().unwrap_or_else(|p| p.into_inner());
    map.insert(key, Arc::new(boot));
}

pub struct RecordedTurn<'a> {
    pub channel_id: u64,
    pub turn_id: Option<u64>,
    pub turn_nonce: Option<&'a str>,
    pub execution_nonce: Option<&'a str>,
    pub recorded: bool,
}

pub fn verdict(root: &Path, provider: &ProviderKind, turn: RecordedTurn<'_>) -> RecordedVerdict {
    if *provider != ProviderKind::Antigravity {
        return RecordedVerdict::Existing;
    }
    let held = || {
        if turn.recorded {
            RecordedVerdict::Hold
        } else {
            RecordedVerdict::Existing
        }
    };
    let Some(nonce) = turn.execution_nonce else {
        return held();
    };
    let boot = match published(root, provider) {
        Some(boot) if !boot.failed => boot,
        _ => return RecordedVerdict::Hold,
    };
    let names = |execution: &Execution| execution.0 == turn.channel_id && execution.1 == nonce;
    if boot.preserved.iter().any(names) {
        #[cfg(unix)]
        if turn.recorded && !owns_journal(turn, nonce) {
            return RecordedVerdict::Hold;
        }
        RecordedVerdict::Preserve
    } else if boot.held.iter().any(names) {
        RecordedVerdict::Hold
    } else {
        held()
    }
}

#[cfg(unix)]
fn owns_journal(turn: RecordedTurn<'_>, execution: &str) -> bool {
    use crate::services::tui_o::store::agy_delivery::{TurnKey, holds_recorded};
    use std::num::NonZeroU64;

    let scope = || {
        Some((
            crate::config::runtime_root()?,
            TurnKey {
                destination: NonZeroU64::new(turn.channel_id)?,
                id: NonZeroU64::new(turn.turn_id?)?,
                nonce: turn.turn_nonce?.parse().ok()?,
            },
            uuid::Uuid::parse_str(execution).ok()?,
        ))
    };
    scope()
        .is_some_and(|(root, key, nonce)| holds_recorded(&root, key, nonce).is_ok_and(|held| held))
}

pub async fn discover_before_reap(
    root: PathBuf,
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<(), String> {
    if *provider != ProviderKind::Antigravity
        || published(&root, provider).is_some_and(|boot| !boot.failed)
    {
        return Ok(());
    }
    match discover(pool, provider).await {
        Ok(boot) => {
            #[cfg(unix)]
            if pool.is_some()
                && let Some(runtime_root) = crate::config::runtime_root()
            {
                super::record_custody_scan(
                    &runtime_root,
                    boot.preserved
                        .iter()
                        .chain(&boot.held)
                        .map(|execution| execution.0),
                );
            }
            publish(root, provider, boot);
            Ok(())
        }
        Err(error) => {
            let failed = RecordedBoot {
                failed: true,
                ..RecordedBoot::default()
            };
            publish(root, provider, failed);
            Err(error)
        }
    }
}

async fn discover(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<RecordedBoot, String> {
    let records = local_records(pool, provider).await?;
    tokio::task::spawn_blocking(move || classify(records))
        .await
        .map_err(|error| format!("recorded ACP discovery: {error}"))
}

async fn local_records(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<Vec<HostedExecution>, String> {
    let node = crate::config::session_hosts::local_node();
    let runtime = crate::config::runtime_root().map(|root| root.display().to_string());
    let local = |record: &HostedExecution| {
        record.state == HostedState::Bound
            && node.as_deref() == Some(record.owner.owner_node.as_str())
            && runtime.as_deref() == Some(record.owner.runtime_root.as_str())
    };
    Ok(session_rows(pool, provider)
        .await?
        .iter()
        .filter_map(|(identity, raw)| herdr_execution(Some(raw), identity))
        .filter(local)
        .collect())
}

async fn session_rows(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<Vec<SessionRow>, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(rows) = test_rows::take() {
        return rows;
    }
    let Some(pool) = pool else {
        return Ok(Vec::new());
    };
    type Raw = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Value,
    );
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT provider, identity_kind, discord_token_hash, channel_id, hosted_execution
           FROM sessions
          WHERE provider = $1 AND hosted_execution->>'state' = 'bound'
            AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL",
    )
    .bind(provider.as_str())
    .fetch_all(pool)
    .await
    .map_err(|error| format!("recorded ACP discovery: {error}"))?;
    let rows = rows.into_iter();
    Ok(rows
        .map(|(p, kind, token, channel, raw)| ([p, kind, token, channel], raw))
        .collect())
}

#[cfg(unix)]
fn relay_source(record: &HostedExecution) -> Option<(u64, uuid::Uuid, PathBuf)> {
    let (log, dir) = record
        .source_ref
        .initial_source
        .as_deref()?
        .split_once(':')?;
    let dir = PathBuf::from(dir);
    let destination = record.owner.channel_id.parse().ok()?;
    Some((
        destination,
        uuid::Uuid::parse_str(log).ok()?,
        dir.is_absolute().then_some(dir)?,
    ))
}

#[cfg(unix)]
fn classify(records: Vec<HostedExecution>) -> RecordedBoot {
    use crate::services::agy_acp::relay::Prefix;
    use std::io::ErrorKind::{InvalidData, NotFound};
    let mut boot = RecordedBoot::default();
    for record in records {
        let Some((destination, log_id, dir)) = relay_source(&record) else {
            continue;
        };
        let nonce = record.execution_nonce.clone();
        match Prefix::header(&dir, log_id) {
            Ok(header)
                if header.log_id == log_id
                    && header.destination == destination
                    && uuid::Uuid::parse_str(&nonce).ok() == Some(header.execution_nonce)
                    && header.owner_node.as_deref() == Some(record.owner.owner_node.as_str()) =>
            {
                let live = recover(&record);
                tracing::info!(destination, %nonce, %log_id, ?live, "recorded ACP execution kept before boot reap");
                boot.preserved.push((destination, nonce));
            }
            Ok(_) => {}
            Err(error) if matches!(error.kind(), NotFound | InvalidData) => {}
            Err(error) => {
                tracing::warn!(destination, %nonce, %error, "recorded ACP journal unreadable; row held");
                boot.held.push((destination, nonce));
            }
        }
    }
    boot
}

#[cfg(not(unix))]
fn classify(records: Vec<HostedExecution>) -> RecordedBoot {
    drop(records);
    RecordedBoot::default()
}

#[cfg(unix)]
fn recover(record: &HostedExecution) -> Option<crate::services::session_host::HostRecovery> {
    use crate::services::session_host::{
        HerdrExecutionReader, HostRecover, NoHerdrEndpoint, SocketHerdrReader, host_for,
    };
    let kind = crate::services::session_host::model::HostKind::from_persisted(
        &record.location.as_ref()?.host,
    )?;
    let socket = SocketHerdrReader::of(record);
    let reader: &dyn HerdrExecutionReader = match &socket {
        Some(reader) => reader,
        None => &NoHerdrEndpoint,
    };
    Some(host_for(kind).recover(HostRecover::herdr(record, reader)))
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_rows {
    use super::SessionRow;
    use std::cell::RefCell;

    type Rows = Result<Vec<SessionRow>, String>;

    thread_local!(static ROWS: RefCell<Option<Rows>> = const { RefCell::new(None) });

    pub fn install(rows: Rows) {
        ROWS.set(Some(rows));
    }

    pub(super) fn take() -> Option<Rows> {
        ROWS.take()
    }
}

#[cfg(unix)]
pub struct RecoveryScope<'a> {
    pub inflight_root: &'a Path,
    pub root: &'a Path,
    pub pool: &'a sqlx::PgPool,
    pub provider: &'a ProviderKind,
    pub token_hash: &'a str,
}

#[cfg(unix)]
pub async fn recover_pending<P: super::LiveTransport + Send>(
    scope: RecoveryScope<'_>,
    connect: impl Future<Output = Option<P>> + Send,
    lease: &impl crate::services::tui_o::writer::DeliveryLease,
    projection: &(impl super::Projection + Sync),
) {
    use super::{finish_recorded, recover_custody, recovery::unsent_plans};
    use crate::services::tui_o::{cutover, ownership};

    let RecoveryScope {
        inflight_root,
        root,
        pool,
        provider,
        token_hash,
    } = scope;
    if published(inflight_root, provider).is_none_or(|boot| boot.failed) {
        return;
    }
    let Some(selection) = cutover::boot_snapshot() else {
        return;
    };
    let gate = ownership::gate(provider.as_str());
    let Some(epoch) = gate
        .current()
        .epoch()
        .filter(|_| !selection.agy_channels().is_empty())
    else {
        return;
    };
    let records = match local_records(Some(pool), provider).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "agy recorded rows could not be read");
            return;
        }
    };
    let mut connect = Some(connect);
    let mut transport = None;
    for record in records {
        let Some((channel, log_id, dir)) = relay_source(&record) else {
            continue;
        };
        if record.owner.discord_token_hash != token_hash || selection.agy_target(channel).is_none()
        {
            continue;
        }
        let Ok(nonce) = uuid::Uuid::parse_str(&record.execution_nonce) else {
            continue;
        };
        if super::idle_clear(root, channel, nonce) {
            continue;
        }
        let scope_root = root.to_owned();
        let candidate = tokio::task::spawn_blocking(move || {
            let within = dir
                .canonicalize()
                .ok()?
                .starts_with(scope_root.canonicalize().ok()?);
            let header = crate::services::agy_acp::relay::Prefix::header(&dir, log_id).ok()?;
            if !within
                || header.destination != channel
                || header.execution_nonce != nonce
                || header.owner_node.as_deref() != Some(record.owner.owner_node.as_str())
            {
                return None;
            }
            let host = recover(&record);
            Some((dir, header, host, record))
        })
        .await
        .ok()
        .flatten();
        let Some((dir, header, host, record)) = candidate else {
            continue;
        };
        let current = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions
              WHERE provider = $1 AND identity_kind = 'discord_channel' AND channel_id = $2
                AND discord_token_hash = $3 AND instance_id = $4 AND hosted_execution = $5)",
        )
        .bind(provider.as_str())
        .bind(&record.owner.channel_id)
        .bind(token_hash)
        .bind(&record.owner.owner_node)
        .bind(sqlx::types::Json(&record))
        .fetch_one(pool)
        .await;
        match current {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                tracing::warn!(channel, %error, "agy recovery execution could not be rechecked");
                continue;
            }
        }
        if let Some(connect) = connect.take() {
            transport = connect.await;
        }
        let Some(port) = transport.as_ref() else {
            return;
        };
        if let Err(error) = recover_custody(
            root,
            channel,
            (&dir, &header, host),
            &gate,
            port,
            lease,
            projection,
        )
        .await
        {
            tracing::warn!(channel, ?error, "agy delivery custody recovery held");
        }
    }
    let Some(node) = crate::config::session_hosts::local_node() else {
        return;
    };
    let channels: Result<Vec<String>, _> = sqlx::query_scalar(
        "SELECT s.channel_id FROM sessions s
          WHERE s.provider = $1 AND s.identity_kind = 'discord_channel'
            AND s.discord_token_hash = $2 AND s.channel_id IS NOT NULL
            AND (s.instance_id IS NULL OR s.instance_id = $3)
            AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id <> s.id
              AND other.provider = s.provider AND other.identity_kind = s.identity_kind
              AND other.channel_id = s.channel_id)",
    )
    .bind(provider.as_str())
    .bind(token_hash)
    .bind(node)
    .fetch_all(pool)
    .await;
    let channels = match channels {
        Ok(channels) => channels,
        Err(error) => {
            tracing::warn!(%error, "agy unsent custody owners could not be read");
            return;
        }
    };
    for channel in channels
        .into_iter()
        .filter_map(|value| value.parse::<u64>().ok())
    {
        if selection.agy_target(channel).is_none()
            || crate::services::turn_host::recorded_endpoint(channel).is_none()
        {
            continue;
        }
        let plans = match unsent_plans(root, channel) {
            Ok(plans) => plans,
            Err(error) => {
                tracing::warn!(channel, ?error, "agy unsent custody could not be read");
                continue;
            }
        };
        if plans.is_empty() {
            continue;
        }
        if let Some(connect) = connect.take() {
            transport = connect.await;
        }
        let Some(port) = transport.as_ref() else {
            return;
        };
        for plan in plans {
            if let Err(error) =
                finish_recorded(root, &gate, epoch, &plan, port, lease, projection).await
            {
                tracing::warn!(channel, ?error, "agy unsent custody settlement held");
            }
        }
    }
}
