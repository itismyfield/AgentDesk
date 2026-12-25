//! Verifies and publishes Codex hook sources under the existing pane authority.

use super::*;
use crate::services::session_host::{TmuxSourceAuthority, with_tmux_source_authority};

#[cfg(all(test, unix))]
#[path = "codex_hook/herdr_resume_tests.rs"]
mod herdr_resume_tests;

/// Launch paths let the execution's context name the cause of a new source.
pub fn register_launched_tmux_runtime_binding(tmux_session_name: &str, binding: TuiRuntimeBinding) {
    with_tmux_source_authority(tmux_session_name, |authority| {
        register_launched_tmux_runtime_binding_under_source_authority(authority, binding)
    });
}

pub fn register_launched_tmux_runtime_binding_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    binding: TuiRuntimeBinding,
) -> bool {
    publish_runtime_binding(authority, binding, None, CauseSource::Launch, Record::Stat)
        .is_some_and(Persisted::published)
}

/// A Herdr Codex pane before its first prompt: the hook that records its source finds a Codex pane
/// on the channel, while the empty path gives no reader or relay and logs no binding event.
pub fn register_codex_herdr_placeholder(logical: &str, channel_id: u64) {
    with_tmux_source_authority(logical, |authority| {
        register_placeholder(authority, channel_id)
    });
}

fn register_placeholder(authority: &TmuxSourceAuthority<'_>, channel: u64) {
    register_tmux_channel_under_source_authority(authority, channel);
    with_runtime_binding_state_under_source_authority(authority, |state| {
        state
            .runtime_by_tmux
            .entry(authority.session().to_owned())
            .or_insert_with(|| TimedValue {
                value: TuiRuntimeBinding::codex("", None, 0, (None, None)),
                recorded_at: Instant::now(),
            });
    });
}

pub fn restore_pending_codex_herdr_source(
    authority: &TmuxSourceAuthority<'_>,
    channel: u64,
    nonce: &str,
) -> bool {
    let logical = authority.session();
    if !matches!(
        binding_events::codex::pending_hook(channel, logical, nonce),
        Ok(Some(_))
    ) {
        return false;
    }
    if !crate::services::session_host::execution_closing(nonce)
        && observe_spawn_nonce_marker(logical) == SpawnNonceMarker::Known(nonce.to_owned())
        && runtime_binding_for_tmux_session_under_source_authority(authority).is_none()
        && restore_herdr_execution_under_source_authority(authority, nonce)
    {
        register_placeholder(authority, channel);
    }
    true
}

/// Child rollouts cannot supply the output source of a Codex TUI pane.
pub fn codex_tui_binding_is_subagent(tmux_session_name: &str, binding: &TuiRuntimeBinding) -> bool {
    let child = binding.runtime_kind == RuntimeHandoffKind::CodexTui
        && crate::services::codex_tui::rollout_index::rollout_is_subagent(std::path::Path::new(
            &binding.output_path,
        ));
    if child {
        tracing::warn!(tmux_session_name, rollout_path = %binding.output_path,
            "refusing Codex TUI runtime binding to a subagent rollout");
    }
    child
}

use crate::services::claude_tui::hook_server::adoption_retry::{DurableKind, NotDurableReason};
use crate::services::claude_tui::hook_server::observation_ingress::{
    IngressOutcome, NotApplicableReason, UnavailableReason,
};
use crate::services::codex_tui::session::{
    self,
    source_observation::{CodexHookSourceClaim, CodexRolloutSource, verify_codex_hook_source},
};
use crate::services::tui_prompt_dedupe::binding_context::{
    BindingContext, CapturedContext, HookBindingEnvelope, SpawnNonceMarker,
    observe_spawn_nonce_marker,
};

fn reject(reason: NotApplicableReason, session: &str) -> IngressOutcome {
    tracing::warn!(
        session,
        ?reason,
        "Codex hook binding observation rejected; old source retained"
    );
    IngressOutcome::NotApplicable(reason)
}

