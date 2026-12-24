//! Proof-linked cursors are derivative checkpoints, never source authority.

use super::*;
use crate::services::codex_tui::session::checkpoint::Source;
use crate::services::session_host::{self, TmuxSourceAuthority};
use serde_json::{Value, json};
use std::{fs, io, io::Write, path::Path};

/// The parent's re-exports of this module, kept here so the giant parent does not grow.
pub(super) mod exports {
    pub use super::preservable_marker as codex_verified_preservable_marker;
    #[cfg(unix)]
    pub use super::{
        RestorePlan, codex_restore_scan_floor, finish_codex_restore, prepare_codex_restore,
    };
}

fn marker_path(authority: &TmuxSourceAuthority<'_>) -> String {
    session_host::session_temp_path(
        authority.session(),
        session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    )
}

fn linked_marker(
    authority: &TmuxSourceAuthority<'_>,
    binding: &TuiRuntimeBinding,
) -> io::Result<Option<Value>> {
    let Some(context) = codex_verified::current_context(authority)? else {
        return Ok(None);
    };
    let proof = codex_verified::proof_for_binding(authority, &context, binding)?;
    Ok(fs::read(marker_path(authority))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|marker| {
            marker["codex_ownership"] == codex_verified::marker_proof(&context, &proof)
                && marker["rollout_path"].as_str() == proof.source.path.to_str()
                && marker["session_id"].as_str() == Some(&proof.source.session_id)
        }))
}

pub fn preservable_marker(
    authority: &TmuxSourceAuthority<'_>,
    path: &Path,
    session_id: Option<&str>,
) -> io::Result<Option<Value>> {
    let Some(context) = codex_verified::current_context(authority)? else {
        return Ok(None);
    };
    let binding = TuiRuntimeBinding::codex_claim(path, session_id);
    let current = codex_verified::proof_for_binding(authority, &context, &binding)?;
    let marker = fs::read(marker_path(authority))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(marker) = marker else {
        return Ok(None);
    };
    let Some(seq) = marker["codex_ownership"]["proof_seq"].as_u64() else {
        return Ok(None);
    };
    let Some(previous) = binding_events::codex::proof_at_seq(&context, seq)? else {
        return Ok(None);
    };
    Ok((previous.source == current.source
        && marker["codex_ownership"] == codex_verified::marker_proof(&context, &previous)
        && marker["rollout_path"].as_str() == current.source.path.to_str()
        && marker["session_id"].as_str() == Some(&current.source.session_id))
    .then_some(marker))
}

