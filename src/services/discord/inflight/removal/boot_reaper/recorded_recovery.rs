use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, http_force::herdr_execution,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

type Execution = (u64, String);
type SessionRow = ([Option<String>; 4], Value);

#[derive(Debug, Default)]
struct RecordedBoot {
    preserved: Vec<Execution>,
    held: Vec<Execution>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum RecordedVerdict {
    Preserve,
    Hold,
    Existing,
}

fn discovered() -> &'static Mutex<HashMap<(PathBuf, String), Arc<RecordedBoot>>> {
    static DISCOVERED: OnceLock<Mutex<HashMap<(PathBuf, String), Arc<RecordedBoot>>>> =
        OnceLock::new();
    DISCOVERED.get_or_init(Default::default)
}

fn published(root: &Path, provider: &ProviderKind) -> Option<Arc<RecordedBoot>> {
    let key = (root.to_path_buf(), provider.as_str().to_owned());
    let map = discovered().lock().unwrap_or_else(|p| p.into_inner());
    map.get(&key).cloned()
}

pub(in super::super) fn verdict(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> RecordedVerdict {
    let Some(nonce) = row.hosted_execution_nonce.as_deref() else {
        return RecordedVerdict::Existing;
    };
    let Some(boot) = published(root, provider) else {
        return RecordedVerdict::Existing;
    };
    let names = |execution: &Execution| execution.0 == row.channel_id && execution.1 == nonce;
    if boot.preserved.iter().any(names) {
        RecordedVerdict::Preserve
    } else if boot.held.iter().any(names) {
        RecordedVerdict::Hold
    } else {
        RecordedVerdict::Existing
    }
}

pub(in super::super) fn keeps(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> bool {
    verdict(root, provider, row) != RecordedVerdict::Existing
}

pub(super) async fn discover_before_reap(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<(), String> {
    let Some(root) = inflight_runtime_root() else {
        return Ok(());
    };
    if published(&root, provider).is_some() {
        return Ok(());
    }
    let node = crate::config::session_hosts::local_node();
    let runtime = crate::config::runtime_root().map(|root| root.display().to_string());
    let local = |record: &HostedExecution| {
        record.state == HostedState::Bound
            && node.as_deref() == Some(record.owner.owner_node.as_str())
            && runtime.as_deref() == Some(record.owner.runtime_root.as_str())
    };
    let records: Vec<HostedExecution> = session_rows(pool, provider)
        .await?
        .iter()
        .filter_map(|(identity, raw)| herdr_execution(Some(raw), identity))
        .filter(local)
        .collect();
    let boot = tokio::task::spawn_blocking(move || classify(records))
        .await
        .map_err(|error| format!("recorded ACP discovery: {error}"))?;
    let key = (root, provider.as_str().to_owned());
    let mut map = discovered().lock().unwrap_or_else(|p| p.into_inner());
    map.entry(key).or_insert_with(|| Arc::new(boot));
    Ok(())
}

async fn session_rows(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<Vec<SessionRow>, String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(rows) = test_rows::take() {
        return Ok(rows);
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
fn classify(_records: Vec<HostedExecution>) -> RecordedBoot {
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
pub(in crate::services::discord::inflight) mod test_rows {
    use super::SessionRow;
    use std::cell::RefCell;

    thread_local!(static ROWS: RefCell<Option<Vec<SessionRow>>> = const { RefCell::new(None) });

    pub(in crate::services::discord::inflight) fn install(rows: Vec<SessionRow>) {
        ROWS.set(Some(rows));
    }

    pub(super) fn take() -> Option<Vec<SessionRow>> {
        ROWS.take()
    }
}
