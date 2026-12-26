use std::io;
use std::path::{Path, PathBuf};

use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner, HostedState};
use crate::services::session_host;
use crate::services::tmux_common as tc;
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
            if std::str::from_utf8(&bytes).map(str::trim) != Ok(runtime) {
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
            && session_host::read_host_kind_marker(logical).names_a_session_host()
            && std::fs::read_to_string(session_host::session_temp_path(logical, "spawn_nonce"))
                .is_ok_and(|stored| stored.trim() == nonce)
    };
    if !owned() {
        return Err("runtime marker execution or host differs".into());
    }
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

#[cfg(unix)]
pub async fn clear_for_move(record: &HostedExecution) -> Result<(), String> {
    clear_retired(record).await?;
    let logical = record.owner.logical_key.clone();
    let nonce = record.execution_nonce.clone();
    tokio::task::spawn_blocking(move || {
        let fence = RuntimeHintFence::acquire(&logical)?;
        session_host::with_tmux_source_authority(&logical, |authority| {
            let paths = |suffix| {
                let mut paths = vec![
                    PathBuf::from(session_host::session_temp_path_read_only(&logical, suffix)),
                    PathBuf::from(session_host::legacy_tmp_session_path(&logical, suffix)),
                ];
                paths.dedup();
                paths
            };
            let nonces = paths("spawn_nonce");
            let mut owned = Vec::new();
            for path in &nonces {
                if let Some(bytes) = read_runtime(path)? {
                    if std::str::from_utf8(&bytes).map(str::trim) != Ok(nonce.as_str()) {
                        return Err("spawn nonce changed".into());
                    }
                    owned.push(path.clone());
                }
            }
            let mut markers = paths("host_kind");
            markers.extend(paths("generation"));
            for path in &markers {
                if read_runtime(path)?.is_some()
                    && !owned.iter().any(|nonce| nonce.parent() == path.parent())
                {
                    return Err("marker without execution proof".into());
                }
            }
            markers.extend(nonces);
            fence.validate(&logical)?;
            for path in markers {
                if read_runtime(&path)?.is_some() {
                    authority.invalidate();
                    std::fs::remove_file(&path).map_err(|error| error.to_string())?;
                }
                if path.parent().is_some_and(Path::is_dir) {
                    crate::domain::file_sync::fsync_parent_dir(&path)
                        .map_err(|error| error.to_string())?;
                }
            }
            Ok(())
        })
    })
    .await
    .map_err(|error| error.to_string())?
}