fn relay_identity(authority: &TmuxSourceAuthority<'_>, path: &str) -> Option<(u64, u64, u64)> {
    let expected = session_host::session_temp_path(authority.session(), "jsonl");
    if Path::new(path).canonicalize().ok()? != Path::new(&expected).canonicalize().ok()? {
        return None;
    }
    let metadata = fs::metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        return Some((metadata.dev(), metadata.ino(), metadata.len()));
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

fn saved_relay(
    authority: &TmuxSourceAuthority<'_>,
    marker: Option<&Value>,
) -> Option<(String, u64)> {
    let relay = marker?.get("codex_relay")?;
    let path = relay["output_path"].as_str()?;
    let (dev, ino, len) = relay_identity(authority, path)?;
    if relay["dev"].as_u64() != Some(dev) || relay["ino"].as_u64() != Some(ino) {
        return None;
    }
    Some((
        path.to_owned(),
        relay["last_offset"]
            .as_u64()
            .filter(|offset| *offset <= len)?,
    ))
}

pub(super) fn restore(
    authority: &TmuxSourceAuthority<'_>,
    binding: TuiRuntimeBinding,
) -> io::Result<TuiRuntimeBinding> {
    restore_checkpoint(authority, binding, false)
}

pub(super) fn restore_after_publication(
    authority: &TmuxSourceAuthority<'_>,
    binding: TuiRuntimeBinding,
) -> io::Result<TuiRuntimeBinding> {
    restore_checkpoint(authority, binding, true)
}

fn restore_checkpoint(
    authority: &TmuxSourceAuthority<'_>,
    mut binding: TuiRuntimeBinding,
    from_marker: bool,
) -> io::Result<TuiRuntimeBinding> {
    let marker = linked_marker(authority, &binding)?;
    let checkpoint = saved_relay(authority, marker.as_ref());
    let previous = with_runtime_binding_state_under_source_authority(authority, |state| {
        state
            .runtime_by_tmux
            .get(authority.session())
            .map(|entry| entry.value.clone())
    })
    .filter(|old| {
        !from_marker
            && old.output_path == binding.output_path
            && old.session_id == binding.session_id
            && codex_verified::consumer_allowed(authority, old)
    });
    if let Some(mut previous) = previous {
        normalize_native(&mut previous, authority)?;
        if let Some((path, offset)) = checkpoint {
            previous.relay_output_path = Some(path);
            previous.relay_last_offset = Some(offset);
        } else {
            let relay = previous
                .relay_output_path
                .clone()
                .or(binding.relay_output_path)
                .filter(|path| relay_identity(authority, path).is_some());
            if previous.relay_output_path.is_some() || relay.is_some() {
                previous.relay_output_path = relay;
                previous.relay_last_offset = Some(0);
            }
        }
        return Ok(previous);
    }
    binding.last_offset = marker
        .as_ref()
        .and_then(|value| value["rollout_start_offset"].as_u64())
        .unwrap_or(0);
    normalize_native(&mut binding, authority)?;
    binding.relay_last_offset = Some(0);
    // Discovery's spool EOF is not evidence that its bytes were delivered.
    binding.relay_output_path = binding
        .relay_output_path
        .filter(|path| relay_identity(authority, path).is_some());
    if let Some((path, offset)) = checkpoint {
        binding.relay_output_path = Some(path);
        binding.relay_last_offset = Some(offset);
    } else if binding.relay_output_path.is_none()
        && marker
            .as_ref()
            .is_some_and(|marker| marker.get("codex_relay").is_none())
    {
        // With no normalized spool, relay reads the native cursor's own namespace.
        binding.relay_last_offset = Some(binding.last_offset);
    }
    Ok(binding)
}

fn normalize_native(
    binding: &mut TuiRuntimeBinding,
    authority: &TmuxSourceAuthority<'_>,
) -> io::Result<()> {
    let (source, mut file) = crate::services::codex_tui::session::checkpoint::Source::open(
        authority.session(),
        Path::new(&binding.output_path),
        binding.session_id.clone(),
    )?;
    binding.last_offset =
        crate::services::codex_tui::session::checkpoint::boundary(&mut file, binding.last_offset)?;
    source.check(authority.session())
}

pub(super) fn persist_after_restore(
    authority: &TmuxSourceAuthority<'_>,
    binding: &TuiRuntimeBinding,
) -> io::Result<()> {
    if binding.runtime_kind != RuntimeHandoffKind::CodexTui
        || codex_verified::current_context(authority)?.is_none()
    {
        return Ok(());
    }
    if !codex_verified::consumer_allowed(authority, binding) {
        return Err(io::Error::other("Codex cursor has no deliverable proof"));
    }
    let mut marker = linked_marker(authority, binding)?
        .ok_or_else(|| io::Error::other("Codex cursor marker unavailable"))?;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    let previous_offset = marker
        .get("rollout_start_offset")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    marker["rollout_start_offset"] = json!(binding.last_offset);
    if let Some(path) = binding.relay_output_path.as_deref() {
        let (dev, ino, len) = relay_identity(authority, path)
            .ok_or_else(|| io::Error::other("Codex relay namespace changed"))?;
        let offset = binding.relay_last_offset.unwrap_or(0);
        if offset > len {
            return Err(io::Error::other("Codex relay cursor beyond file"));
        }
        let same_relay = marker.get("codex_relay").is_some_and(|relay| {
            relay["output_path"].as_str() == Some(path)
                && relay["dev"].as_u64() == Some(dev)
                && relay["ino"].as_u64() == Some(ino)
        });
        // Only an explicit restore can connect a new spool at its beginning.
        if !same_relay && offset != 0 {
            return Err(io::Error::other("Codex relay checkpoint identity changed"));
        }
        marker["codex_relay"] =
            json!({"output_path":path,"last_offset":offset,"dev":dev,"ino":ino});
    } else {
        marker
            .as_object_mut()
            .ok_or_else(|| io::Error::other("Codex cursor marker is not an object"))?
            .remove("codex_relay");
    }
    let path = marker_path(authority);
    let parent = Path::new(&path)
        .parent()
        .ok_or_else(|| io::Error::other("Codex cursor has no parent"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(format!("{marker}\n").as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|error| error.error)?;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    crate::services::codex::source_io::advance(
        Path::new(&binding.output_path),
        "durable_cursor_commit",
        previous_offset,
        binding.last_offset,
    );
    crate::domain::file_sync::fsync_parent_dir(Path::new(&path))
}

#[cfg(unix)]
pub fn codex_restore_scan_floor(tmux: &str, path: &Path) -> Option<u64> {
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let scope = state.codex_restore_by_tmux.get(tmux)?;
    (scope.source.matches_path(path) && scope.source.check(tmux).is_ok())
        .then_some(scope.input_start)
}

#[derive(Clone, Debug)]
pub struct RestorePlan {
    pub source: Source,
    pub input_start: u64,
}

#[cfg(unix)]
fn replacement_allowed(tmux: &str, current: &RestorePlan, source: &Source) -> bool {
    !current.source.matches_path(&source.path)
        && source.session_id.is_some()
        && crate::services::codex_tui::session::read_codex_tui_rollout_marker(tmux).is_some_and(
            |marker| {
                source.matches_path(&marker.rollout_path) && marker.session_id == source.session_id
            },
        )
}

#[cfg(unix)]
fn kept_restore(
    state: &TuiPromptDedupeState,
    tmux: &str,
    source: &Source,
) -> io::Result<Option<RestorePlan>> {
    let Some(current) = state.codex_restore_by_tmux.get(tmux) else {
        return Ok(None);
    };
    let live = current.source.check(tmux);
    if live.is_ok()
        && current.source.matches_path(&source.path)
        && current.source.session_id == source.session_id
    {
        return Ok(Some(current.clone()));
    }
    if !replacement_allowed(tmux, current, source) {
        live?;
        return Err(io::Error::other("Codex restore source changed"));
    }
    Ok(None)
}

#[cfg(unix)]
pub fn prepare_codex_restore(tmux: &str, source: Source) -> io::Result<RestorePlan> {
    source.check(tmux)?;
    {
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(kept) = kept_restore(&state, tmux, &source)? {
            return Ok(kept);
        }
    }
    let input_start =
        crate::services::tui_input::human_frame::history::append::replay_start(tmux, &source.path)
            .map_or(source.complete_end, |start| start.min(source.complete_end));
    Ok(RestorePlan {
        source,
        input_start,
    })
}

#[cfg(unix)]
pub fn finish_codex_restore(
    tmux: &str,
    scope: RestorePlan,
    stats: crate::services::codex_tui::session::checkpoint::ScanStats,
) -> io::Result<u64> {
    scope.source.check(tmux)?;
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(kept) = kept_restore(&state, tmux, &scope.source)? {
        return Ok(kept.input_start);
    }
    let input_start = scope.input_start;
    stats.report(&scope.source, 0, scope.source.complete_end);
    state.codex_restore_by_tmux.insert(tmux.to_string(), scope);
    Ok(input_start)
}
