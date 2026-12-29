use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use uuid::Uuid;

use super::relay::{self, Header, Prefix};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;

const POLL: Duration = Duration::from_millis(200);
const CLOSE_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
pub enum IdleRelay {
    Sealed,
    Retiring,
    Pending,
}

fn inspect(record: &HostedExecution) -> io::Result<Option<(PathBuf, Header, Prefix, u64)>> {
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

async fn poll(record: &HostedExecution, idle: bool) -> io::Result<IdleRelay> {
    let scope = record.clone();
    let read = tokio::task::spawn_blocking(move || inspect(&scope)).await??;
    let Some((dir, header, mut prefix, end)) = read else {
        return Ok(match idle {
            true => IdleRelay::Pending,
            false => IdleRelay::Sealed,
        });
    };
    let channel = header.destination;
    let asked = match idle {
        true => relay::retire_idle(&dir, header, end).await,
        false => relay::close(&dir, header).await,
    };
    let ended = match asked {
        Ok(true) => return Ok(IdleRelay::Retiring),
        Ok(false) => false,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            tokio::task::spawn_blocking(move || {
                let end = prefix.durable_end()?;
                match idle {
                    true => relay::sealed_quiet(prefix, end),
                    false => relay::ended((&dir, channel), prefix, end),
                }
            })
            .await??
        }
        Err(error) => return Err(error),
    };
    Ok(match ended {
        true => IdleRelay::Sealed,
        false => IdleRelay::Pending,
    })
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

pub async fn leave_quiet(record: &HostedExecution) -> io::Result<bool> {
    let scope = record.clone();
    match tokio::task::spawn_blocking(move || inspect(&scope)).await?? {
        Some((dir, header, _, end)) => relay::retire_quiet(&dir, header, end).await,
        None => Ok(false),
    }
}

pub async fn close_relay(record: &HostedExecution) -> io::Result<bool> {
    match tokio::time::timeout(CLOSE_LIMIT, end_relay(record, false)).await {
        Ok(relay) => Ok(relay? == IdleRelay::Sealed),
        Err(_) => Ok(false),
    }
}
