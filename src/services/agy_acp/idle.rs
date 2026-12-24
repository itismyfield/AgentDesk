use std::io;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use super::relay::{self, Header, Prefix};

#[derive(Debug, PartialEq, Eq)]
pub enum IdleRelay {
    Sealed,
    Retiring,
    Pending,
}

#[derive(Clone, Copy)]
pub enum RelayRetirement {
    IdleLimit,
    Quiet,
}

struct IdleScope {
    root: PathBuf,
    source: String,
    channel: u64,
    owner: String,
    nonce: Uuid,
}

impl IdleScope {
    fn inspect(self) -> io::Result<(PathBuf, Header, Prefix, u64)> {
        let invalid =
            || io::Error::new(io::ErrorKind::InvalidData, "recorded ACP identity changed");
        let (id, dir) = self.source.split_once(':').ok_or_else(invalid)?;
        let id = Uuid::parse_str(id).map_err(|_| invalid())?;
        let requested = Path::new(dir);
        let dir = requested.canonicalize()?;
        if !requested.is_absolute()
            || std::fs::symlink_metadata(requested)?
                .file_type()
                .is_symlink()
            || !dir.starts_with(self.root.canonicalize()?)
        {
            return Err(invalid());
        }
        let header = Prefix::header(&dir, id)?;
        if header.destination != self.channel
            || header.execution_nonce != self.nonce
            || header.owner_node.as_deref() != Some(self.owner.as_str())
        {
            return Err(invalid());
        }
        let mut prefix = Prefix::open(&dir, &header)?;
        let end = prefix.durable_end()?;
        Ok((dir, header, prefix, end))
    }
}

pub async fn poll_idle_relay(
    root: &Path,
    source: &str,
    channel: u64,
    owner: &str,
    nonce: Uuid,
    retirement: RelayRetirement,
) -> io::Result<IdleRelay> {
    let scope = IdleScope {
        root: root.to_owned(),
        source: source.into(),
        channel,
        owner: owner.into(),
        nonce,
    };
    let (dir, header, prefix, end) = tokio::task::spawn_blocking(move || scope.inspect()).await??;
    let asked = match retirement {
        RelayRetirement::IdleLimit => relay::retire_idle(&dir, header, end).await,
        RelayRetirement::Quiet => relay::retire_quiet(&dir, header, end).await,
    };
    match asked {
        Ok(true) => Ok(IdleRelay::Retiring),
        Ok(false) => Ok(IdleRelay::Pending),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            let sealed =
                tokio::task::spawn_blocking(move || relay::sealed_quiet(prefix, end)).await??;
            Ok(if sealed {
                IdleRelay::Sealed
            } else {
                IdleRelay::Pending
            })
        }
        Err(error) => Err(error),
    }
}
