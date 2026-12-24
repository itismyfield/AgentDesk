use super::*;
use crate::services::codex_tui::session::checkpoint::first_user_record_created_since;
use crate::services::session_host::{self, TmuxSourceAuthority};
use serde_json::Value;
use std::path::Path;

/// The parent's re-exports of this module, kept here so the giant parent does not grow.
pub(super) mod exports {
    pub use super::advance_tmux_runtime_binding_offset_under_source_authority;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub use super::codex_restore_settled_for_tests;
    #[cfg(unix)]
    pub use super::{
        codex_restore_observed_end, codex_restore_parked_owners, codex_restore_scan_floor,
        complete_codex_parked_owner, finish_codex_restore, link_codex_parked_owner,
        prepare_codex_restore,
    };
}

pub fn advance_tmux_runtime_binding_offset_under_source_authority(
    authority: &session_host::TmuxSourceAuthority<'_>,
    output_path: &str,
    last_offset: u64,
) -> bool {
    matches!(
        advance_cursor(authority, output_path, None, last_offset, true),
        crate::services::codex_tui::session::checkpoint::Advance::Advanced { .. }
            | crate::services::codex_tui::session::checkpoint::Advance::AlreadyAdvanced
    )
}

fn advance_cursor(
    authority: &TmuxSourceAuthority<'_>,
    output_path: &str,
    expected: Option<u64>,
    last_offset: u64,
    legacy: bool,
) -> crate::services::codex_tui::session::checkpoint::Advance {
    use crate::services::codex_tui::session::checkpoint::{Advance, Source, at};
    let tmux_session_name = authority.session();
    let previous = with_runtime_binding_state_under_source_authority(authority, |state| {
        state
            .runtime_by_tmux
            .get(tmux_session_name)
            .map(|entry| entry.value.clone())
    });
    let Some(mut binding) = previous.clone() else {
        return Advance::SourceChanged;
    };
    let native = binding.output_path == output_path;
    let start = if native {
        binding.last_offset
    } else {
        binding.relay_last_offset()
    };
    // The bool updater keeps main's unchecked write except on a native cursor under restore custody.
    #[cfg(unix)]
    let legacy = legacy && !(native && codex_restore_observed_end(tmux_session_name).is_some());
    if last_offset == start && !legacy {
        return Advance::AlreadyAdvanced;
    }
    if expected.is_some_and(|expected| start != expected)
        || (binding.runtime_kind == RuntimeHandoffKind::CodexTui && last_offset < start && !legacy)
    {
        return Advance::StartMismatch;
    }
    let source = if binding.runtime_kind == RuntimeHandoffKind::CodexTui && cfg!(unix) && !legacy {
        match Source::open(
            tmux_session_name,
            Path::new(output_path),
            binding.session_id.clone(),
        ) {
            Ok((source, file))
                if at(Path::new(output_path), last_offset).ok() == Some(last_offset) =>
            {
                (
                    Some(source),
                    crate::services::cluster::stream_relay::SourceFileIdentity::from_open_file(
                        &file,
                    ),
                )
            }
            _ => return Advance::SourceChanged,
        }
    } else {
        (
            None,
            crate::services::cluster::stream_relay::SourceFileIdentity::Unavailable,
        )
    };
    if binding.output_path == output_path {
        binding.last_offset = last_offset;
        if binding.relay_output_path.is_none() {
            binding.relay_last_offset = Some(last_offset);
        }
    } else if binding.relay_output_path.as_deref() == Some(output_path) {
        binding.relay_last_offset = Some(last_offset);
    } else {
        return Advance::SourceChanged;
    }
    if source
        .0
        .as_ref()
        .is_some_and(|source| source.check(tmux_session_name).is_err())
    {
        return Advance::SourceChanged;
    }
    with_runtime_binding_state_under_source_authority(authority, |state| {
        let Some(entry) = state.runtime_by_tmux.get_mut(tmux_session_name) else {
            return Advance::SourceChanged;
        };
        if Some(&entry.value) != previous.as_ref() {
            return Advance::StartMismatch;
        }
        entry.value = binding;
        entry.recorded_at = Instant::now();
        #[cfg(all(any(test, feature = "test-support"), unix))]
        crate::services::codex::source_io::advance(
            Path::new(output_path),
            "runtime_cursor_commit",
            start,
            last_offset,
        );
        Advance::Advanced {
            source: source.1,
            start,
            end: last_offset,
        }
    })
}

