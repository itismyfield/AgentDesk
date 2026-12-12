use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, http_force::herdr_execution,
};
use crate::services::tui_o::store::agy_delivery::{JournalScan, PendingJournal, pending_journals};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::OnceCell;

type Execution = (u64, String);
type SessionRow = ([Option<String>; 4], Value);

#[derive(Debug, Default)]
struct RecordedBoot {
    hosted: OnceCell<HostedBoot>,
    journals: OnceCell<Mutex<JournalScan>>,
}

#[derive(Debug, Default)]
struct HostedBoot {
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

fn agy_boot() -> Option<Arc<RecordedBoot>> {
    published(&inflight_runtime_root()?, &ProviderKind::Antigravity)
}

async fn scan() -> Result<Mutex<JournalScan>, String> {
    let root = crate::config::runtime_root().ok_or("agy store root unavailable")?;
    tokio::task::spawn_blocking(move || pending_journals(&root))
        .await
        .map_err(|error| error.to_string())?
        .map(Mutex::new)
        .map_err(|error| format!("agy discovery: {error:?}"))
}

pub fn journal_work() -> bool {
    agy_boot().is_some_and(|boot| {
        boot.journals.get().is_none_or(|journals| {
            !journals
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending
                .is_empty()
        })
    })
}

pub fn recorded_journals() -> Vec<Arc<PendingJournal>> {
    agy_boot()
        .and_then(|boot| {
            boot.journals.get().map(|journals| {
                journals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending
                    .clone()
            })
        })
        .unwrap_or_default()
}

pub async fn refresh_journals() -> Result<Vec<Arc<PendingJournal>>, String> {
    if let Some(boot) = agy_boot() {
        boot.journals.get_or_try_init(scan).await?;
    }
    Ok(recorded_journals())
}

pub fn journal_completed(journal: &Arc<PendingJournal>) {
    if let Some(boot) = agy_boot()
        && let Some(journals) = boot.journals.get()
    {
        journals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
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
    if let Some(boot) = &boot {
        let Some(journals) = boot.journals.get() else {
            return RecordedVerdict::Hold;
        };
        let scan = journals.lock().unwrap_or_else(|e| e.into_inner());
        let identity = (row.channel_id, row.effective_finalizer_turn_id());
        if scan.held.contains(&identity) {
            return RecordedVerdict::Hold;
        }
        if scan.pending.iter().any(|item| {
            let key = item.lease.key;
            (key.destination.get(), key.id.get()) == identity
                && row
                    .turn_nonce
                    .as_deref()
                    .and_then(|value| uuid::Uuid::parse_str(value).ok())
                    == Some(key.nonce)
        }) {
            return RecordedVerdict::Preserve;
        }
    }
    let Some(nonce) = row.hosted_execution_nonce.as_deref() else {
        return RecordedVerdict::Existing;
    };
    let Some(boot) = boot.as_ref().and_then(|boot| boot.hosted.get()) else {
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
    if *provider != ProviderKind::Antigravity {
        return Ok(());
    }
    let boot = discovered()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry((root, provider.as_str().to_owned()))
        .or_default()
        .clone();
    let (journals, hosted) = tokio::join!(
        boot.journals.get_or_try_init(scan),
        boot.hosted
            .get_or_try_init(|| discover_hosted(pool, provider))
    );
    journals?;
    hosted?;
    Ok(())
}

async fn discover_hosted(
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
) -> Result<HostedBoot, String> {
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
    tokio::task::spawn_blocking(move || classify(records))
        .await
        .map_err(|error| format!("recorded ACP discovery: {error}"))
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
fn classify(records: Vec<HostedExecution>) -> HostedBoot {
    use crate::services::agy_acp::relay::Prefix;
    use std::io::ErrorKind::{InvalidData, NotFound};
    let mut boot = HostedBoot::default();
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
fn classify(_records: Vec<HostedExecution>) -> HostedBoot {
    HostedBoot::default()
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
