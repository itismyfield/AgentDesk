pub mod checkpoint;
pub mod source_observation;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::rollout_index::cached_indexed_rollouts;
use super::rollout_tail::default_codex_sessions_dir;

const CODEX_TUI_LAUNCH_OPTIONS_FINGERPRINT_TEMP_EXT: &str = "codex-tui-launch-options.sha256";
const CODEX_TUI_LAUNCH_OPTIONS_SNAPSHOT_TEMP_EXT: &str = "codex-tui-launch-options.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTuiSessionFiles {
    pub codex_home_path: PathBuf,
    pub legacy_codex_home_path: PathBuf,
    pub launch_options_fingerprint_path: PathBuf,
    pub legacy_launch_options_fingerprint_path: PathBuf,
    pub launch_options_snapshot_path: PathBuf,
    pub legacy_launch_options_snapshot_path: PathBuf,
}

impl CodexTuiSessionFiles {
    pub fn for_tmux_session(tmux_session_name: &str) -> Self {
        Self {
            codex_home_path: PathBuf::from(crate::services::tmux_common::session_temp_path(
                tmux_session_name,
                crate::services::tmux_common::CODEX_TUI_HOME_TEMP_EXT,
            )),
            legacy_codex_home_path: PathBuf::from(
                crate::services::tmux_common::legacy_tmp_session_path(
                    tmux_session_name,
                    crate::services::tmux_common::CODEX_TUI_HOME_TEMP_EXT,
                ),
            ),
            launch_options_fingerprint_path: PathBuf::from(
                crate::services::tmux_common::session_temp_path(
                    tmux_session_name,
                    CODEX_TUI_LAUNCH_OPTIONS_FINGERPRINT_TEMP_EXT,
                ),
            ),
            legacy_launch_options_fingerprint_path: PathBuf::from(
                crate::services::tmux_common::legacy_tmp_session_path(
                    tmux_session_name,
                    CODEX_TUI_LAUNCH_OPTIONS_FINGERPRINT_TEMP_EXT,
                ),
            ),
            launch_options_snapshot_path: PathBuf::from(
                crate::services::tmux_common::session_temp_path(
                    tmux_session_name,
                    CODEX_TUI_LAUNCH_OPTIONS_SNAPSHOT_TEMP_EXT,
                ),
            ),
            legacy_launch_options_snapshot_path: PathBuf::from(
                crate::services::tmux_common::legacy_tmp_session_path(
                    tmux_session_name,
                    CODEX_TUI_LAUNCH_OPTIONS_SNAPSHOT_TEMP_EXT,
                ),
            ),
        }
    }

    pub fn cleanup_best_effort(&self) {
        let _ = std::fs::remove_dir_all(&self.codex_home_path);
        let _ = std::fs::remove_dir_all(&self.legacy_codex_home_path);
        let _ = std::fs::remove_file(&self.launch_options_fingerprint_path);
        let _ = std::fs::remove_file(&self.legacy_launch_options_fingerprint_path);
        let _ = std::fs::remove_file(&self.launch_options_snapshot_path);
        let _ = std::fs::remove_file(&self.legacy_launch_options_snapshot_path);
    }
}

pub fn write_codex_tui_launch_options_fingerprint(
    tmux_session_name: &str,
    fingerprint: &str,
) -> Result<(), String> {
    let files = CodexTuiSessionFiles::for_tmux_session(tmux_session_name);
    std::fs::write(&files.launch_options_fingerprint_path, fingerprint.trim())
        .map_err(|error| format!("failed to write Codex TUI launch-options fingerprint: {error}"))
}

pub fn read_codex_tui_launch_options_fingerprint(tmux_session_name: &str) -> Option<String> {
    let path = crate::services::tmux_common::resolve_session_temp_path(
        tmux_session_name,
        CODEX_TUI_LAUNCH_OPTIONS_FINGERPRINT_TEMP_EXT,
    )?;
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// One launch-evidence file as read back: absent, present but unusable, or its trimmed text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaunchEvidenceFile {
    Missing,
    Unreadable(String),
    Present(String),
}

fn read_launch_evidence_file(tmux_session_name: &str, ext: &str) -> LaunchEvidenceFile {
    let Some(path) =
        crate::services::tmux_common::resolve_session_temp_path(tmux_session_name, ext)
    else {
        return LaunchEvidenceFile::Missing;
    };
    match std::fs::read_to_string(path) {
        Ok(value) if value.trim().is_empty() => LaunchEvidenceFile::Unreadable("empty".to_string()),
        Ok(value) => LaunchEvidenceFile::Present(value.trim().to_string()),
        Err(error) => LaunchEvidenceFile::Unreadable(error.to_string()),
    }
}

