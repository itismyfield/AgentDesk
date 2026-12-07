//! Local receipts survive a PostgreSQL outage after a hold has been released.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::services::discord::{SharedData, queue_io::retained_notice, runtime_store};
use crate::services::provider::ProviderKind;

use super::RETRY;

const STORE: &str = "discord_hold_bound_notices";

#[derive(Deserialize, Serialize)]
struct Receipt {
    channel: u64,
    message_id: u64,
    excerpt: String,
}

fn directory(shared: &SharedData, provider: &ProviderKind) -> Option<PathBuf> {
    Some(
        runtime_store::runtime_root()?
            .join(STORE)
            .join(provider.as_str())
            .join(&shared.token_hash),
    )
}

async fn deliver(pool: &sqlx::PgPool, provider: &str, path: &Path, receipt: &Receipt) {
    match retained_notice::hold_bound(
        pool,
        provider,
        receipt.channel,
        receipt.message_id,
        &receipt.excerpt,
        None,
    )
    .await
    {
        Ok(_) => match crate::runtime_layout::remove_file_if_present(path) {
            Ok(true) => runtime_store::sync_removed(path),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "hold bound notice receipt removal failed")
            }
        },
        Err(error) => tracing::warn!(
            channel_id = receipt.channel, message_id = receipt.message_id, %error,
            "hold bound notice enqueue failed"
        ),
    }
}

pub(super) struct Pending {
    path: PathBuf,
    receipt: Receipt,
    data: String,
}

impl Pending {
    pub(super) fn new(
        shared: &SharedData,
        provider: &ProviderKind,
        channel: u64,
        message_id: u64,
        text: &str,
    ) -> Result<Self, String> {
        let dir =
            directory(shared, provider).ok_or("hold bound notice runtime root unavailable")?;
        let receipt = Receipt {
            channel,
            message_id,
            excerpt: retained_notice::hold_bound_excerpt(text),
        };
        let data = serde_json::to_string(&receipt).map_err(|error| error.to_string())?;
        let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
        Ok(Self {
            path,
            receipt,
            data,
        })
    }

    pub(super) fn prepare(&self) -> Result<impl FnOnce() -> Result<(), String> + '_, String> {
        runtime_store::durable_publish::prepare_durable_publish(&self.path, &self.data)
    }

    pub(super) fn confirm(
        self,
        shared: &SharedData,
        provider: &ProviderKind,
        publication: Result<(), String>,
    ) {
        let published = match publication {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(path = %self.path.display(), %error, "hold bound notice receipt publish failed");
                false
            }
        };
        let pool = shared.pg_pool.clone();
        if published && pool.is_none() {
            return;
        }
        let provider = provider.as_str().to_owned();
        crate::services::discord::task_supervisor::spawn_observed(
            "hold_bound_notice",
            async move {
                if !published {
                    self.retry_persist().await;
                }
                if let Some(pool) = &pool {
                    deliver(pool, &provider, &self.path, &self.receipt).await;
                }
            },
        );
    }

    async fn retry_persist(&self) {
        while runtime_store::critical_publish(
            &self.path,
            &self.data,
            runtime_store::AtomicWriteContext::new(STORE),
        )
        .is_err()
        {
            tokio::time::sleep(RETRY).await;
        }
    }
}

async fn drain(pool: &sqlx::PgPool, provider: &str, dir: &Path) -> std::io::Result<()> {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let receipt = tokio::fs::read(&path).await.and_then(|data| {
            serde_json::from_slice::<Receipt>(&data).map_err(std::io::Error::from)
        });
        match receipt {
            Ok(receipt) => deliver(pool, provider, &path, &receipt).await,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "hold bound notice receipt read failed")
            }
        }
    }
    Ok(())
}

pub(in crate::services::discord) fn spawn_recovery(shared: &SharedData, provider: &ProviderKind) {
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return;
    }
    let (Some(pool), Some(dir)) = (shared.pg_pool.clone(), directory(shared, provider)) else {
        return;
    };
    let provider = provider.as_str().to_owned();
    crate::services::resident_loops::spawn_resident(
        format!("{provider}:hold_bound_notices"),
        async move {
            loop {
                if let Err(error) = drain(&pool, &provider, &dir).await {
                    tracing::warn!(path = %dir.display(), %error, "hold bound notice sweep failed");
                }
                tokio::time::sleep(RETRY).await;
            }
        },
    );
}
