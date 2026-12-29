use super::OwnerIdentity;
use crate::db::channel_custody_lock;
use crate::db::dispatched_sessions::hosted_execution::external;
use serde_json::Value;
use sqlx::{Postgres, Transaction};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("native binding cannot be verified: {0:?}")]
    Native(crate::services::tui_o::ownership::execution::NativeRefFailure),
    #[error(transparent)]
    Storage(#[from] sqlx::Error),
}

pub(crate) async fn adopt_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    id: &OwnerIdentity,
    local: &str,
    session_key: &str,
    binding: &Value,
) -> Result<bool, Error> {
    let channel = id.raw_channel_id().parse().map_err(|_| {
        Error::Native(crate::services::tui_o::ownership::execution::NativeRefFailure::Malformed)
    })?;
    crate::services::tui_o::ownership::execution::validate_local(
        id.provider(),
        channel,
        local,
        binding,
    )
    .map_err(Error::Native)?;
    channel_custody_lock::lock(tx, id).await?;
    external::lock_thread_claim(tx, id.raw_channel_id()).await?;
    if external::thread_is_external_pg(&mut **tx, id.raw_channel_id()).await? {
        return Ok(false);
    }
    let sessions: Vec<(String, String)> = sqlx::query_as("SELECT session_key,instance_id FROM sessions WHERE LOWER(BTRIM(provider))=$1 AND channel_id=$2 AND COALESCE(LOWER(BTRIM(status)),'') NOT IN ('disconnected','aborted') ORDER BY id FOR UPDATE")
        .bind(id.provider()).bind(id.raw_channel_id()).fetch_all(&mut **tx).await?;
    let [(locator, instance)] = sessions.as_slice() else {
        return Ok(false);
    };
    if locator != session_key
        || instance != local
        || !binding["owner"]
            .as_str()
            .is_some_and(|owner| locator.ends_with(&format!(":{owner}")))
    {
        return Ok(false);
    }
    Ok(super::insert_owner(tx, id, local, super::Acquisition::Existing(binding)).await? == 1)
}