pub(crate) fn read_codex_tui_launch_options_fingerprint_file(
    tmux_session_name: &str,
) -> LaunchEvidenceFile {
    read_launch_evidence_file(
        tmux_session_name,
        CODEX_TUI_LAUNCH_OPTIONS_FINGERPRINT_TEMP_EXT,
    )
}

/// Per-field values behind the fingerprint, kept only to name what changed on a mismatch.
pub(crate) fn write_codex_tui_launch_options_snapshot(
    tmux_session_name: &str,
    snapshot: &str,
) -> Result<(), String> {
    let files = CodexTuiSessionFiles::for_tmux_session(tmux_session_name);
    std::fs::write(&files.launch_options_snapshot_path, snapshot)
        .map_err(|error| format!("failed to write Codex TUI launch-options snapshot: {error}"))
}

pub(crate) fn read_codex_tui_launch_options_snapshot_file(
    tmux_session_name: &str,
) -> LaunchEvidenceFile {
    read_launch_evidence_file(
        tmux_session_name,
        CODEX_TUI_LAUNCH_OPTIONS_SNAPSHOT_TEMP_EXT,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTuiRolloutMarker {
    pub rollout_path: PathBuf,
    pub session_id: Option<String>,
    pub rollout_start_offset: Option<u64>,
}

#[cfg(any(test, feature = "test-support"))]
pub fn write_codex_tui_rollout_marker(
    tmux_session_name: &str,
    rollout_path: &Path,
    session_id: Option<&str>,
) -> Result<(), String> {
    write_codex_tui_rollout_marker_with_start_offset(
        tmux_session_name,
        rollout_path,
        session_id,
        None,
    )
}

pub fn write_codex_tui_rollout_marker_with_start_offset(
    tmux_session_name: &str,
    rollout_path: &Path,
    session_id: Option<&str>,
    rollout_start_offset: Option<u64>,
) -> Result<(), String> {
    crate::services::tmux_common::with_tmux_source_authority(tmux_session_name, |authority| {
        if crate::services::codex::codex_direct_tui_hook_overrides_enabled()
            && hook_retired(authority, rollout_path, session_id)
        {
            tracing::info!(
                tmux_session_name,
                rollout_path = %rollout_path.display(),
                "Codex rollout marker not moved back to a source a hook retired"
            );
            return Ok(());
        }
        write_codex_tui_rollout_marker_under_source_authority(
            authority,
            rollout_path,
            session_id,
            rollout_start_offset,
        )
    })
}

pub fn write_codex_tui_rollout_marker_under_source_authority(
    authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    rollout_path: &Path,
    session_id: Option<&str>,
    rollout_start_offset: Option<u64>,
) -> Result<(), String> {
    let tmux_session_name = authority.session();
    if tmux_session_name.is_empty() {
        return Ok(());
    }
    if super::rollout_index::rollout_is_subagent(rollout_path) {
        tracing::warn!(tmux_session_name, rollout_path = %rollout_path.display(),
            "refusing Codex TUI marker for a subagent rollout");
        return Err("cannot persist a Codex TUI marker for a subagent rollout".to_string());
    }
    let ownership = crate::services::tui_prompt_dedupe::codex_verified_marker_metadata(
        authority,
        rollout_path,
        session_id,
    )?;
    let path = crate::services::tmux_common::session_temp_path(
        tmux_session_name,
        crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    );
    let owned_marker = if ownership.is_some() {
        crate::services::tui_prompt_dedupe::codex_verified_preservable_marker(
            authority,
            rollout_path,
            session_id,
        )
        .map_err(|error| error.to_string())?
    } else {
        None
    };
    let rollout_start_offset = if ownership.is_some() && owned_marker.is_none() {
        Some(0)
    } else {
        preserved_rollout_start_offset_for_marker(
            tmux_session_name,
            rollout_path,
            rollout_start_offset,
        )
    };
    let mut value = serde_json::json!({
        "rollout_path": rollout_path.display().to_string(),
        "session_id": session_id
            .map(str::trim)
            .filter(|value| !value.is_empty()),
        "rollout_start_offset": rollout_start_offset,
    });
    let normalized_id = session_id.map(str::trim).filter(|id| !id.is_empty());
    let changed = read_codex_tui_rollout_marker(tmux_session_name).is_none_or(|marker| {
        marker.rollout_path != rollout_path || marker.session_id.as_deref() != normalized_id
    });
    if let Some(ownership) = ownership {
        value["codex_ownership"] = ownership;
        if let Some(relay) = owned_marker.and_then(|marker| marker.get("codex_relay").cloned()) {
            value["codex_relay"] = relay;
        }
        use std::io::Write;
        let parent = Path::new(&path)
            .parent()
            .ok_or("Codex marker has no parent")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        temp.write_all(format!("{value}\n").as_bytes())
            .map_err(|e| e.to_string())?;
        #[cfg(test)]
        crate::services::tui_prompt_dedupe::assert_marker_publication_unlocked_for_tests();
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        if changed {
            authority.invalidate();
        }
        temp.persist(&path).map_err(|e| e.to_string())?;
        #[cfg(test)]
        crate::services::tui_prompt_dedupe::assert_marker_publication_unlocked_for_tests();
        return crate::domain::file_sync::fsync_parent_dir(Path::new(&path))
            .map_err(|e| e.to_string());
    }
    if changed {
        authority.invalidate();
    }
    std::fs::write(&path, format!("{value}\n"))
        .map_err(|error| format!("failed to write Codex TUI rollout marker: {error}"))
}

/// Whether hook history shows `rollout_path` already replaced, or cannot be read with hooks on.
fn hook_retired(
    authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    rollout_path: &Path,
    session_id: Option<&str>,
) -> bool {
    let claim = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        output_path: rollout_path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: session_id.map(str::to_owned),
        last_offset: 0,
        relay_last_offset: None,
    };
    crate::services::tui_prompt_dedupe::codex_tail_source_retired(authority, &claim)
}

#[cfg(any(test, feature = "test-support"))]
pub fn install_codex_tui_runtime_binding(
    tmux_session_name: &str,
    rollout_start_offset: Option<u64>,
    binding: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) {
    install_binding(tmux_session_name, rollout_start_offset, binding, false);
}

/// The launch path, whose first binding of an execution takes its cause from the launch context.
/// Returns false when a hook already moved the pane past this tail's source.
/// A cwd discovery is only a hint; the launch's current context and pinned source authorize it.
pub fn publish_discovered_launch(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    path: &Path,
) -> Result<(), String> {
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context as bc};
    crate::services::tmux_common::with_tmux_source_authority(&context.tmux_session, |authority| {
        let current = bc::execution_context("codex", &context.execution_nonce)?;
        if &current != context
            || context.provider != "codex"
            || context.launch_mode != "fresh"
            || context.expected_native_session_id.is_some()
            || context.first_prompt_digest.is_none()
            || context.owner_runtime_root
                != crate::services::tmux_common::current_tmux_owner_marker()
            || bc::observe_spawn_nonce_marker(authority.session())
                != bc::SpawnNonceMarker::Known(context.execution_nonce.clone())
            || context.channel_id.is_none()
            || dedupe::owner_channel_for_tmux_session(authority.session()) != context.channel_id
        {
            return Err("Codex discovery no longer names the current fresh execution".into());
        }
        let id = super::rollout_index::read_rollout_session_meta(path)
            .and_then(|meta| meta.id)
            .ok_or("Codex discovered rollout has no native session")?;
        let source = source_observation::verify_codex_hook_source(
            context
                .provider_root
                .as_deref()
                .ok_or("Codex launch has no pinned sessions root")?,
            &source_observation::CodexHookSourceClaim {
                session_id: &id,
                transcript_path: Some(path),
                expected_source: source_observation::CodexRolloutSource::Cli,
            },
        )
        .map_err(|error| format!("Codex discovery source rejected: {error:?}"))?;
        if source.created_at.is_none_or(|at| at < context.created_at) {
            return Err("Codex discovered source predates its fresh execution".into());
        }
        let binding = dedupe::TuiRuntimeBinding {
            runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
            output_path: source.rollout_path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(source.session_id),
            last_offset: 0,
            relay_last_offset: None,
        };
        if !install_binding_under_source_authority(authority, Some(0), binding, true, true) {
            return Err("Codex discovery publication was refused".into());
        }
        Ok(())
    })
}

