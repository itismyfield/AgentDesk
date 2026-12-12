use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, http_force::herdr_execution,
};
use crate::services::tui_o::store::agy_delivery::{PendingJournal, pending_journals};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

type Execution = (u64, String);
type SessionRow = ([Option<String>; 4], Value);

#[derive(Debug, Default)]
struct RecordedBoot {
    preserved: Vec<Execution>,
    held: Vec<Execution>,
    failed: bool,
    journals: Mutex<Vec<Arc<PendingJournal>>>,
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

fn publish(root: PathBuf, provider: &ProviderKind, boot: RecordedBoot) {
    let key = (root, provider.as_str().to_owned());
    let mut map = discovered().lock().unwrap_or_else(|p| p.into_inner());
    map.insert(key, Arc::new(boot));
}

pub fn recorded_journals() -> Vec<Arc<PendingJournal>> {
    let Some(boot) =
        inflight_runtime_root().and_then(|root| published(&root, &ProviderKind::Antigravity))
    else {
        return Vec::new();
    };
    boot.journals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn journal_completed(journal: &Arc<PendingJournal>) {
    if let Some(boot) =
        inflight_runtime_root().and_then(|root| published(&root, &ProviderKind::Antigravity))
    {
        boot.journals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|item| !Arc::ptr_eq(item, journal));
    }
}

pub(in super::super) fn verdict(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> RecordedVerdict {
    if *provider != ProviderKind::Antigravity {
        return RecordedVerdict::Existing;
    }
    let boot = published(root, provider);
    if boot.as_ref().is_some_and(|boot| {
        boot.journals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|item| {
                let key = item.lease.key;
                key.destination.get() == row.channel_id
                    && key.id.get() == row.effective_finalizer_turn_id()
                    && row
                        .turn_nonce
                        .as_deref()
                        .and_then(|value| uuid::Uuid::parse_str(value).ok())
                        == Some(key.nonce)
            })
    }) {
        return RecordedVerdict::Preserve;
    }
    let Some(nonce) = row.hosted_execution_nonce.as_deref() else {
        return RecordedVerdict::Existing;
    };
    let Some(boot) = boot.filter(|boot| !boot.failed) else {
        return RecordedVerdict::Hold;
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

pub(in crate::services::discord::inflight) fn mark_owed(
    path: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> Option<InflightTurnState> {
    let root = path.parent().and_then(Path::parent)?;
    if keeps(root, provider, row) {
        return None;
    }
    crate::services::discord::inflight::terminal_receipt_stamp::keep_owed_row_marked(path, row)
}

pub(in crate::services::discord) fn without_recorded(
    mut states: Vec<InflightTurnState>,
) -> Vec<InflightTurnState> {
    let Some(root) = inflight_runtime_root() else {
        return states;
    };
    states.retain(|row| {
        let provider = row.provider_kind();
        provider.is_none_or(|provider| !keeps(&root, &provider, row))
    });
    states
}

pub async fn discover_before_reap(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<(), String> {
    let Some(root) = inflight_runtime_root() else {
        return Ok(());
    };
    if *provider != ProviderKind::Antigravity
        || published(&root, provider).is_some_and(|boot| !boot.failed)
    {
        return Ok(());
    }
    match discover(pool, provider).await {
        Ok(boot) => {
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
    let root = crate::config::runtime_root().ok_or("agy store root unavailable")?;
    tokio::task::spawn_blocking(move || {
        let pending =
            pending_journals(&root).map_err(|error| format!("agy discovery: {error:?}"))?;
        let mut boot = classify(records);
        boot.journals = Mutex::new(pending.into_iter().map(Arc::new).collect());
        Ok(boot)
    })
    .await
    .map_err(|error| format!("recorded ACP discovery: {error}"))?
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

    type Rows = Result<Vec<SessionRow>, String>;

    thread_local!(static ROWS: RefCell<Option<Rows>> = const { RefCell::new(None) });

    pub(in crate::services::discord::inflight) fn install(rows: Rows) {
        ROWS.set(Some(rows));
    }

    pub(super) fn take() -> Option<Rows> {
        ROWS.take()
    }
}