#[cfg(unix)]
pub fn codex_restore_scan_floor(tmux: &str, path: &Path) -> Option<(u64, bool)> {
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let scope = state.codex_restore_by_tmux.get(tmux)?;
    (scope.source.matches_path(path) && scope.source.check(tmux).is_ok())
        .then_some((scope.input_start, scope.held.is_some()))
}

#[cfg(unix)]
pub fn codex_restore_observed_end(tmux: &str) -> Option<u64> {
    STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .codex_restore_by_tmux
        .get(tmux)
        .map(|scope| scope.observed_end)
}

/// Links one restored parked record to the existing captured bridge episode.
#[cfg(unix)]
pub fn link_codex_parked_owner(
    tmux: &str,
    turn: &str,
    prompt: &str,
    owner: crate::services::codex_tui::session::checkpoint::ParkedOwnerKey,
) {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let generation = state
        .handoff_by_tmux
        .get(&PromptKey::new("codex", tmux))
        .map(|entry| entry.value.generation);
    let Some(scope) = state.codex_restore_by_tmux.get_mut(tmux) else {
        return;
    };
    let Some(held) = &scope.held else {
        return;
    };
    if generation.is_some_and(|generation| generation != held.generation) {
        return;
    }
    let Ok(json) = scope.source.record(tmux, owner.5) else {
        return;
    };
    let Some((text, entry, evidence)) = extract_codex_rollout_user_prompt_with_evidence(&json)
    else {
        return;
    };
    if evidence
        .turn_id
        .as_deref()
        .is_some_and(|native| native != turn)
        || !prompts_match(&text, prompt)
        || !evidence.created_since(held.reserved_wall)
        || !held.parked.iter().any(|input| {
            prompts_match(&input.prompt, prompt)
                && input
                    .native_turn
                    .as_deref()
                    .is_none_or(|native| native == turn)
                && (input.entry_ids.is_empty()
                    || entry
                        .as_deref()
                        .is_none_or(|id| input.entry_ids.iter().any(|own| own == id)))
        })
    {
        return;
    }
    scope.owners.entry(turn.to_owned()).or_insert(owner);
}

#[cfg(unix)]
pub(in crate::services::tui_prompt_dedupe) fn codex_restore_replacement_allowed(
    state: &TuiPromptDedupeState,
    tmux: &str,
    current: &super::super::handoff::CodexRestore,
    source: &crate::services::codex_tui::session::checkpoint::Source,
) -> bool {
    !state
        .external_input_relay_lease_by_tmux
        .contains_key(&PromptKey::new("codex", tmux))
        && current.held.as_ref().is_none_or(|held| {
            (0..held.parked.len()).all(|index| current.settled_inputs.contains(&index))
        })
        && !current.source.matches_path(&source.path)
        && source.session_id.is_some()
        && state
            .handoff_by_tmux
            .get(&PromptKey::new("codex", tmux))
            .is_none_or(|entry| entry.value.parked.is_empty())
        && crate::services::codex_tui::session::read_codex_tui_rollout_marker(tmux).is_some_and(
            |marker| {
                source.matches_path(&marker.rollout_path) && marker.session_id == source.session_id
            },
        )
}

