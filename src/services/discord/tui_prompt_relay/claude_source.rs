//! Finds and publishes Claude sources without changing a running body reader.
use super::*;
use crate::services::session_host::resolve_session_temp_path;

#[cfg(unix)]
const CLAUDE_CONTINUATION_BOUND_STALE_SECS: u64 = 10 * 60;

#[cfg(unix)]
#[derive(Clone, Debug)]
struct ClaudeContinuationGrowthObservation {
    candidate_path: PathBuf,
    length: u64,
    observed_at: std::time::Instant,
}

#[cfg(unix)]
const CLAUDE_CONTINUATION_GROWTH_WINDOW: Duration = Duration::from_secs(30);

#[cfg(unix)]
static CLAUDE_CONTINUATION_GROWTH: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, ClaudeContinuationGrowthObservation>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClaudeContinuationAdoptionFacts {
    pub(super) bound_stale_for_threshold: bool,
    pub(super) pane_alive: bool,
    pub(super) candidate_newer_than_bound: bool,
    pub(super) candidate_grew_across_samples: bool,
    pub(super) candidate_starts_after_bound_activity: bool,
}

#[cfg(unix)]
pub(super) fn should_adopt_newer_claude_transcript(facts: ClaudeContinuationAdoptionFacts) -> bool {
    facts.bound_stale_for_threshold
        && facts.pane_alive
        && facts.candidate_newer_than_bound
        && facts.candidate_grew_across_samples
        && facts.candidate_starts_after_bound_activity
}

#[cfg(unix)]
fn observe_claude_continuation_candidate_growth(
    tmux_session_name: &str,
    candidate_path: &Path,
) -> bool {
    let Ok(length) = std::fs::metadata(candidate_path).map(|metadata| metadata.len()) else {
        return false;
    };
    let mut observations = CLAUDE_CONTINUATION_GROWTH
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let now = std::time::Instant::now();
    observations.retain(|_, observation| {
        now.duration_since(observation.observed_at)
            <= CLAUDE_CONTINUATION_GROWTH_WINDOW.saturating_mul(2)
    });
    let grew = observations.get(tmux_session_name).is_some_and(|previous| {
        previous.candidate_path == candidate_path
            && length > previous.length
            && now.duration_since(previous.observed_at) <= CLAUDE_CONTINUATION_GROWTH_WINDOW
    });
    observations.insert(
        tmux_session_name.to_string(),
        ClaudeContinuationGrowthObservation {
            candidate_path: candidate_path.to_path_buf(),
            length,
            observed_at: now,
        },
    );
    grew
}

#[cfg(unix)]
fn clear_claude_continuation_candidate_growth(tmux_session_name: &str) {
    CLAUDE_CONTINUATION_GROWTH
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(tmux_session_name);
}

#[cfg(unix)]
pub(super) fn claude_tui_runtime_binding_matches_launch(
    existing: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    fresh: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) -> bool {
    existing.runtime_kind == RuntimeHandoffKind::ClaudeTui
        && existing.output_path == fresh.output_path
        && existing.session_id == fresh.session_id
}

#[cfg(unix)]
pub(super) fn claude_continuation_binding_supersedes_launch(
    existing: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    launch: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) -> bool {
    if existing.runtime_kind != RuntimeHandoffKind::ClaudeTui
        || launch.runtime_kind != RuntimeHandoffKind::ClaudeTui
        || existing.session_id.is_none()
        || launch.session_id.is_none()
        || existing.session_id == launch.session_id
    {
        return false;
    }
    let existing_path = Path::new(&existing.output_path);
    let launch_path = Path::new(&launch.output_path);
    if !existing_path.is_file()
        || !launch_path.is_file()
        || transcript_mtime(existing_path) <= transcript_mtime(launch_path)
    {
        return false;
    }
    let Ok(Some((existing_first, _))) =
        crate::services::claude_tui::transcript_tail::claude_transcript_timestamp_bounds(
            existing_path,
        )
    else {
        return false;
    };
    let Ok(Some((_, launch_last))) =
        crate::services::claude_tui::transcript_tail::claude_transcript_timestamp_bounds(
            launch_path,
        )
    else {
        return false;
    };
    existing_first > launch_last
}

#[cfg(unix)]
pub(super) fn transcript_mtime(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
}

/// The launch cwd locates transcripts; its mtime excludes older sessions sharing that cwd.
#[cfg(unix)]
pub(in crate::services::discord) fn claude_tui_launch_context(
    tmux_session_name: &str,
) -> Option<(PathBuf, std::time::SystemTime)> {
    let launch_script_path = resolve_session_temp_path(
        tmux_session_name,
        crate::services::tmux_common::CLAUDE_TUI_LAUNCH_SCRIPT_TEMP_EXT,
    )?;
    let launch_mtime = transcript_mtime(Path::new(&launch_script_path));
    let launch = parse_claude_tui_launch_script(Path::new(&launch_script_path)).ok()?;
    Some((launch.working_dir, launch_mtime))
}

