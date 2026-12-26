use std::time::Duration;

use sqlx::PgPool;

use super::herdr_registry;
use crate::db::dispatched_sessions::hosted_execution::{
    HERDR_HOST, HostedRecord, HostedState, list_local_rows_pg, lock_idle_workspace_channel,
};
use crate::services::herdr_launch::{unplaced::candidate_label, workspace_marker};

pub fn spawn(pool: PgPool, node: Option<String>) {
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
            let idle_for = crate::config::session_hosts::idle_cleanup_threshold().idle_for();
            if let Err(error) = sweep(&pool, &node, &root, idle_for).await {
                tracing::warn!(%error, "Herdr idle workspace scan failed");
            }
        }
    });
}

async fn sweep(pool: &PgPool, node: &str, root: &str, idle_for: Duration) -> Result<(), String> {
    let rows =
        list_local_rows_pg(pool, node, &[HERDR_HOST], &["pending", "bound", "retired"]).await?;
    let listed = tokio::task::spawn_blocking(herdr_registry::listed_workspaces)
        .await
        .unwrap_or_default();
    let has_workspace = |key: &str| {
        listed
            .as_ref()
            .is_none_or(|all| all.iter().any(|w| candidate_label(key, &w.label)))
    };
    let channels: std::collections::BTreeSet<_> = rows
        .into_iter()
        .filter_map(|row| match row.record {
            HostedRecord::Known(record) if record.owner.runtime_root == root => {
                has_workspace(&record.owner.logical_key).then_some(record.owner.channel_id)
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

    async fn locked_after_sweep(pool: &PgPool) -> Vec<String> {
        let node = super::super::herdr_socket_rig_tests::NODE;
        sweep(pool, node, "/adk/runtime", Duration::ZERO)
            .await
            .unwrap();
        sqlx::query_scalar(
            "SELECT channel_id FROM sessions WHERE xmax::text <> '0' ORDER BY channel_id COLLATE \"C\"",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[test]
    fn sweep_locks_only_listed_workspaces_until_the_listing_is_unreadable() {
        use serde_json::json;

        use super::super::herdr::{model::HerdrEndpoint, policy::permit::grant_for_test};
        use super::super::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, SESSION, idle_terminal};
        use crate::db::dispatched_sessions::hosted_execution::test_support;
        use crate::services::herdr_launch::{HerdrLaunchEndpoint, HerdrLaunchHost};

        const NONCE: &str = "84680000000000000000000000000001";
        const THREAD: &str = "1234567891234567";
        let gone = ("8468", "AgentDesk-claude-gone".to_owned());
        let kept = (THREAD, format!("AgentDesk-claude-kept-t{THREAD}"));
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        let (_master, _slave, tty) = idle_terminal(hour_ago, hour_ago);
        let rig = HerdrRig::start();
        let workspace = |id: &str, label: &str| json!({"workspace_id": id, "label": label, "pane_count": 1, "tab_count": 1});
        let tab =
            |id: &str| json!({"workspace_id": id, "tab_id": id, "label": "1", "pane_count": 1});
        let pane = |id: &str| json!({"pane_id": id, "workspace_id": id, "tab_id": id, "revision": 1, "agent_status": "idle"});
        rig.answer("session.snapshot", json!({"type": "session_snapshot", "snapshot": {
            "version": "0.9.5", "protocol": 22,
            "workspaces": [workspace("idle", &workspace_marker(&kept.1, NONCE)), workspace("personal", "personal")],
            "tabs": [tab("idle"), tab("personal")], "panes": [pane("idle"), pane("personal")],
        }}));
        rig.answer("pane.process_info", json!({"type": "pane_process_info", "process_info": {
            "pane_id": "idle", "shell_pid": 10, "foreground_processes": [{"pid": 10}], "tty": tty,
        }}));
        let launch = HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        };
        let endpoint = HerdrEndpoint::new(NODE, KEY, rig.socket(), SESSION).unwrap();
        let _registry = rig.policy_registry_on_this_thread(endpoint, |host| {
            let witness = host.current_witness(&launch).unwrap();
            host.remember_grant(grant_for_test(&launch, NONCE, witness));
            host
        });
        let registry = herdr_registry::registry();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(move || {
                std::mem::forget(herdr_registry::force_shared_for_test(registry));
            })
            .build()
            .unwrap()
            .block_on(async {
                let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                for (channel, logical_key) in [&gone, &kept] {
                    let mut owner = test_support::owner(channel);
                    owner.logical_key = logical_key.clone();
                    owner.owner_node = NODE.into();
                    let mut record = test_support::record(&owner, NONCE, HostedState::Retired);
                    let location = record.location.as_mut().unwrap();
                    location.execution_node = NODE.into();
                    location.endpoint_config_key = KEY.into();
                    location.socket_addr = launch.socket_addr.clone();
                    location.named_session = SESSION.into();
                    test_support::insert_session(&pool, &record).await;
                }
                let listed = locked_after_sweep(&pool).await;
                assert_eq!(listed, [THREAD]);
                rig.answer("session.snapshot", json!({"type": "ok"}));
                let unreadable = locked_after_sweep(&pool).await;
                assert_eq!(unreadable, [THREAD, "8468"]);
                pool.close().await;
                db.drop().await;
            });
        let mut changes = rig.requests();
        changes.retain(|request| {
            let method = request["method"].as_str();
            !matches!(method, Some("session.snapshot" | "pane.process_info"))
        });
        let changed: Vec<_> = changes.iter().map(|request| &request["params"]).collect();
        let idle_only = json!({"workspace_id": "idle", "close_group": false});
        assert_eq!(changed, [&idle_only]);
    }
}
