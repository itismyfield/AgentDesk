use std::time::Duration;

use sqlx::PgPool;

use super::herdr_registry;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedRecord, HostedState, list_local_herdr_rows_pg, lock_idle_workspace_channel,
};
use crate::services::herdr_launch::workspace_marker;

pub fn spawn(pool: PgPool, minutes: Option<u64>) {
    let (Some(node), Some(root), false) = (
        crate::config::session_hosts::local_node(),
        crate::config::runtime_root(),
        herdr_registry::registry().is_empty(),
    ) else {
        return;
    };
    let idle_for = Duration::from_secs(minutes.unwrap_or(60).saturating_mul(60));
    let root = root.display().to_string();
    crate::services::resident_loops::spawn_resident("herdr_idle_workspaces", async move {
        loop {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if let Err(error) = sweep(&pool, &node, &root, idle_for).await {
                tracing::warn!(%error, "Herdr idle workspace scan failed");
            }
        }
    });
}

async fn sweep(pool: &PgPool, node: &str, root: &str, idle_for: Duration) -> Result<(), String> {
    let rows = list_local_herdr_rows_pg(pool, node, &["pending", "bound", "retired"]).await?;
    let channels: std::collections::BTreeSet<_> = rows
        .into_iter()
        .filter_map(|row| match row.record {
            HostedRecord::Known(record) if record.owner.runtime_root == root => {
                Some(record.owner.channel_id)
            }
            _ => None,
        })
        .collect();
    for channel in channels {
        if let Err(error) = sweep_channel(pool, &channel, node, root, idle_for).await {
            tracing::debug!(%channel, %error, "Herdr idle workspace channel skipped");
        }
    }
    Ok(())
}

async fn sweep_channel(
    pool: &PgPool,
    channel: &str,
    node: &str,
    root: &str,
    idle_for: Duration,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let (rows, busy) = lock_idle_workspace_channel(&mut tx, channel).await?;
    let mut candidates = Vec::new();
    let mut current = Vec::new();
    for row in rows {
        let record = match row {
            HostedRecord::Legacy => continue,
            HostedRecord::Unknown(_) => return Ok(()),
            HostedRecord::Known(record) => record,
        };
        let Some(location) = &record.location else {
            if record.state == HostedState::Retired {
                continue;
            }
            return Ok(());
        };
        if location.execution_node != node {
            continue;
        }
        if record.state != HostedState::Retired {
            let label = workspace_marker(&record.owner.logical_key, &record.execution_nonce);
            current.push((location.pane_id.clone(), label));
        }
        if record.owner.runtime_root == root {
            candidates.push(record);
        }
    }
    if let Err(error) = tokio::task::spawn_blocking(move || {
        for record in &candidates {
            herdr_registry::registry().sweep_idle_channel(record, &current, busy, idle_for);
        }
    })
    .await
    {
        tracing::warn!(%channel, %error, "Herdr idle workspace scan interrupted");
    }
    tx.rollback().await
}
