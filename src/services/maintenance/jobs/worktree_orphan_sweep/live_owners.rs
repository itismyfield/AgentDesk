use std::collections::HashSet;
use std::path::PathBuf;

#[cfg(unix)]
use crate::services::platform::tmux::session_inventory::{Inventory, observe_inventory};
use crate::services::session_host::{HostKind, HostSessionRef, host_for};

pub(crate) fn collect() -> Option<HashSet<String>> {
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
        let names = crate::services::session_host::TmuxHost.list_session_names().ok()?;
        fold_pane_paths(&names, query)
    }
}

#[cfg(unix)]
pub(super) fn paths_from(
    inventory: &Inventory,
    query: impl Fn(&str) -> Option<PathBuf>,
) -> Option<HashSet<String>> {
    let Inventory::Sessions(sessions) = inventory else {
        return None;
    };
    fold_pane_paths(sessions, query)
}

pub(super) fn fold_pane_paths(
    sessions: &[String],
    query: impl Fn(&str) -> Option<PathBuf>,
) -> Option<HashSet<String>> {
    let mut paths = HashSet::new();
    for session in sessions {
        if !session.starts_with("AgentDesk-") {
            continue;
        }
        let path = query(session)?;
        if path.as_os_str().is_empty() {
            return None;
        }
        if let Ok(canonical) = path.canonicalize() {
            paths.insert(canonical.to_string_lossy().to_string());
        }
        paths.insert(path.to_string_lossy().into_owned());
    }
    Some(paths)
}