pub fn install_launched_codex_tui_runtime_binding(
    tmux_session_name: &str,
    rollout_start_offset: Option<u64>,
    binding: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) -> bool {
    install_binding(tmux_session_name, rollout_start_offset, binding, true)
}

fn install_binding(
    tmux_session_name: &str,
    rollout_start_offset: Option<u64>,
    binding: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    launched: bool,
) -> bool {
    crate::services::tmux_common::with_tmux_source_authority(tmux_session_name, |authority| {
        install_binding_under_source_authority(
            authority,
            rollout_start_offset,
            binding,
            launched,
            false,
        )
    })
}

pub fn install_codex_tui_runtime_binding_under_source_authority(
    authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    rollout_start_offset: Option<u64>,
    binding: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) -> bool {
    install_binding_under_source_authority(authority, rollout_start_offset, binding, false, false)
}

fn install_binding_under_source_authority(
    authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    rollout_start_offset: Option<u64>,
    binding: crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    launched: bool,
    required: bool,
) -> bool {
    use crate::services::tui_prompt_dedupe as dedupe;
    let tmux_session_name = authority.session();
    let rollout_path = PathBuf::from(&binding.output_path);
    let session_id = binding.session_id.clone();
    if !dedupe::codex_verified_publication_allowed(authority, &binding) {
        return false;
    }
    let verified =
        dedupe::codex_verified_marker_metadata(authority, &rollout_path, session_id.as_deref())
            .is_ok_and(|metadata| metadata.is_some());
    // A recovery install with hooks on gets the same check; its reader keeps the old source.
    if (launched || crate::services::codex::codex_direct_tui_hook_overrides_enabled())
        && dedupe::codex_tail_source_retired(authority, &binding)
    {
        tracing::info!(
            tmux_session_name,
            "Codex tail source retired by a hook or held on an unreadable hook history"
        );
        return false;
    }
    source_observation::observe(&rollout_path, session_id.as_deref());
    if dedupe::codex_tui_binding_is_subagent(tmux_session_name, &binding) {
        return false;
    }
    if let Err(error) = write_codex_tui_rollout_marker_under_source_authority(
        authority,
        &rollout_path,
        session_id.as_deref(),
        rollout_start_offset,
    ) {
        tracing::warn!(
            tmux_session_name,
            error,
            "failed to persist Codex TUI rollout marker; runtime binding unchanged"
        );
        return !required && !verified;
    }
    let registered = if launched {
        dedupe::register_launched_tmux_runtime_binding_under_source_authority(authority, binding)
    } else {
        dedupe::register_tmux_runtime_binding_under_source_authority(authority, binding)
    };
    (!required && !verified) || registered
}