pub fn observe_codex_hook(
    command: &str,
    payload_session: &str,
    hook: &HookSignal,
    envelope: Option<&HookBindingEnvelope>,
) -> IngressOutcome {
    let Some(CapturedContext::Captured(context)) = envelope.map(|e| &e.context) else {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    };
    let tmux = resolve_tmux_session_name("codex", command);
    if tmux.as_deref() != Some(context.tmux_session.as_str()) {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    }
    with_tmux_source_authority(&context.tmux_session, |authority| {
        observe_codex_hook_under_source_authority(authority, payload_session, hook, context)
    })
}

/// The relay names a native UUID; only a listed Herdr execution may use its context's logical key.
pub fn observe_codex_herdr_hook(
    payload_session: &str,
    hook: &HookSignal,
    envelope: Option<&HookBindingEnvelope>,
) -> Option<IngressOutcome> {
    let CapturedContext::Captured(context) = &envelope?.context else {
        return None;
    };
    with_tmux_source_authority(&context.tmux_session, |authority| {
        if !herdr_execution_is(&context.tmux_session, &context.execution_nonce) {
            return None;
        }
        Some(observe_codex_hook_under_source_authority(
            authority,
            payload_session,
            hook,
            context,
        ))
    })
}

pub fn resolve_pending_codex_sources() {
    let panes: Vec<(String, u64)> = {
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        let codex = state
            .runtime_by_tmux
            .iter()
            .filter(|(_, entry)| entry.value.runtime_kind == RuntimeHandoffKind::CodexTui);
        codex
            .filter_map(|(tmux, _)| Some((tmux.clone(), state.channel_by_tmux.get(tmux)?.value)))
            .collect()
    };
    for (tmux, channel) in panes {
        with_tmux_source_authority(&tmux, |authority| {
            resolve_pending_source(authority, channel)
        });
    }
}

fn resolve_pending_source(authority: &TmuxSourceAuthority<'_>, channel: u64) {
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(authority.session()) else {
        return;
    };
    if herdr_listed_execution(authority.session()).is_some_and(|listed| listed != nonce) {
        return;
    }
    let pending = binding_events::codex::pending_hook(channel, authority.session(), &nonce);
    let Ok(Some((session, hook))) = pending else {
        return;
    };
    let Ok(context) = binding_context::execution_context("codex", &nonce) else {
        return;
    };
    if context.tmux_session != authority.session() {
        return;
    }
    let written = context
        .provider_root
        .as_deref()
        .is_some_and(|root| verify_codex_hook_source(root, &source_claim(&session, &hook)).is_ok());
    if written {
        observe_codex_hook_under_source_authority(authority, &session, &hook, &context);
    }
}

fn source_claim<'a>(session: &'a str, hook: &'a HookSignal) -> CodexHookSourceClaim<'a> {
    CodexHookSourceClaim {
        session_id: session,
        transcript_path: hook.transcript_path.as_deref().map(std::path::Path::new),
        expected_source: CodexRolloutSource::Cli,
    }
}

#[cfg(unix)]
pub fn codex_delivery_start(
    logical: &str,
    binding: &TuiRuntimeBinding,
) -> Result<(u64, Option<chrono::DateTime<chrono::Utc>>), String> {
    use crate::services::tui_o::shadow::capture;
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(logical) else {
        return Err("Codex execution is unknown".into());
    };
    let context = binding_context::execution_context("codex", &nonce)?;
    let path = std::path::PathBuf::from(&binding.output_path);
    let meta = capture::stat::path(&path).map_err(|error| error.to_string())?;
    let (dev, ino) = capture::file_identity(&meta);
    let source = binding_events::SourceId {
        session_id: binding.session_id.clone().unwrap_or_default(),
        path,
        dev,
        ino,
    };
    let bound =
        binding_events::codex::bound_sources(&context).map_err(|error| error.to_string())?;
    match bound.iter().position(|(held, _)| *held == source) {
        Some(later @ 1..) => Ok((0, Some(bound[later].1))),
        None if !bound.is_empty() => Err("Codex source is not bound to its execution".into()),
        _ => Ok((
            binding_context::herdr_resume::start_offset(&context, &source)?,
            None,
        )),
    }
}

