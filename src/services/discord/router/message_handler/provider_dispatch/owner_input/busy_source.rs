//! The transcript a busy front registers with: the running turn's native source as its host
//! proved it, read before the front's registration is observed.
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;

/// The transcript path and native session a busy front on `session` registers with, owned.
pub(super) fn live_source(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
    row: &InflightTurnState,
) -> Option<(String, Option<String>)> {
    if let Some(bound) = bound_codex_herdr(provider, host, session) {
        return Some(bound);
    }
    // Claude's prelaunch row has no transcript until its observer hands it back. Its live pane
    // already has the binding that the idle observer used before submitting the first input.
    let binding = (*provider == ProviderKind::Claude
        && matches!(host, TurnHost::Tmux)
        && row.output_path.is_none())
    .then(|| crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session))
    .flatten()
    .filter(|binding| {
        binding.runtime_kind == crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui
    });
    let output = row
        .output_path
        .as_deref()
        .or_else(|| binding.as_ref().map(|binding| binding.output_path.as_str()));
    let native = binding
        .as_ref()
        .and_then(|binding| binding.session_id.as_deref())
        .or(row.session_id.as_deref());
    let live = output.map(|path| (path, native));
    live.map(|(path, native)| (path.to_owned(), native.map(str::to_owned)))
}

/// A Bound Herdr Codex row reads the binding its attach proved names the new source, so a binding
/// a clear left is never read; its row path stays empty until the turn ends, and tmux keeps it.
pub(super) fn bound_codex_herdr(
    provider: &ProviderKind,
    host: &TurnHost,
    session: &str,
) -> Option<(String, Option<String>)> {
    let TurnHost::Herdr(plan) = host else {
        return None;
    };
    if *provider != ProviderKind::Codex || bound_herdr(plan).is_none() {
        return None;
    }
    let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
        .filter(|binding| binding.runtime_kind == RuntimeHandoffKind::CodexTui)
        .filter(|binding| !binding.output_path.trim().is_empty())?;
    let native = binding
        .session_id
        .filter(|native| !native.trim().is_empty())?;
    Some((binding.output_path, Some(native)))
}

pub(super) fn legacy(
    provider: &ProviderKind,
    target: &NativeTarget,
) -> Option<(String, Option<String>)> {
    let followup = super::super::super::tui_followup::claude_followup_transcript;
    match provider {
        ProviderKind::Claude => {
            let path = followup(
                target.dir.as_deref(),
                target.session_id.as_deref(),
                Some(&target.tmux),
            )?;
            let binding =
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&target.tmux);
            let native = match binding {
                Some(binding)
                    if binding.runtime_kind == RuntimeHandoffKind::ClaudeTui
                        && std::path::Path::new(binding.output_path.trim()) == path.as_path() =>
                {
                    binding.session_id?
                }
                _ => {
                    let native = target.session_id.as_deref()?;
                    let cwd =
                        crate::services::tmux_diagnostics::tmux_session_pane_cwd(&target.tmux)?;
                    let exact =
                        crate::services::claude_tui::transcript_tail::claude_transcript_path(
                            std::path::Path::new(&cwd),
                            native,
                            None,
                        )
                        .ok()?;
                    if exact != path {
                        return None;
                    }
                    native.to_owned()
                }
            };
            Some((path.to_str()?.to_owned(), Some(native)))
        }
        ProviderKind::Codex => super::super::super::tui_followup::codex_native_source(
            &target.tmux,
            target.session_id.as_deref(),
        ),
        _ => None,
    }
}

pub(super) struct Join {
    pub(super) session: String,
    pub(super) host: TurnHost,
    pub(super) live: Option<(String, Option<String>)>,
    pub(super) row: Option<InflightTurnState>,
    pub(super) transition: tokio::sync::OwnedMutexGuard<()>,
}

pub(super) async fn joinable(
    shared: &Shared,
    channel: ChannelId,
    context: &Value,
    allowed: bool,
    screen: Screen,
    legacy: Option<&NativeTarget>,
) -> Option<Box<Join>> {
    if !allowed || screen != Screen::ActiveTurn {
        return None;
    }
    let transition = busy_transition(Some(shared), channel.get()).ok()??;
    let (session, _) =
        super::super::super::headless_turn::owner_start_pane(shared, channel, context)
            .await
            .ok()??;
    let key = super::super::super::headless_turn::owner_start_session_key(shared, channel, context)
        .await?;
    let provider = &shared.provider;
    let host = crate::services::turn_host::for_turn(
        shared.pg_pool.as_ref(),
        provider,
        channel.get(),
        Some(&key),
    )
    .await;
    let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
        provider,
        channel.get(),
    )
    .ok()?;
    if row.as_ref().is_some_and(|row| {
        row.session_key.as_deref() != Some(key.as_str())
            || row.tmux_session_name.as_deref() != Some(session.as_str())
    }) || (joined_receipts::routine_needs_episode(context)
        && !row.as_ref().is_some_and(joined_receipts::named_episode))
    {
        return None;
    }
    let live = match (&host, legacy) {
        (TurnHost::Tmux, Some(target))
            if target.tmux == session && native_read(provider, target) == Screen::ActiveTurn =>
        {
            Some(self::legacy(provider, target)?)
        }
        (TurnHost::Herdr(_), None) if *provider == ProviderKind::Claude => {
            let observed =
                claude_handoff::observe_busy(channel.get(), &session, &host, &shared.token_hash);
            if observed.state() != crate::services::claude_tui::host_input::busy::BusyState::Busy
                || observed.transcript().is_none()
            {
                return None;
            }
            None
        }
        (TurnHost::Herdr(_), None) if *provider == ProviderKind::Codex => {
            bound_codex_herdr(provider, &host, &session).map(Some)?
        }
        _ => return None,
    };
    Some(Box::new(Join {
        session,
        host,
        live,
        row,
        transition,
    }))
}