#[cfg(any(test, feature = "test-support"))]
pub fn advance_codex_tui_rollout_marker_start_offset(
    tmux_session_name: &str,
    rollout_path: &Path,
    rollout_start_offset: u64,
) -> Result<(), String> {
    crate::services::tmux_common::with_tmux_source_authority(tmux_session_name, |authority| {
        advance_codex_tui_rollout_marker_start_offset_under_source_authority(
            authority,
            rollout_path,
            rollout_start_offset,
        )
    })
}

pub(crate) fn advance_codex_tui_rollout_marker_start_offset_under_source_authority(
    authority: &crate::services::tmux_common::TmuxSourceAuthority<'_>,
    rollout_path: &Path,
    rollout_start_offset: u64,
) -> Result<(), String> {
    let existing_session_id = read_codex_tui_rollout_marker(authority.session())
        .filter(|marker| codex_tui_rollout_paths_same(&marker.rollout_path, rollout_path))
        .and_then(|marker| marker.session_id);
    write_codex_tui_rollout_marker_under_source_authority(
        authority,
        rollout_path,
        existing_session_id.as_deref(),
        Some(rollout_start_offset),
    )
}

pub fn advance_codex_tui_runtime_binding_and_marker_offset(
    tmux_session_name: &str,
    rollout_path: &Path,
    offset: u64,
) {
    #[cfg(unix)]
    if crate::services::tui_prompt_dedupe::codex_restore_observed_end(tmux_session_name).is_none() {
        let handled = crate::services::tmux_common::with_tmux_source_authority(
            tmux_session_name,
            |authority| {
                let path = rollout_path.to_str().unwrap_or_default();
                let legacy = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)
                .is_some_and(|binding| binding.runtime_kind == crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
                    && binding.output_path == path && offset < binding.last_offset);
                // Existing unplanned input recovery resets its reader cursor, never bootstrap progress.
                if legacy
                    && checkpoint::at(rollout_path, offset).ok() == Some(offset)
                    && advance_codex_tui_rollout_marker_start_offset_under_source_authority(
                        authority,
                        rollout_path,
                        offset,
                    )
                    .is_ok()
                {
                    let _ = crate::services::tui_prompt_dedupe::advance_tmux_runtime_binding_offset_under_source_authority(authority, path, offset);
                }
                legacy
            },
        );
        if handled {
            return;
        }
    }
    let _ = advance_codex_tui_checkpoint(tmux_session_name, rollout_path, None, offset);
}