/// #2843 multi-session fix: transcripts that authoritatively belong to OTHER
/// live Claude TUI tmux sessions (so the freshest scan never steals them).
/// Three sources, unioned:
///   1. The live watcher's `output_path` for each other session — the ground
///      truth of the transcript that session is *currently* tailing, including
///      after Claude rotated its session_id mid-session (the launch script then
///      holds a stale id, so this is the only source that captures the rotated
///      file). This is what fixes concurrent adk-cc threads swapping each
///      other's rotated transcripts.
///   2. Each other session's launch-script transcript — source of truth for
///      SSH-direct sessions that never register a runtime binding or spawn a
///      relay watcher.
///   3. Other sessions' registered runtime bindings — belt-and-suspenders.
#[cfg(unix)]
pub(in crate::services::discord) fn other_session_claimed_transcripts(
    _: &Arc<SharedData>,
    tmux_session_name: &str,
) -> std::collections::HashSet<PathBuf> {
    crate::services::tui_prompt_dedupe::runtime_bindings_for_kind(RuntimeHandoffKind::ClaudeTui)
        .into_iter()
        .filter(|(other, _)| other != tmux_session_name)
        .map(|(_, binding)| PathBuf::from(binding.output_path))
        .collect()
}

/// #2843: resolve the freshest active Claude transcript for a tmux session.
/// The stored runtime binding's `output_path` can be stale — an older session_id
/// the launch script still references, or a missing AgentDesk rollout jsonl —
/// while the live Claude TUI writes its transcript to a newer `<uuid>.jsonl`
/// under the project directory. Compare the bound path (if it exists) against
/// the newest transcript scanned from the launch-script working_dir and return
/// whichever is newest, plus the session_id (UUID stem) to re-register so future
/// Discord-turn recovery and offset advances reconcile against the right path.
#[cfg(unix)]
pub(super) fn freshest_claude_transcript_for_session(
    _: &Arc<SharedData>,
    _: &str,
    binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) -> Option<(PathBuf, Option<String>)> {
    // Existing paths remain authoritative unless all continuation-cutover
    // evidence agrees. This preserves #2843's shared-cwd anti-steal rule while
    // closing #4423, where the old transcript remains on disk forever after
    // Claude compaction moves the live pane to a new UUID.
    let bound = PathBuf::from(&binding.output_path);
    (bound.is_file()
        && !crate::services::claude_tui::transcript_tail::claude_transcript_is_headless_sdk(&bound))
    .then(|| (bound, binding.session_id.clone()))
}

#[cfg(unix)]
pub(super) fn refresh_claude_runtime_binding(
    tmux_session_name: &str,
    channel_id: ChannelId,
    transcript_path: &Path,
    session_id: Option<String>,
    initial_scan_offset: u64,
) {
    crate::services::tui_prompt_dedupe::register_rehydrated_tmux_runtime_binding(
        ProviderKind::Claude.as_str(),
        tmux_session_name,
        channel_id.get(),
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: transcript_path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id,
            last_offset: initial_scan_offset,
            relay_last_offset: None,
        },
    );
    tracing::info!(
        tmux_session_name = %tmux_session_name,
        channel_id = channel_id.get(),
        transcript_path = %transcript_path.display(),
        "refreshed Claude TUI relay binding to freshest active transcript (#2843)"
    );
}

#[cfg(unix)]
pub(super) fn resolved_claude_idle_relay_transcript_path(
    shared: &Arc<SharedData>,
    tmux_session_name: &str,
    channel_id: ChannelId,
    binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
) -> Option<PathBuf> {
    resolved_claude_idle_relay_transcript_with_scan_offset(
        shared,
        tmux_session_name,
        channel_id,
        binding,
        |path| Some(claude_tui_rehydrate_start_offset(path)),
    )
}

#[cfg(unix)]
pub(super) fn resolved_claude_idle_relay_transcript_with_scan_offset(
    shared: &Arc<SharedData>,
    tmux_session_name: &str,
    channel_id: ChannelId,
    binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
    initial_scan_offset: impl FnOnce(&Path) -> Option<u64>,
) -> Option<PathBuf> {
    let (transcript_path, resolved_session_id) =
        freshest_claude_transcript_for_session(shared, tmux_session_name, binding).or_else(
            || {
                let bound_path = PathBuf::from(&binding.output_path);
                // With no TUI transcript to move to, a headless SDK binding is not tailed at all.
                (!crate::services::claude_tui::transcript_tail::claude_transcript_is_headless_sdk(
                    &bound_path,
                ))
                .then(|| (bound_path, binding.session_id.clone()))
            },
        )?;

    if Path::new(&binding.output_path) != transcript_path {
        refresh_claude_runtime_binding(
            tmux_session_name,
            channel_id,
            &transcript_path,
            resolved_session_id,
            initial_scan_offset(&transcript_path)?,
        );
    } else if transcript_recent_enough_for_binding_refresh(&transcript_path) {
        crate::services::tui_prompt_dedupe::refresh_tmux_runtime_binding_activity(
            tmux_session_name,
            &binding.output_path,
        );
    }
    Some(transcript_path)
}

fn transcript_recent_enough_for_binding_refresh(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    let age = std::time::SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default();
    age.as_secs()
        < u64::try_from(crate::services::tui_turn_state::STALE_USER_SUBMITTED_RECLAIM_SECS)
            .unwrap_or(0)
}

#[cfg(all(test, unix))]
#[path = "claude_source_tests.rs"]
mod tests;