#[cfg(unix)]
pub fn codex_restore_parked_owners(
    tmux: &str,
) -> Vec<(
    String,
    crate::services::codex_tui::session::checkpoint::ParkedOwnerKey,
    crate::services::codex_tui::session::checkpoint::Source,
)> {
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    state
        .codex_restore_by_tmux
        .get(tmux)
        .filter(|scope| scope.source.check(tmux).is_ok())
        .map(|scope| {
            scope
                .owners
                .iter()
                .map(|(turn, owner)| (turn.clone(), owner.clone(), scope.source.clone()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
pub fn complete_codex_parked_owner(
    tmux: &str,
    turn: &str,
    owner: &crate::services::codex_tui::session::checkpoint::ParkedOwnerKey,
    source: &crate::services::codex_tui::session::checkpoint::Source,
) {
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let active_generation = state
        .handoff_by_tmux
        .get(&PromptKey::new("codex", tmux))
        .map(|entry| entry.value.generation);
    let Some(scope) = state.codex_restore_by_tmux.get_mut(tmux) else {
        return;
    };
    if active_generation
        .zip(scope.held.as_ref().map(|held| held.generation))
        .is_some_and(|(a, b)| a != b)
    {
        return;
    }
    if &scope.source != source
        || scope.owners.get(turn) != Some(owner)
        || source.check(tmux).is_err()
    {
        return;
    }
    let Ok(json) = source.record(tmux, owner.5) else {
        return;
    };
    settle_owner_inputs(scope, turn, &json);
}

#[cfg(unix)]
fn settle_owner_inputs(
    scope: &mut super::super::handoff::CodexRestore,
    turn: &str,
    opening: &Value,
) {
    let Some((prompt, entry, evidence)) = extract_codex_rollout_user_prompt_with_evidence(opening)
    else {
        return;
    };
    let indices = restored_input_indices(scope, &prompt, entry.as_deref(), Some(turn), &evidence);
    scope.settled_inputs.extend(indices);
}

#[cfg(unix)]
fn restored_input_indices(
    scope: &super::super::handoff::CodexRestore,
    prompt: &str,
    entry: Option<&str>,
    turn: Option<&str>,
    record: &super::super::handoff::RecordEvidence,
) -> Vec<usize> {
    let Some(held) = &scope.held else {
        return Vec::new();
    };
    if !record.created_since(held.reserved_wall) {
        return Vec::new();
    }
    held.parked
        .iter()
        .enumerate()
        .filter_map(|(index, input)| {
            (prompts_match(&input.prompt, prompt)
                && input
                    .native_turn
                    .as_deref()
                    .zip(turn)
                    .is_none_or(|(a, b)| a == b)
                && (input.entry_ids.is_empty()
                    || entry.is_none_or(|id| input.entry_ids.iter().any(|own| own == id))))
            .then_some(index)
        })
        .collect()
}

/// Keeps bootstrap observation, input custody and output checkpoints in separate namespaces.
#[cfg(unix)]
pub fn prepare_codex_restore(
    tmux: &str,
    source: crate::services::codex_tui::session::checkpoint::Source,
    restore_custody: bool,
) -> std::io::Result<super::super::handoff::CodexRestore> {
    source.check(tmux)?;
    {
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(scope) = state.codex_restore_by_tmux.get(tmux) {
            // A settled scope from an earlier wrapper generation may still be replaced.
            let live = scope.source.check(tmux);
            if live.is_ok()
                && scope.source.matches_path(&source.path)
                && scope.source.session_id == source.session_id
            {
                return Ok(scope.clone());
            }
            if !codex_restore_replacement_allowed(&state, tmux, scope, &source) {
                live?;
                return Err(std::io::Error::other(
                    "Codex restore custody source mismatch",
                ));
            }
        }
    }
    let mut input_start = if restore_custody {
        super::super::handoff::codex_rehydrated_scan_offset(tmux, &source.path)
            .min(source.complete_end)
    } else {
        source.complete_end
    };
    let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let held = restore_custody
        .then(|| {
            state
                .handoff_by_tmux
                .get(&PromptKey::new("codex", tmux))
                .map(|entry| entry.value.clone())
        })
        .flatten();
    drop(state);
    if let Some(held) = &held {
        input_start = first_user_record_created_since(&source.path, held.reserved_wall)
            .unwrap_or(source.complete_end)
            .min(source.complete_end);
    }
    if let Some(append_start) =
        crate::services::tui_input::human_frame::history::append::replay_start(tmux, &source.path)
    {
        input_start = input_start.min(append_start);
    }
    Ok(super::super::handoff::CodexRestore::new(
        source,
        input_start,
        held,
    ))
}

#[cfg(unix)]
pub fn finish_codex_restore(
    tmux: &str,
    scope: super::super::handoff::CodexRestore,
    stats: crate::services::codex_tui::session::checkpoint::ScanStats,
) -> std::io::Result<u64> {
    scope.source.check(tmux)?;
    let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(current) = state.codex_restore_by_tmux.get(tmux) {
        let live = current.source.check(tmux);
        if live.is_ok()
            && current.source.matches_path(&scope.source.path)
            && current.source.session_id == scope.source.session_id
        {
            return Ok(current.input_start);
        }
        if !codex_restore_replacement_allowed(&state, tmux, current, &scope.source) {
            live?;
            return Err(std::io::Error::other("Codex restore source changed"));
        }
    }
    if let Some(current) = state.handoff_by_tmux.get(&PromptKey::new("codex", tmux))
        && scope
            .held
            .as_ref()
            .is_some_and(|held| current.value.generation != held.generation)
    {
        return Err(std::io::Error::other(
            "Codex restore handoff generation changed",
        ));
    }
    let input_start = scope.input_start;
    stats.report(&scope.source, 0, scope.source.complete_end);
    state.codex_restore_by_tmux.insert(tmux.to_string(), scope);
    Ok(input_start)
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn codex_restore_settled_for_tests(tmux: &str) -> Option<usize> {
    STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .codex_restore_by_tmux
        .get(tmux)
        .map(|scope| scope.settled_inputs.len())
}
