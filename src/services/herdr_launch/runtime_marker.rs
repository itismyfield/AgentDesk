use std::io;
use std::path::{Path, PathBuf};

use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner, HostedState};
use crate::services::session_host;
use crate::services::tmux_common as tc;
use tc::runtime_hint_fence::RuntimeHintFence;

pub(crate) const HOST_KIND_TEMP_EXT: &str = "host_kind";

pub(super) fn clear_fresh(
    owner: &HostedOwner,
    nonce: &str,
    fence: &RuntimeHintFence,
) -> Result<(), String> {
    if owner.provider != "codex" {
        return Ok(());
    }
    session_host::with_tmux_source_authority(&owner.logical_key, |_| {
        clear_owned(&owner.logical_key, nonce, fence, "codex_tui", None).map(|_| ())
    })
}

pub async fn clear_retired(record: &HostedExecution) -> Result<bool, String> {
    if record.state != HostedState::Retired {
        return Err("runtime marker cleanup requires a retired execution".into());
    }
    clear(&record.owner, &record.execution_nonce).await
}

pub(super) async fn clear(owner: &HostedOwner, nonce: &str) -> Result<bool, String> {
    clean(owner, nonce, None).await
}

pub async fn release(record: &HostedExecution) -> Result<bool, String> {
    clean(&record.owner, &record.execution_nonce, Some("spawn_nonce")).await
}

pub(crate) async fn clean(
    owner: &HostedOwner,
    nonce: &str,
    extra: Option<&'static str>,
) -> Result<bool, String> {
    let runtime = match owner.provider.as_str() {
        "codex" => "codex_tui",
        "claude" => "claude_tui",
        _ => return Ok(false),
    };
    let (logical, nonce) = (owner.logical_key.clone(), nonce.to_owned());
    tokio::task::spawn_blocking(move || {
        let fence = RuntimeHintFence::acquire(&logical)?;
        session_host::with_tmux_source_authority(&logical, |_| {
            clear_owned(&logical, &nonce, &fence, runtime, extra)
        })
    })
    .await
    .map_err(|error| format!("runtime marker cleanup task: {error}"))?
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
    extra: Option<&'static str>,
) -> Result<bool, String> {
    fence.validate(logical)?;
    let path = |ext| PathBuf::from(session_host::session_temp_path(logical, ext));
    let ext = tc::TMUX_RUNTIME_KIND_TEMP_EXT;
    let legacy = session_host::legacy_tmp_session_path(logical, ext);
    let mut paths = vec![(path(ext), runtime), (legacy.into(), runtime)];
    paths.dedup();
    if let Some(ext) = extra {
        let expected = match ext {
            HOST_KIND_TEMP_EXT => "herdr",
            "spawn_nonce" => nonce,
            _ => return Err("unknown marker".into()),
        };
        paths.push((path(ext), expected));
    }
    let mut markers = Vec::new();
    let mut has_runtime = false;
    for (file, expected) in paths {
        if let Some(bytes) = read_runtime(&file)? {
            if std::str::from_utf8(&bytes).map(str::trim) != Ok(expected) {
                return Err("marker belongs to another execution or runtime".into());
            }
            has_runtime |= expected == runtime;
            markers.push((file, bytes));
        }
    }
    if markers.is_empty() {
        return Ok(false);
    }
    let spawn = path("spawn_nonce");
    if nonce.is_empty()
        || (has_runtime && !session_host::read_host_kind_marker(logical).names_a_session_host())
        || !std::fs::read_to_string(spawn).is_ok_and(|stored| stored.trim() == nonce)
        || markers.iter().any(|(path, bytes)| {
            !read_runtime(path).is_ok_and(|current| current.as_deref() == Some(bytes.as_slice()))
        })
    {
        return Err("runtime marker execution or host differs".into());
    }
    fence.validate(logical)?;
    for (path, _) in markers {
        std::fs::remove_file(path).map_err(|error| format!("remove runtime marker: {error}"))?;
    }
    Ok(has_runtime)
}

#[cfg(all(test, unix))]
mod tests;
