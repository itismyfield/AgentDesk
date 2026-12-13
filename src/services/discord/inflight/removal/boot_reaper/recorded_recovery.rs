use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedState, http_force::herdr_execution,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

type Execution = (u64, String, String);
type SessionRow = ([Option<String>; 4], Value);

#[derive(Debug, Default)]
struct RecordedBoot {
    preserved: Vec<Execution>,
    held: Vec<Execution>,
    failed: bool,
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

pub(in super::super) fn verdict(
    root: &Path,
    provider: &ProviderKind,
    row: &InflightTurnState,
) -> RecordedVerdict {
    if *provider != ProviderKind::Antigravity {
        return RecordedVerdict::Existing;
    }
    let held = || {
        if row.agy_recorded_output {
            RecordedVerdict::Hold
        } else {
            RecordedVerdict::Existing
        }
    };
    let Some(nonce) = row.hosted_execution_nonce.as_deref() else {
        return held();
    };
    let boot = match published(root, provider) {
        Some(boot) if !boot.failed => boot,
        _ => return RecordedVerdict::Hold,
    };
    let names = |execution: &Execution| execution.0 == row.channel_id && execution.1 == nonce;
    if boot.preserved.iter().any(names) {
        #[cfg(unix)]
        if row.agy_recorded_output && !owns_journal(row, nonce) {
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
fn owns_journal(row: &InflightTurnState, execution: &str) -> bool {
    use crate::services::tui_o::store::agy_delivery::{TurnKey, holds_recorded};
    use std::num::NonZeroU64;

    let scope = || {
        Some((
            crate::config::runtime_root()?,
            TurnKey {
                destination: NonZeroU64::new(row.channel_id)?,
                id: NonZeroU64::new(row.effective_finalizer_turn_id())?,
                nonce: row.turn_nonce.as_deref()?.parse().ok()?,
            },
            uuid::Uuid::parse_str(execution).ok()?,
        ))
    };
    scope()
        .is_some_and(|(root, key, nonce)| holds_recorded(&root, key, nonce).is_ok_and(|held| held))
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

pub(super) async fn discover_before_reap(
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
            #[cfg(unix)]
            if pool.is_some()
                && let Some(runtime_root) = crate::config::runtime_root()
            {
                crate::services::tui_o::writer::agy_delivery::record_custody_scan(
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
                boot.preserved
                    .push((destination, nonce, record.owner.discord_token_hash));
            }
            Ok(_) => {}
            Err(error) if matches!(error.kind(), NotFound | InvalidData) => {}
            Err(error) => {
                tracing::warn!(destination, %nonce, %error, "recorded ACP journal unreadable; row held");
                boot.held
                    .push((destination, nonce, record.owner.discord_token_hash));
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

#[cfg(unix)]
pub(in crate::services::discord) async fn recover_pending(
    http: &std::sync::Arc<crate::services::discord::serenity::Http>,
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
) {
    use crate::services::discord::outbound::o_writer_io::{
        ChannelLeases, GatewayPort, agy::AgyProjection,
    };
    use crate::services::tui_o::{ownership, writer::agy_delivery::recover_custody};

    let provider = &shared.provider;
    if *provider != ProviderKind::Antigravity
        || !shared
            .restart
            .reconcile_done
            .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let (Some(inflight_root), Some(root), Some(pool)) = (
        inflight_runtime_root(),
        crate::config::runtime_root(),
        shared.pg_pool.as_ref(),
    ) else {
        return;
    };
    if published(&inflight_root, provider).is_none_or(|boot| boot.failed) {
        return;
    }
    let Some(selection) = crate::services::tui_o::cutover::boot_snapshot() else {
        return;
    };
    let gate = ownership::gate(provider.as_str());
    if gate.current().epoch().is_none() || selection.agy_channels().is_empty() {
        return;
    }
    let records = match local_records(Some(pool), provider).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "agy recorded rows could not be read");
            return;
        }
    };
    let lease = ChannelLeases::from_shared(shared.clone());
    let projection = AgyProjection(shared.clone());
    let mut transport = None;
    for record in records {
        let Some((channel, log_id, dir)) = relay_source(&record) else {
            continue;
        };
        if record.owner.discord_token_hash != shared.token_hash
            || selection.agy_target(channel).is_none()
        {
            continue;
        }
        let Ok(nonce) = uuid::Uuid::parse_str(&record.execution_nonce) else {
            continue;
        };
        if crate::services::tui_o::writer::agy_delivery::idle_clear(&root, channel, nonce) {
            continue;
        }
        let scope_root = root.clone();
        let owner = record.owner.owner_node;
        let candidate = tokio::task::spawn_blocking(move || {
            let within = dir
                .canonicalize()
                .ok()?
                .starts_with(scope_root.canonicalize().ok()?);
            let header = crate::services::agy_acp::relay::Prefix::header(&dir, log_id).ok()?;
            (within
                && header.destination == channel
                && header.execution_nonce == nonce
                && header.owner_node.as_deref() == Some(owner.as_str()))
            .then_some((dir, header))
        })
        .await
        .ok()
        .flatten();
        let Some((dir, header)) = candidate else {
            continue;
        };
        if transport.is_none() {
            let Ok(Ok(bot)) =
                tokio::time::timeout(std::time::Duration::from_secs(5), http.get_current_user())
                    .await
            else {
                return;
            };
            transport = Some(
                GatewayPort::new(http.clone(), bot.id.get()).with_owner_scope(
                    crate::services::cluster::intake_router_hook::owner_record::output::Scope {
                        pool: pool.clone(),
                        provider: provider.as_str().to_owned(),
                    },
                ),
            );
        }
        let Some(port) = transport.as_ref() else {
            return;
        };
        if let Err(error) = recover_custody(
            &root,
            channel,
            (&dir, &header),
            &gate,
            port,
            &lease,
            &projection,
        )
        .await
        {
            tracing::warn!(channel, ?error, "agy delivery custody recovery held");
        }
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    #[test]
    fn recorded_publish_handoff_does_not_restore_legacy_before_relay_exists() {
        let root = tempfile::tempdir().unwrap();
        let provider = ProviderKind::Antigravity;
        let mut row = InflightTurnState::new(
            provider.clone(),
            42,
            None,
            31,
            55,
            0,
            "original".into(),
            None,
            None,
            None,
            None,
            0,
        );
        publish(root.path().into(), &provider, RecordedBoot::default());
        assert_eq!(
            verdict(root.path(), &provider, &row),
            RecordedVerdict::Existing
        );

        row.agy_recorded_output = true;
        row.hosted_execution_nonce = Some(uuid::Uuid::new_v4().simple().to_string());
        assert_eq!(verdict(root.path(), &provider, &row), RecordedVerdict::Hold);
        row.hosted_execution_nonce = None;
        assert_eq!(verdict(root.path(), &provider, &row), RecordedVerdict::Hold);
        assert_eq!(
            verdict(root.path(), &ProviderKind::Claude, &row),
            RecordedVerdict::Existing
        );
    }
}