fn observe_codex_hook_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    payload_session: &str,
    hook: &HookSignal,
    context: &BindingContext,
) -> IngressOutcome {
    if context.schema != 1 || context.provider != "codex" {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    }
    if observe_spawn_nonce_marker(authority.session())
        != SpawnNonceMarker::Known(context.execution_nonce.clone())
    {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    }
    let sessions_root = context.provider_root.clone();
    let Some(root) = sessions_root.as_deref().filter(|root| root.is_absolute()) else {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    };
    let (old, channel) = with_runtime_binding_state_under_source_authority(authority, |state| {
        (
            state
                .runtime_by_tmux
                .get(authority.session())
                .map(|entry| entry.value.clone()),
            state
                .channel_by_tmux
                .get(authority.session())
                .map(|entry| entry.value),
        )
    });
    let Some(old) = old else {
        return IngressOutcome::Unavailable(UnavailableReason::RestoreNotReady);
    };
    if old.runtime_kind != RuntimeHandoffKind::CodexTui
        || context.channel_id.filter(|id| *id != 0) != channel
        || context.channel_id.is_none()
    {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    }
    match binding_events::codex::superseded(context, payload_session) {
        Ok(false) => {}
        Ok(true) => {
            return reject(NotApplicableReason::CodexSourceRejected, payload_session);
        }
        Err(error) => {
            tracing::error!(%error, payload_session, "Codex binding history unavailable");
            return IngressOutcome::NotDurable(NotDurableReason::Append);
        }
    }
    let verified = match verify_codex_hook_source(root, &source_claim(payload_session, hook)) {
        Ok(verified) => Some(verified),
        Err(error) if error.may_resolve_later() => {
            tracing::debug!(?error, payload_session, "Codex source awaits verification");
            None
        }
        Err(error) => {
            tracing::warn!(
                ?error,
                payload_session,
                "Codex source verification rejected"
            );
            return reject(NotApplicableReason::CodexSourceRejected, payload_session);
        }
    };
    let start_offset = if context.launch_mode == "resume"
        && herdr_execution_is(&context.tmux_session, &context.execution_nonce)
    {
        #[cfg(unix)]
        let bound = match binding_events::codex::bound_sources(context) {
            Ok(bound) => bound,
            Err(error) => {
                tracing::error!(%error, payload_session, "Codex resume history unavailable");
                return IngressOutcome::NotDurable(NotDurableReason::Append);
            }
        };
        #[cfg(unix)]
        let first_source = bound.first().map(|(source, _)| source);
        #[cfg(unix)]
        let offset = (|| {
            use crate::services::cluster::stream_relay::SourceFileIdentity;
            if first_source.is_none() && hook.cause() != binding_events::BindingCause::Resume {
                return Err("Codex Herdr resume needs its Resume SessionStart".to_string());
            }
            let Some(verified) = verified.as_ref() else {
                return first_source
                    .is_some()
                    .then_some(0)
                    .ok_or_else(|| "Codex resumed source is not verified".to_string());
            };
            let SourceFileIdentity::Unix { dev, ino } = verified.identity else {
                return Err("Codex resumed source has no file identity".to_string());
            };
            let source = binding_events::SourceId {
                session_id: verified.session_id.clone(),
                path: verified.rollout_path.clone(),
                dev,
                ino,
            };
            // Later native transitions keep their existing source policy; a repeated first hook
            // still needs its durable boundary after an append-before-marker crash.
            if first_source.is_some_and(|first| first != &source) {
                return Ok(0);
            }
            binding_context::herdr_resume::start_offset(context, &source)
        })();
        #[cfg(not(unix))]
        let offset: Result<u64, String> = Err("Codex Herdr resume needs file identity".into());
        match offset {
            Ok(offset) => offset,
            Err(error) => {
                tracing::warn!(%error, payload_session, "Codex Herdr resume source rejected");
                return reject(NotApplicableReason::CodexSourceRejected, payload_session);
            }
        }
    } else {
        0
    };
    let changed =
        match binding_events::codex::record(context, payload_session, hook, verified.as_ref()) {
            Ok(changed) => changed,
            Err(error) => {
                tracing::error!(%error, payload_session, "Codex binding event persistence failed");
                return IngressOutcome::NotDurable(NotDurableReason::Append);
            }
        };
    let Some(verified) = verified else {
        return IngressOutcome::Durable(DurableKind::Pending);
    };
    let path = verified.rollout_path.to_string_lossy().into_owned();
    if !changed && old.output_path == path && old.session_id.as_deref() == Some(payload_session) {
        return IngressOutcome::Durable(DurableKind::AlreadyRecorded);
    }
    if observe_spawn_nonce_marker(authority.session())
        != SpawnNonceMarker::Known(context.execution_nonce.clone())
    {
        return reject(
            NotApplicableReason::CodexContextUnavailable,
            payload_session,
        );
    }
    if let Err(error) = session::write_codex_tui_rollout_marker_under_source_authority(
        authority,
        &verified.rollout_path,
        Some(&verified.session_id),
        Some(start_offset),
    ) {
        tracing::error!(
            error,
            payload_session,
            "Codex rollout marker publication failed"
        );
        return IngressOutcome::NotDurable(NotDurableReason::Append);
    }
    with_runtime_binding_state_under_source_authority(authority, |state| {
        if state
            .channel_by_tmux
            .get(authority.session())
            .map(|entry| entry.value)
            != channel
            || state
                .runtime_by_tmux
                .get(authority.session())
                .map(|entry| &entry.value)
                != Some(&old)
            || observe_spawn_nonce_marker(authority.session())
                != SpawnNonceMarker::Known(context.execution_nonce.clone())
        {
            return reject(
                NotApplicableReason::CodexContextUnavailable,
                payload_session,
            );
        }
        state.runtime_by_tmux.insert(
            authority.session().to_owned(),
            TimedValue {
                value: TuiRuntimeBinding {
                    output_path: path,
                    relay_output_path: None,
                    session_id: Some(verified.session_id),
                    last_offset: start_offset,
                    relay_last_offset: Some(start_offset),
                    ..old
                },
                recorded_at: Instant::now(),
            },
        );
        IngressOutcome::Durable(DurableKind::Adopted)
    })
}

