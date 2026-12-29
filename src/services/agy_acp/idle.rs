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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Retirement {
    Expired,
    Quiet,
    Close,
}

async fn poll(record: &HostedExecution, mode: Retirement) -> io::Result<IdleRelay> {
    let scope = record.clone();
    let (read, exited) = tokio::task::spawn_blocking(move || {
        let exited = mode == Retirement::Quiet
            && scope.direct
            && crate::services::session_host::registry::agy_process_ended(&scope);
        inspect(&scope).map(|read| (read, exited))
    })
    .await??;
    let Some((dir, header, mut prefix, end)) = read else {
        return Ok(if mode == Retirement::Close {
            IdleRelay::Sealed
        } else {
            IdleRelay::Pending
        });
    };
    let channel = header.destination;
    let asked = match mode {
        Retirement::Quiet if exited => Ok(false),
        Retirement::Quiet => relay::retire_quiet(&dir, header, end).await,
        Retirement::Expired => relay::retire_idle(&dir, header, end).await,
        Retirement::Close => relay::close(&dir, header).await,
    };
    let ended = match asked {
        Ok(true) => return Ok(IdleRelay::Retiring),
        Err(error)
            if !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(error);
        }
        Ok(false) if !exited => false,
        _ => {
            tokio::task::spawn_blocking(move || {
                let end = prefix.durable_end()?;
                match mode {
                    Retirement::Close => relay::ended((&dir, channel), prefix, end),
                    _ => relay::sealed_quiet(prefix, end),
                }
            })
            .await??
        }
    };
    Ok(match ended {
        true => IdleRelay::Sealed,
        false => IdleRelay::Pending,
    })
}

pub async fn end_relay(record: &HostedExecution, mut mode: Retirement) -> io::Result<IdleRelay> {
    loop {
        let relay = match poll(record, mode).await {
            Err(error) if error.kind() != io::ErrorKind::TimedOut => {
                tokio::time::sleep(POLL).await;
                poll(record, mode).await?
            }
            relay => relay?,
        };
        if relay != IdleRelay::Retiring {
            return Ok(relay);
        }
        if mode == Retirement::Quiet {
            mode = Retirement::Expired;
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
    match tokio::time::timeout(CLOSE_LIMIT, end_relay(record, Retirement::Close)).await {
        Ok(relay) => Ok(relay? == IdleRelay::Sealed),
        Err(_) => Ok(false),
    }
}
