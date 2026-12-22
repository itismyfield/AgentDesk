//! Latest-rollout handoff entry points and Discord tail options.

use super::*;

pub(super) fn pane_busy_probe_for_tmux(
    tmux_session_name: &str,
) -> Box<dyn FnMut() -> super::super::input::CodexPaneBusySignal + Send> {
    let tmux_session_name = tmux_session_name.to_string();
    let mut tracker = super::super::input::CodexPaneBusySignalTracker::default();
    Box::new(move || tracker.probe_tmux(&tmux_session_name))
}

/// The options every Discord-originated handoff tail sets, built in one place.
///
/// #5264 PR-B: `terminal_range_eligible` defaults to `false`, and `emit_done` gates the
/// `CodexTuiTerminalDone` emission on it. An entry point that forgets to decide it
/// therefore falls back to the legacy `Done`, produces no `CodexRange`, and skips the
/// pinned terminal cutover — with no compile error and no failing assertion anywhere.
/// The resumed entry point shipped with exactly that omission. Constructing the options
/// once makes the omission impossible instead of merely detectable.
pub(super) fn discord_handoff_tail_options(
    tmux_session_name: &str,
    discord_origin_prompt: Option<&str>,
) -> RolloutTailOptions {
    RolloutTailOptions {
        tmux_session_name: Some(tmux_session_name.to_string()),
        discord_origin_prompt: discord_origin_prompt.map(ToString::to_string),
        pane_busy_probe: Some(pane_busy_probe_for_tmux(tmux_session_name)),
        terminal_range_eligible: discord_origin_prompt.is_some_and(|text| !text.trim().is_empty()),
        ..RolloutTailOptions::default()
    }
}

pub(super) fn tail_latest_rollout_for_cwd_with_handoff_options<L: Into<PaneLiveness>>(
    cwd: &Path,
    modified_since: SystemTime,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    is_alive: impl FnMut() -> L,
    options: RolloutTailOptions,
) -> Result<CodexTuiTailResult, String> {
    tail_selected(
        cwd,
        modified_since,
        sender,
        cancel_token,
        is_alive,
        options,
        None,
    )
}
pub(super) fn tail_selected<L: Into<PaneLiveness>>(
    cwd: &Path,
    modified_since: SystemTime,
    sender: Sender<StreamMessage>,
    cancel_token: Option<Arc<CancelToken>>,
    mut is_alive: impl FnMut() -> L,
    options: RolloutTailOptions,
    resume: Option<(&str, &Path, u64, &Path)>,
) -> Result<CodexTuiTailResult, String> {
    if super::super::verified_tail::is_verified(options.tmux_session_name.as_deref()) {
        let binding = super::super::verified_tail::wait_for_binding(
            options.tmux_session_name.as_deref().unwrap_or_default(),
            cancel_token.as_deref(),
            cwd,
        )?;
        let rollout_path = PathBuf::from(&binding.output_path);
        return tail_rollout(
            &rollout_path,
            binding.last_offset,
            binding.session_id,
            &sender,
            cancel_token,
            is_alive,
            options,
        )
        .map(CodexTuiTailResult::from);
    }
    let root;
    let sessions_dir = if let Some((_, _, _, dir)) = resume {
        dir
    } else {
        root = match options.launch_context.as_ref() {
            Some(context) => context.provider_root.clone(),
            None => default_codex_sessions_dir(),
        }
        .ok_or_else(|| "Codex sessions directory is unavailable".to_string())?;
        &root
    };
    let mut death = ConfirmedDeadPane::default();
    let mut startup =
        super::super::startup_dialog::StartupCheck::new(cwd, options.tmux_session_name.as_deref());
    let find = || match resume {
        Some((_, path, offset, _)) if rollout_file_len(path).is_some_and(|len| len > offset) => {
            Some(path.to_path_buf())
        }
        Some((id, _, _, _)) => {
            latest_rollout_for_cwd_and_session_since(cwd, id, modified_since, sessions_dir)
        }
        None => latest_rollout_for_cwd_since(cwd, modified_since, sessions_dir),
    };
    let discovered = wait_for_rollout(
        sessions_dir,
        cancel_token.as_deref(),
        || startup.alive(!death.observe(is_alive().into(), None)),
        options.wait_for_rollout,
        find,
        resume.is_some(),
    );
    let rollout_path = startup.finish(discovered, find)?;
    let (session, offset) = if let Some((id, path, offset, _)) = resume {
        (
            Some(id.to_owned()),
            if same_path(&rollout_path, path) {
                offset
            } else {
                0
            },
        )
    } else {
        let rollout_session_id =
            super::super::rollout_index::read_rollout_session_meta(&rollout_path)
                .and_then(|meta| meta.id);
        let admission = options.launch_context.as_ref().and_then(|context| {
            let session = rollout_session_id.as_deref()?;
            let (candidate, proof) = admitted_discovery(context, session, &rollout_path)?;
            Some((context, candidate, proof))
        });
        if let Some((context, candidate, proof)) = admission
            && let Err(error) =
                super::super::session::publish_discovered_launch(context, &rollout_path)
        {
            candidate.decline_first(proof.mark.order);
            tracing::warn!(%error, "Codex early discovery refused; retaining the existing Legacy tail");
        }
        (rollout_session_id, 0)
    };
    persist_codex_tui_rollout_marker(
        options.tmux_session_name.as_deref(),
        &rollout_path,
        session.as_deref(),
        Some(offset),
    );
    tail_rollout(
        &rollout_path,
        offset,
        session.filter(|_| offset > 0),
        &sender,
        cancel_token,
        is_alive,
        options,
    )
    .map(CodexTuiTailResult::from)
}
fn admitted_discovery(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    session: &str,
    path: &Path,
) -> Option<(
    crate::services::tui_o::channel_policy::Candidate,
    crate::services::tui_o::channel_policy::FirstProof,
)> {
    let candidate = context.channel_id.and_then(|channel| {
        crate::services::tui_o::cutover::boot_snapshot()?.output_candidate(channel)
    })?;
    let source =
        crate::services::tui_o::shadow::binding_reader::source_id_for(session, path).ok()?;
    let guard = candidate.lock();
    let proof = if matches!(
        *guard,
        crate::services::tui_o::channel_policy::Adoption::Pending
            | crate::services::tui_o::channel_policy::Adoption::Deferred
    ) {
        candidate
            .first_proof(&source)
            .ok()
            .flatten()
            .filter(|proof| proof.context == *context)
    } else {
        None
    };
    drop(guard);
    proof.map(|proof| (candidate, proof))
}
