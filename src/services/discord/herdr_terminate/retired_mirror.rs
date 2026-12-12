use super::{RetiredExclusion, hosted_execution::SourceRef};
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::session_host::{current_tmux_owner_marker, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};
use dedupe::RuntimeObservation::{Expired, Missing, Present, Withheld};
use dedupe::binding_context::{SpawnNonceMarker, execution_context, observe_spawn_nonce_marker};
use dedupe::binding_events::BindingTarget::{Pending, Rejected, Resolved, Source};
use dedupe::evict_tmux_mirror_if_current_under_source_authority as remove;
use std::path::Path;

pub(super) async fn evict(held: &RetiredExclusion) {
    let Some(row) = held.execution() else { return };
    let pin = row.source_ref.clone();
    let channel = held.channel().get();
    let task = tokio::task::spawn_blocking(move || {
        with_tmux_source_authority(&pin.logical_key, |auth| {
            let (logical, nonce) = (auth.session(), &pin.execution_nonce);
            if logical != pin.logical_key
                || dedupe::herdr_listing(logical) != Some((nonce.clone(), false))
                || observe_spawn_nonce_marker(logical) != SpawnNonceMarker::Known(nonce.clone())
                || dedupe::owner_channel_for_tmux_session(logical) != Some(channel)
            {
                return None;
            }
            let binding = match dedupe::runtime_observation_under_source_authority(auth) {
                Missing => None,
                Present(b) | Expired(b) | Withheld(b) => Some(b),
            };
            prove(&pin, channel, binding.as_ref())?;
            remove(auth, binding.as_ref(), Some(channel))?;
            if pin.provider == "claude" && binding.is_some() {
                dedupe::forget_hook_adopted_claude_session_id(logical);
            }
            Some(())
        })
    });
    if let Err(error) = task.await {
        tracing::warn!(%error, "herdr terminate: mirror cleanup task failed");
    }
}

fn prove(pin: &SourceRef, channel: u64, binding: Option<&TuiRuntimeBinding>) -> Option<()> {
    let provider = pin.provider.as_str();
    let bound = match binding.map(|b| (provider, b.runtime_kind, b)) {
        None => None,
        Some(("codex", CodexTui, b)) if b.session_id.is_none() && b.output_path.is_empty() => None,
        Some(("claude", ClaudeTui, b) | ("codex", CodexTui, b)) => {
            let id = b.session_id.as_deref().filter(|s| !s.trim().is_empty())?;
            (!b.output_path.trim().is_empty()).then_some(())?;
            Some((id, Path::new(&b.output_path)))
        }
        _ => return None,
    };
    let (logical, nonce) = (&pin.logical_key, &pin.execution_nonce);
    let events = dedupe::binding_events::records_strict(channel).ok()?.ok()?;
    let pane = events
        .iter()
        .rev()
        .filter(|e| &e.tmux_session == logical && !matches!(e.new, Rejected { .. }));
    for (i, e) in pane.enumerate() {
        let identity = (e.channel_id, &e.provider, e.execution_nonce.as_ref());
        if identity != (channel, &pin.provider, Some(nonce)) {
            return None;
        }
        let Some((id, path)) = bound else {
            return Some(());
        };
        match &e.new {
            Source(s) | Resolved { source: s, .. } => {
                return (s.session_id == id && s.path == path).then_some(());
            }
            Pending {
                payload_session_id: s,
                payload_transcript_path: Some(p),
            } if i == 0 && s == id && Path::new(p) == path => return Some(()),
            _ => {}
        }
    }
    bound.is_none().then_some(())?;
    let ctx = execution_context(&pin.provider, nonce).ok()?;
    (ctx.tmux_session == *logical
        && ctx.channel_id == Some(channel)
        && ctx.owner_runtime_root == current_tmux_owner_marker())
    .then_some(())
}