/// The hook-recorded source of this execution when `binding` names one it already retired.
fn retiring_source(
    authority: &TmuxSourceAuthority<'_>,
    channel_id: u64,
    binding: &TuiRuntimeBinding,
) -> std::io::Result<Option<binding_events::SourceId>> {
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(authority.session()) else {
        return Ok(None);
    };
    if binding.runtime_kind != RuntimeHandoffKind::CodexTui {
        return Ok(None);
    }
    binding_events::codex::source_ahead(
        channel_id,
        authority.session(),
        &nonce,
        binding.session_id.as_deref(),
        std::path::Path::new(&binding.output_path),
    )
}

/// Restore completes a hook source whose event is durable but whose marker was never written.
pub(super) fn restored_source(
    authority: &TmuxSourceAuthority<'_>,
    provider: &str,
    channel_id: u64,
    binding: TuiRuntimeBinding,
) -> Option<TuiRuntimeBinding> {
    // An unreadable history restores the marker: dropping the binding would leave the pane unobservable.
    let Some(current) = (provider == "codex")
        .then(|| {
            retiring_source(authority, channel_id, &binding).unwrap_or_else(|error| {
                tracing::warn!(%error, tmux_session = authority.session(), "Codex binding history unreadable");
                None
            })
        })
        .flatten()
        .filter(binding_events::codex::source_file_matches)
    else {
        return Some(binding);
    };
    let session_id = Some(current.session_id.as_str()).filter(|id| !id.is_empty());
    if let Err(error) = session::write_codex_tui_rollout_marker_under_source_authority(
        authority,
        &current.path,
        session_id,
        Some(0),
    ) {
        tracing::warn!(
            error,
            tmux_session = authority.session(),
            "Codex restore deferred"
        );
        return None;
    }
    Some(TuiRuntimeBinding {
        output_path: current.path.display().to_string(),
        session_id: session_id.map(str::to_owned),
        last_offset: std::fs::metadata(&current.path).map_or(0, |meta| meta.len()),
        ..binding
    })
}
