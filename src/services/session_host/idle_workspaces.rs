use std::time::Duration;

use sqlx::PgPool;

use super::herdr_registry;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedRecord, HostedState, list_local_rows_pg, lock_idle_workspace_channel,
};
use crate::domain::host_observation::HostKind;
use crate::services::herdr_launch::workspace_marker;

pub fn spawn(pool: PgPool, node: Option<String>, idle_for: Duration) {
    let (Some(node), Some(root), false) = (
        node,
        crate::config::runtime_root(),
        herdr_registry::registry().is_empty(),
    ) else {
        return;
    };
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
    let rows = list_local_rows_pg(
        pool,
        node,
        &[HostKind::Herdr],
        &["pending", "bound", "retired"],
    )
    .await?;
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
    for (row, routine) in rows {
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
            candidates.push((record, workspace_idle_for(routine, idle_for)));
        }
    }
    tokio::task::spawn_blocking(move || {
        for (record, threshold) in &candidates {
            herdr_registry::registry().sweep_idle_channel(record, &current, busy, *threshold);
        }
    })
    .await
    .map_err(|error| sqlx::Error::Io(std::io::Error::other(error)))?;
    tx.rollback().await
}

fn workspace_idle_for(routine: bool, configured: Duration) -> Duration {
    if routine {
        Duration::from_secs(60 * 60)
    } else {
        configured
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_routine_workspaces_use_one_hour() {
        let hours = |count: u64| Duration::from_secs(count * 3600);
        for configured in [hours(6), hours(9)] {
            assert_eq!(workspace_idle_for(true, configured), hours(1));
            assert_eq!(workspace_idle_for(false, configured), configured);
        }
    }
}
