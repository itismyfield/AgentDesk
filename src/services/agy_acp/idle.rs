use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;

use super::dialect::Dialect;
use super::relay::{self, Header, Prefix, Record};
use super::wire;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;

const POLL: Duration = Duration::from_millis(200);
const CLOSE_LIMIT: Duration = Duration::from_secs(30);
const LEAVE_LIMIT: Duration = Duration::from_secs(6);

#[derive(Debug, PartialEq, Eq)]
pub enum IdleRelay {
    Sealed,
    Retiring,
    Pending,
}

type Inspected = Option<(PathBuf, Header, Prefix, u64)>;

async fn inspect(record: &HostedExecution) -> io::Result<Inspected> {
    let scope = record.clone();
    tokio::task::spawn_blocking(move || read(&scope)).await?
}

fn read(record: &HostedExecution) -> io::Result<Inspected> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "recorded ACP identity changed");
    let (owner, source) = (&record.owner, &record.source_ref.initial_source);
    let (id, dir) =
        (source.as_deref().and_then(|source| source.split_once(':'))).ok_or_else(invalid)?;
    let id = Uuid::parse_str(id).map_err(|_| invalid())?;
    let nonce = Uuid::parse_str(&record.execution_nonce).map_err(|_| invalid())?;
    let requested = Path::new(dir);
    if !requested.is_absolute() {
        return Err(invalid());
    }
    let found = match std::fs::symlink_metadata(requested) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        found => found?,
    };
    let dir = requested.canonicalize()?;
    if found.file_type().is_symlink()
        || !dir.starts_with(Path::new(&owner.runtime_root).canonicalize()?)
    {
        return Err(invalid());
    }
    let header = Prefix::header(&dir, id)?;
    if header.destination.to_string() != owner.channel_id
        || header.execution_nonce != nonce
        || header.owner_node.as_deref() != Some(owner.owner_node.as_str())
    {
        return Err(invalid());
    }
    let mut prefix = Prefix::open(&dir, &header)?;
    let end = prefix.durable_end()?;
    Ok(Some((dir, header, prefix, end)))
}

fn gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

async fn poll(record: &HostedExecution, idle: bool) -> io::Result<IdleRelay> {
    use IdleRelay::*;
    let Some((dir, header, mut prefix, end)) = inspect(record).await? else {
        return Ok(if idle { Pending } else { Sealed });
    };
    let channel = header.destination;
    let asked = match idle {
        true => relay::retire_idle(&dir, header, end).await,
        false => relay::close(&dir, header).await,
    };
    match asked {
        Ok(true) => Ok(Retiring),
        Ok(false) => Ok(Pending),
        Err(error) if gone(&error) => {
            let agy = record.owner.provider == Dialect::Agy.id();
            let ended = tokio::task::spawn_blocking(move || {
                let end = prefix.durable_end()?;
                match idle {
                    true => relay::sealed_quiet(prefix, end),
                    false => relay::ended((&dir, channel, agy), prefix, end),
                }
            })
            .await??;
            Ok(if ended { Sealed } else { Pending })
        }
        Err(error) => Err(error),
    }
}

pub async fn end_relay(record: &HostedExecution, idle: bool) -> io::Result<IdleRelay> {
    loop {
        let relay = match poll(record, idle).await {
            Err(error) if error.kind() != io::ErrorKind::TimedOut => {
                tokio::time::sleep(POLL).await;
                poll(record, idle).await?
            }
            relay => relay?,
        };
        if relay != IdleRelay::Retiring {
            return Ok(relay);
        }
        tokio::time::sleep(POLL).await;
    }
}

pub async fn holds_background(record: &HostedExecution) -> io::Result<bool> {
    let scope = record.clone();
    tokio::task::spawn_blocking(move || {
        read(&scope)?.map_or(Ok(false), |(dir, _, prefix, end)| {
            relay::background(&dir, prefix, end)
        })
    })
    .await?
}

pub async fn can_leave_quiet(record: &HostedExecution) -> io::Result<bool> {
    match inspect(record).await? {
        Some((dir, header, _, end)) => relay::check_quiet(&dir, header, end).await,
        None => Ok(false),
    }
}

pub async fn leave_quiet(record: &HostedExecution) -> io::Result<bool> {
    match inspect(record).await? {
        Some((dir, header, _, end)) => relay::retire_quiet(&dir, header, end).await,
        None => Ok(false),
    }
}

fn promised(prefix: &mut Prefix, end: u64) -> io::Result<Option<serde_json::Value>> {
    while let Some(entry) = prefix.next_until(end)? {
        let Record::Accepted { action, .. } = entry.record else {
            continue;
        };
        let mut sent: serde_json::Value = serde_json::from_slice(&action.raw)?;
        if sent["method"] == "initialize" {
            return Ok(Some(sent["params"]["clientCapabilities"].take()));
        }
    }
    Ok(None)
}

pub struct Outdated {
    pub relay: (PathBuf, Header),
    end: u64,
}

pub async fn outdated_rest(record: &HostedExecution) -> io::Result<Option<Outdated>> {
    let (Some(dialect), Some((dir, header, mut prefix, end))) = (
        Dialect::named(&record.owner.provider),
        inspect(record).await?,
    ) else {
        return Ok(None);
    };
    let sent = tokio::task::spawn_blocking(move || promised(&mut prefix, end)).await??;
    let current = dialect.declare(wire::initialize_params());
    if sent.is_none_or(|sent| {
        !wire::announces(&sent, "asyncTasks") || sent == current["clientCapabilities"]
    }) {
        return Ok(None);
    }
    let quiet = relay::check_quiet(&dir, header.clone(), end).await;
    if !quiet.or_else(|error| gone(&error).then_some(true).ok_or(error))? {
        return Ok(None);
    }
    let relay = (dir, header);
    let rests = move || {
        let prefix = Prefix::open(&relay.0, &relay.1)?;
        let rests = relay::at_rest(prefix, end)?;
        Ok(rests.then_some(Outdated { relay, end }))
    };
    tokio::task::spawn_blocking(rests).await?
}

pub async fn leave_outdated(Outdated { relay, end }: Outdated) -> io::Result<bool> {
    let (dir, header) = relay;
    let left = tokio::time::timeout(LEAVE_LIMIT, relay::retire_quiet(&dir, header, end)).await?;
    left.or_else(|error| gone(&error).then_some(true).ok_or(error))
}

pub async fn close_relay(record: &HostedExecution) -> io::Result<bool> {
    match tokio::time::timeout(CLOSE_LIMIT, end_relay(record, false)).await {
        Ok(relay) => Ok(relay? == IdleRelay::Sealed),
        Err(_) => Ok(false),
    }
}