pub fn advance_codex_tui_checkpoint(
    tmux_session_name: &str,
    rollout_path: &Path,
    expected: Option<u64>,
    offset: u64,
) -> checkpoint::Advance {
    use checkpoint::Advance;
    crate::services::tmux_common::with_tmux_source_authority(tmux_session_name, |authority| {
        let path = rollout_path.to_str().unwrap_or_default();
        let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session_under_source_authority(
            authority,
        );
        let eligible = binding.as_ref().is_some_and(|binding| {
            binding.runtime_kind == crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
                && binding.output_path == path
        });
        if !eligible {
            return Advance::SourceChanged;
        }
        #[cfg(unix)]
        if !crate::services::tui_prompt_dedupe::codex_restore_source_current(
            tmux_session_name,
            rollout_path,
        ) {
            return Advance::SourceChanged;
        }
        let start = binding.as_ref().map_or(0, |binding| binding.last_offset);
        if expected.is_some_and(|expected| expected != start) || offset < start {
            return Advance::StartMismatch;
        }
        if offset == start {
            // A launch binds past the marker; sync a lagging marker to this complete record end.
            let lagging = read_codex_tui_rollout_marker(tmux_session_name)
                .filter(|marker| codex_tui_rollout_paths_same(&marker.rollout_path, rollout_path))
                .and_then(|marker| marker.rollout_start_offset)
                .is_some_and(|marker| marker < offset);
            if lagging
                && checkpoint::at(rollout_path, offset).ok() == Some(offset)
                && crate::services::tui_prompt_dedupe::migrate_codex_raw_marker(
                    authority,
                    binding.as_ref().expect("eligible binding"),
                )
                .is_ok()
            {
                let _ = advance_codex_tui_rollout_marker_start_offset_under_source_authority(
                    authority,
                    rollout_path,
                    offset,
                );
            }
            return Advance::AlreadyAdvanced;
        }
        if checkpoint::at(rollout_path, offset).ok() != Some(offset) {
            return Advance::SourceChanged;
        }
        if crate::services::tui_prompt_dedupe::migrate_codex_raw_marker(
            authority,
            binding.as_ref().expect("eligible binding"),
        )
        .is_err()
        {
            return Advance::PersistFailed;
        }
        if let Err(error) = advance_codex_tui_rollout_marker_start_offset_under_source_authority(
            authority,
            rollout_path,
            offset,
        ) {
            tracing::warn!(
                tmux_session_name,
                error,
                "failed to advance Codex TUI source cursor; runtime binding unchanged"
            );
            return Advance::PersistFailed;
        }
        crate::services::tui_prompt_dedupe::advance_codex_offset_checked(
            authority,
            path,
            Some(start),
            offset,
        )
    })
}

fn preserved_rollout_start_offset_for_marker(
    tmux_session_name: &str,
    rollout_path: &Path,
    rollout_start_offset: Option<u64>,
) -> Option<u64> {
    let existing = read_codex_tui_rollout_marker(tmux_session_name)
        .filter(|marker| codex_tui_rollout_paths_same(&marker.rollout_path, rollout_path))
        .and_then(|marker| marker.rollout_start_offset);
    match (existing, rollout_start_offset) {
        (Some(existing), Some(current)) => Some(existing.max(current)),
        (Some(existing), None) => Some(existing),
        (None, current) => current,
    }
}

pub fn codex_tui_rollout_paths_same(left: &Path, right: &Path) -> bool {
    let left = std::fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    left == right
}

