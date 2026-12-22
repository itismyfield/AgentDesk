use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
#[cfg(unix)]
use crate::services::platform::tmux::session_inventory::{Inventory, observe_inventory};
use crate::services::session_host::{HostKind, HostSessionRef, herdr_endpoints, host_for};
use sqlx::Row;

pub(super) async fn hosted_cwds(
    pool: &sqlx::PgPool,
) -> Result<Vec<(Option<String>, HostedLookup)>, sqlx::Error> {
    sqlx::query(
        "SELECT id, session_key, provider, identity_kind, discord_token_hash, channel_id,
                status, claude_session_id, raw_provider_session_id, hosted_execution, cwd
         FROM sessions WHERE hosted_execution IS NOT NULL",
    )
    .try_map(|row: sqlx::postgres::PgRow| {
        Ok((row.try_get("cwd")?, HostedLookup::from_session_row(&row)))
    })
    .fetch_all(pool)
    .await
}

pub(super) fn with_sessions(
    mut paths: HashSet<String>,
    rows: Vec<(Option<String>, HostedLookup)>,
) -> Option<HashSet<String>> {
    let node = crate::config::session_hosts::local_node();
    for (cwd, lookup) in rows {
        let HostedLookup::Found(observation) = lookup else {
            return None;
        };
        let HostedRecord::Known(record) = observation.record else {
            return None;
        };
        if record.state == HostedState::Retired {
            continue;
        }
        if let Some(location) = &record.location
            && node
                .as_deref()
                .is_none_or(|local| local == location.execution_node)
        {
            herdr_endpoints().view(&record)?;
        }
        if let Some(cwd) = cwd.filter(|path| !path.is_empty()) {
            keep(&mut paths, Path::new(&cwd))?;
        }
    }
    Some(paths)
}

pub(super) fn probe() -> Option<HashSet<String>> {
    let host = host_for(HostKind::Tmux);
    let query = |name: &str| host.current_working_dir(HostSessionRef::tmux(name)).ok()?;
    #[cfg(unix)]
    {
        let observed = observe_inventory(0);
        let paths = paths_from(&observed.inventory, query)?;
        observed.current().then_some(paths)
    }
    #[cfg(not(unix))]
    {
        let names = crate::services::session_host::TmuxHost
            .list_session_names()
            .ok()?;
        fold_pane_paths(&names, query)
    }
}

#[cfg(unix)]
pub(super) fn paths_from(
    inventory: &Inventory,
    query: impl Fn(&str) -> Option<PathBuf>,
) -> Option<HashSet<String>> {
    let sessions = match inventory {
        Inventory::Sessions(sessions) => sessions.as_slice(),
        Inventory::Empty(_) => &[],
        Inventory::ProbeFailed(_) => return None,
    };
    fold_pane_paths(sessions, query)
}

pub(super) fn fold_pane_paths(
    sessions: &[String],
    query: impl Fn(&str) -> Option<PathBuf>,
) -> Option<HashSet<String>> {
    let mut paths = HashSet::new();
    let service = std::env::var("AGENTDESK_RELEASE_TMUX_SESSION").ok();
    for session in sessions {
        if session.starts_with("AgentDesk-")
            || session.starts_with("adk-login-")
            || service.as_deref().map(str::trim) == Some(session.as_str())
        {
            keep(&mut paths, &query(session)?)?;
        }
    }
    for path in herdr_endpoints().live_working_dirs().ok()? {
        keep(&mut paths, &path)?;
    }
    Some(paths)
}

fn keep(paths: &mut HashSet<String>, path: &Path) -> Option<()> {
    if !path.is_absolute() {
        return None;
    }
    match path.canonicalize() {
        Ok(canonical) => {
            paths.insert(canonical.to_str()?.to_owned());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    paths.insert(path.to_str()?.to_owned());
    Some(())
}
