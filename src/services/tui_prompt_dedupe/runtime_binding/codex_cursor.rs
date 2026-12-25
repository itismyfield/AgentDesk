use super::*;
use crate::services::codex_tui::session::checkpoint::Source;
#[cfg(unix)]
use std::{io, path::Path};

/// The parent's re-exports of this module, kept here so the giant parent does not grow.
pub(super) mod exports {
    #[cfg(unix)]
    pub use super::{
        RestorePlan, codex_restore_scan_floor, finish_codex_restore, prepare_codex_restore,
    };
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