pub fn read_codex_tui_rollout_marker(tmux_session_name: &str) -> Option<CodexTuiRolloutMarker> {
    let tmux_session_name = tmux_session_name.trim();
    if tmux_session_name.is_empty() {
        return None;
    }
    let path = crate::services::tmux_common::resolve_session_temp_path(
        tmux_session_name,
        crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    )?;
    let raw = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    let rollout_path = value
        .get("rollout_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)?;
    let session_id = value
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);
    let rollout_start_offset = value.get("rollout_start_offset").and_then(Value::as_u64);
    Some(CodexTuiRolloutMarker {
        rollout_path,
        session_id,
        rollout_start_offset,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTuiSessionSelection {
    pub requested_session_id: Option<String>,
    pub selected_session_id: Option<String>,
    pub resume: bool,
    pub reason: String,
    pub rollout_path: Option<PathBuf>,
    pub rollout_start_offset: Option<u64>,
    pub candidate_count: usize,
}

impl CodexTuiSessionSelection {
    pub fn resume_session_id(&self) -> Option<&str> {
        if self.resume {
            self.selected_session_id.as_deref()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
struct RolloutCandidate {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

pub fn resolve_codex_tui_session(
    requested_session_id: Option<&str>,
    cwd: &Path,
    sessions_dir: Option<&Path>,
    force_fresh_provider_session: bool,
) -> CodexTuiSessionSelection {
    let requested = requested_session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);

    if force_fresh_provider_session {
        return fresh(requested, "force fresh provider session requested");
    }

    let Some(requested_id) = requested.clone() else {
        return fresh(None, "no requested session id");
    };

    let sessions_root = sessions_dir
        .map(Path::to_path_buf)
        .or_else(default_codex_sessions_dir);
    let Some(sessions_root) = sessions_root else {
        return fresh(
            Some(requested_id),
            "Codex sessions directory unavailable; starting fresh",
        );
    };

    let mut candidates = matching_rollout_candidates(&sessions_root, cwd, &requested_id);
    let candidate_count = candidates.len();
    if candidates.is_empty() {
        tracing::info!(
            "Codex TUI session resolver starting fresh: no local rollout found for requested session {} under {}",
            requested_id,
            sessions_root.display()
        );
        return CodexTuiSessionSelection {
            requested_session_id: Some(requested_id),
            selected_session_id: None,
            resume: false,
            reason: "requested session id has no matching local rollout".to_string(),
            rollout_path: None,
            rollout_start_offset: None,
            candidate_count,
        };
    }

    candidates.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    let selected = candidates.remove(0);
    if candidate_count > 1 {
        tracing::warn!(
            "Codex TUI session resolver found {} rollout candidates for {}; selected {} at offset {}",
            candidate_count,
            requested_id,
            selected.path.display(),
            selected.len
        );
    } else {
        tracing::info!(
            "Codex TUI session resolver resuming {} from {} at offset {}",
            requested_id,
            selected.path.display(),
            selected.len
        );
    }

    CodexTuiSessionSelection {
        requested_session_id: Some(requested_id.clone()),
        selected_session_id: Some(requested_id),
        resume: true,
        reason: "requested session id matched local rollout".to_string(),
        rollout_path: Some(selected.path),
        rollout_start_offset: Some(selected.len),
        candidate_count,
    }
}

fn fresh(
    requested_session_id: Option<String>,
    reason: impl Into<String>,
) -> CodexTuiSessionSelection {
    CodexTuiSessionSelection {
        requested_session_id,
        selected_session_id: None,
        resume: false,
        reason: reason.into(),
        rollout_path: None,
        rollout_start_offset: None,
        candidate_count: 0,
    }
}

/// Resolve the rollout candidates matching `requested_id` + `cwd` under
/// `sessions_root`, applying the exact legacy filters (TUI-compatible
/// `session_meta`, requested session id, canonical cwd equality). The directory
/// walk + header parse are served by the cache-backed
/// [`cached_indexed_rollouts`] (REQ-001/REQ-006); the per-candidate filtering
/// and `(modified, len)` projection are unchanged from the legacy scan so
/// selection semantics (REQ-002/REQ-003) are byte-for-byte identical.
fn matching_rollout_candidates(
    sessions_root: &Path,
    cwd: &Path,
    requested_id: &str,
) -> Vec<RolloutCandidate> {
    let canonical_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    cached_indexed_rollouts(sessions_root)
        .into_iter()
        .filter_map(|item| {
            let session = item.meta?;
            if !session.is_tui_compatible() {
                return None;
            }
            if session.id.as_deref() != Some(requested_id) {
                return None;
            }
            let session_cwd =
                std::fs::canonicalize(&session.cwd).unwrap_or_else(|_| PathBuf::from(&session.cwd));
            if session_cwd != canonical_cwd {
                return None;
            }
            Some(RolloutCandidate {
                path: item.path,
                modified: item.modified,
                len: item.len,
            })
        })
        .collect()
}

/// The rollout of a stored provider session id, accepted only when exactly one TUI rollout
/// matches the id and cwd. Err is the operator diagnostic of what was searched and missing.
pub fn prove_codex_rollout_by_session_id(
    session_id: Option<&str>,
    cwd: Option<&str>,
    sessions_dir: Option<&Path>,
) -> Result<PathBuf, Value> {
    let id = session_id.map(str::trim).filter(|id| !id.is_empty());
    let cwd = cwd.map(str::trim).filter(|cwd| !cwd.is_empty());
    let root = sessions_dir
        .map(Path::to_path_buf)
        .or_else(default_codex_sessions_dir);
    let miss = |missing: &str, matching: usize| {
        serde_json::json!({
            "provider_session_id": id,
            "cwd": cwd,
            "sessions_dir": root.as_ref().map(|root| root.display().to_string()),
            "missing": missing,
            "matching_rollouts": matching,
        })
    };
    let (Some(id), Some(cwd), Some(root)) = (id, cwd, root.as_deref()) else {
        let missing = match (id, cwd) {
            (None, _) => "stored_provider_session_id",
            (_, None) => "stored_cwd",
            _ => "sessions_dir",
        };
        return Err(miss(missing, 0));
    };
    let mut matching = matching_rollout_candidates(root, Path::new(cwd), id);
    match matching.len() {
        1 => Ok(matching.remove(0).path),
        0 => Err(miss("rollout_for_session_id", 0)),
        many => Err(miss("unique_rollout_for_session_id", many)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    struct EnvRestore {
        previous_root: Option<std::ffi::OsString>,
        previous_host: Option<std::ffi::OsString>,
    }

    impl EnvRestore {
        fn set_agentdesk_root_and_host(root: &Path, host: &str) -> Self {
            let restore = Self {
                previous_root: std::env::var_os("AGENTDESK_ROOT_DIR"),
                previous_host: std::env::var_os("HOSTNAME"),
            };
            unsafe {
                std::env::set_var("AGENTDESK_ROOT_DIR", root);
                std::env::set_var("HOSTNAME", host);
            }
            restore
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            match self.previous_root.take() {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
            }
            match self.previous_host.take() {
                Some(value) => unsafe { std::env::set_var("HOSTNAME", value) },
                None => unsafe { std::env::remove_var("HOSTNAME") },
            }
        }
    }

    fn write_rollout(root: &Path, relative: &str, id: &str, cwd: &Path, suffix: &str) -> PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n{suffix}",
                serde_json::json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd}})
            ),
        )
        .unwrap();
        path
    }

    fn write_rollout_with_source(
        root: &Path,
        relative: &str,
        id: &str,
        cwd: &Path,
        source: &str,
        originator: &str,
    ) -> PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": cwd, "source": source, "originator": originator},
                })
            ),
        )
        .unwrap();
        path
    }

    fn lock_test_env() -> MutexGuard<'static, ()> {
        crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Every resolver test here drives `resolve_codex_tui_session`, which reads
    /// AND writes the process-global rollout index via `cached_indexed_rollouts`.
    /// Without serialization a `session.rs` test could mutate `roots` between a
    /// `rollout_index` test's reset and its cache-state assertion, making the
    /// `codex_tui` suite nondeterministic under default parallel `cargo test`.
    /// Share the SAME lock the `rollout_index` tests use (it also resets the
    /// cache on acquisition) so the two modules can never interleave.
    fn lock_cache_test() -> MutexGuard<'static, ()> {
        super::super::rollout_index::lock_cache_for_tests()
    }

    #[test]
    fn cleanup_best_effort_removes_codex_tui_home() {
        let _lock = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _env = EnvRestore::set_agentdesk_root_and_host(dir.path(), "codex-tui-cleanup-host");
        let files = CodexTuiSessionFiles::for_tmux_session("AgentDesk-codex-cleanup-test");
        let nested_file = files.codex_home_path.join("nested/config.toml");
        std::fs::create_dir_all(nested_file.parent().unwrap()).unwrap();
        std::fs::write(&nested_file, "seed").unwrap();
        let legacy_nested_file = files.legacy_codex_home_path.join("nested/config.toml");
        std::fs::create_dir_all(legacy_nested_file.parent().unwrap()).unwrap();
        std::fs::write(&legacy_nested_file, "legacy-seed").unwrap();
        std::fs::write(&files.launch_options_fingerprint_path, "fingerprint").unwrap();
        std::fs::write(
            &files.legacy_launch_options_fingerprint_path,
            "legacy-fingerprint",
        )
        .unwrap();

        files.cleanup_best_effort();
        files.cleanup_best_effort();

        assert!(
            !files.codex_home_path.exists(),
            "cleanup_best_effort must remove the Codex TUI temp home recursively"
        );
        assert!(
            !files.legacy_codex_home_path.exists(),
            "cleanup_best_effort must remove the legacy Codex TUI temp home recursively"
        );
        assert!(!files.launch_options_fingerprint_path.exists());
        assert!(!files.legacy_launch_options_fingerprint_path.exists());
    }

    #[test]
    fn codex_tui_rollout_marker_keeps_start_offset_monotonic() {
        let _lock = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let _env =
            EnvRestore::set_agentdesk_root_and_host(dir.path(), "codex-tui-marker-monotonic-host");
        let rollout_path = dir.path().join("rollout-session.jsonl");
        std::fs::write(&rollout_path, "{}\n").unwrap();
        let tmux_session = "AgentDesk-codex-marker-monotonic";

        write_codex_tui_rollout_marker_with_start_offset(
            tmux_session,
            &rollout_path,
            Some("sess-4"),
            Some(88),
        )
        .unwrap();
        write_codex_tui_rollout_marker_with_start_offset(
            tmux_session,
            &rollout_path,
            Some("sess-4"),
            Some(12),
        )
        .unwrap();
        assert_eq!(
            read_codex_tui_rollout_marker(tmux_session)
                .and_then(|marker| marker.rollout_start_offset),
            Some(88)
        );

        write_codex_tui_rollout_marker_with_start_offset(
            tmux_session,
            &rollout_path,
            Some("sess-4"),
            Some(144),
        )
        .unwrap();
        assert_eq!(
            read_codex_tui_rollout_marker(tmux_session)
                .and_then(|marker| marker.rollout_start_offset),
            Some(144)
        );
    }

    #[test]
    fn already_advanced_checkpoint_syncs_only_a_lagging_marker_at_a_record_end() {
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::tui_prompt_dedupe::{
            TuiRuntimeBinding, clear_tmux_runtime_binding, runtime_binding_for_tmux_session,
        };
        let _lock = lock_test_env();
        let _dedupe = crate::services::tui_prompt_dedupe::TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        crate::services::tui_prompt_dedupe::reset_state_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let _env = EnvRestore::set_agentdesk_root_and_host(dir.path(), "codex-marker-sync-host");
        let tmux = "AgentDesk-codex-marker-sync";
        let rollout = dir.path().join("rollout-sync.jsonl");
        // Without Unix file identity, migration must keep the original marker offset.
        let complete = [&[b'x'; 63][..], b"\n"].concat();
        for (bytes, marker, expected) in [
            (complete.clone(), 0, if cfg!(unix) { 64 } else { 0 }),
            (complete, 96, 96),
            (vec![b'x'; 64], 0, 0),
        ] {
            std::fs::write(&rollout, bytes).unwrap();
            let binding = TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::CodexTui,
                output_path: rollout.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some("sync-session".into()),
                last_offset: 64,
                relay_last_offset: None,
            };
            let marker_path = crate::services::tmux_common::session_temp_path(
                tmux,
                crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
            );
            let _ = std::fs::remove_file(marker_path);
            install_codex_tui_runtime_binding(tmux, Some(marker), binding);
            assert_eq!(
                advance_codex_tui_checkpoint(tmux, &rollout, None, 64),
                checkpoint::Advance::AlreadyAdvanced
            );
            let marker = read_codex_tui_rollout_marker(tmux).unwrap();
            assert_eq!(marker.rollout_start_offset, Some(expected));
            assert_eq!(
                runtime_binding_for_tmux_session(tmux).unwrap().last_offset,
                64
            );
        }
        clear_tmux_runtime_binding(tmux);
    }

    #[test]
    fn requested_session_with_matching_rollout_resumes() {
        let _cache = lock_cache_test();
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let rollout = write_rollout(
            dir.path(),
            "2026/05/rollout-a.jsonl",
            "sess-1",
            cwd.path(),
            "",
        );
        let len = std::fs::metadata(&rollout).unwrap().len();

        let selection =
            resolve_codex_tui_session(Some(" sess-1 "), cwd.path(), Some(dir.path()), false);

        assert!(selection.resume);
        assert_eq!(selection.resume_session_id(), Some("sess-1"));
        assert_eq!(selection.rollout_path.as_deref(), Some(rollout.as_path()));
        assert_eq!(selection.rollout_start_offset, Some(len));
    }

    #[test]
    fn requested_session_with_only_codex_exec_rollout_resolves_fresh() {
        let _cache = lock_cache_test();
        let dir = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write_rollout_with_source(
            dir.path(),
            "rollout-exec.jsonl",
            "sess-1",
            cwd.path(),
            "exec",
            "codex_exec",
        );

        let selection =
            resolve_codex_tui_session(Some("sess-1"), cwd.path(), Some(dir.path()), false);

        assert!(!selection.resume);
        assert_eq!(
            selection.reason,
            "requested session id has no matching local rollout"
        );
        assert_eq!(selection.candidate_count, 0);
    }
}
