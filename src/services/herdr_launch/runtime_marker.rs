//! A Herdr incarnation may discard its inherited TUI runtime hint, never its execution evidence.
use std::io;
use std::path::{Path, PathBuf};

use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner, HostedState};
use crate::services::session_host::{self, HostKind};
use crate::services::{platform::tmux, session_host::SessionPresence, tmux_common as tc};
use tc::runtime_hint_fence::RuntimeHintFence;

pub(super) fn clear_fresh(
    owner: &HostedOwner,
    nonce: &str,
    fence: &RuntimeHintFence,
) -> Result<(), String> {
    if owner.provider != "codex" {
        return Ok(());
    }
    session_host::with_tmux_source_authority(&owner.logical_key, |_| {
        clear_owned(&owner.logical_key, nonce, fence, "codex_tui").map(|_| ())
    })
}

/// `Ok(true)` when the retired execution's runtime hint was removed.
pub async fn clear_retired(record: &HostedExecution) -> Result<bool, String> {
    if record.state != HostedState::Retired {
        return Err("runtime marker cleanup requires a retired execution".into());
    }
    clear(&record.owner, &record.execution_nonce).await
}

pub(super) async fn clear(owner: &HostedOwner, nonce: &str) -> Result<bool, String> {
    let runtime = match owner.provider.as_str() {
        "codex" => "codex_tui",
        "claude" => "claude_tui",
        _ => return Ok(false),
    };
    let (logical, nonce) = (owner.logical_key.clone(), nonce.to_owned());
    tokio::task::spawn_blocking(move || {
        let fence = RuntimeHintFence::acquire(&logical)?;
        session_host::with_tmux_source_authority(&logical, |_| {
            clear_owned(&logical, &nonce, &fence, runtime)
        })
    })
    .await
    .map_err(|error| format!("runtime marker cleanup task: {error}"))?
}

fn runtime_paths(logical: &str) -> Vec<PathBuf> {
    let extension = tc::TMUX_RUNTIME_KIND_TEMP_EXT;
    let canonical = PathBuf::from(session_host::session_temp_path(logical, extension));
    let legacy = PathBuf::from(session_host::legacy_tmp_session_path(logical, extension));
    if canonical == legacy {
        vec![canonical]
    } else {
        vec![canonical, legacy]
    }
}

fn read_runtime(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(entry) if entry.is_file() => std::fs::read(path)
            .map(Some)
            .map_err(|error| format!("read runtime marker: {error}")),
        Ok(_) => Err("runtime marker is not a regular file".into()),
        Err(error) => Err(format!("inspect runtime marker: {error}")),
    }
}

/// `runtime` is the hint the execution's provider writes; `Ok(true)` when one was removed.
fn clear_owned(
    logical: &str,
    nonce: &str,
    fence: &RuntimeHintFence,
    runtime: &str,
) -> Result<bool, String> {
    fence.validate(logical)?;
    let mut markers = Vec::new();
    for path in runtime_paths(logical) {
        if let Some(bytes) = read_runtime(&path)? {
            let legacy = crate::services::agent_protocol::RuntimeHandoffKind::LegacyTmuxWrapper;
            if !std::str::from_utf8(&bytes)
                .map(str::trim)
                .is_ok_and(|hint| hint == runtime || hint == legacy.as_str())
            {
                return Err("runtime marker belongs to another runtime".into());
            }
            markers.push((path, bytes));
        }
    }
    if markers.is_empty() {
        return Ok(false);
    }
    let owned = || {
        !nonce.is_empty()
            && session_host::read_host_kind_marker(logical)
                == session_host::HostKindMarker::Known(HostKind::Herdr)
            && std::fs::read_to_string(session_host::session_temp_path(logical, "spawn_nonce"))
                .is_ok_and(|stored| stored.trim() == nonce)
    };
    if !owned() {
        return Err("runtime marker execution or host differs".into());
    }
    if crate::services::session_backend::process_session_pid(logical).is_some()
        || tmux::session_presence(logical) != SessionPresence::Missing
    {
        return Err("runtime marker session vacancy is not proven".into());
    }
    // Recheck the execution and bytes under both locks before deleting either location.
    if !owned()
        || markers.iter().any(|(path, bytes)| {
            !read_runtime(path).is_ok_and(|current| current.as_deref() == Some(bytes.as_slice()))
        })
    {
        return Err("runtime marker changed during cleanup".into());
    }
    fence.validate(logical)?;
    for (path, _) in markers {
        std::fs::remove_file(path).map_err(|error| format!("remove runtime marker: {error}"))?;
    }
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests;
