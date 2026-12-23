//! Source-aware entries keep the existing observation fold and publication path.

use chrono::{DateTime, Utc};
#[cfg(unix)]
use std::path::Path;

use super::{HostedSourcePin, capture_hook};
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::RecordEvidence;
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
use crate::services::tui_prompt_dedupe::{
    self as dedupe, PromptObservation, handoff,
    observation::{PromptObservationEffect, observe_inner},
};

pub fn observe_hook_at(
    provider: &str,
    logical: &str,
    prompt: &str,
    (prompt_id, native_turn): (Option<&str>, Option<&str>),
    at: DateTime<Utc>,
    payload: &serde_json::Value,
    context: Option<&BindingContext>,
) -> PromptObservation {
    let pin = dedupe::owner_channel_for_tmux_session(logical)
        .and_then(|channel| capture_hook(provider, logical, channel, payload, context));
    let evidence = if native_turn.is_some() {
        handoff::Evidence::Live
    } else {
        handoff::Evidence::Unattributed
    };
    observe_inner(
        provider,
        logical,
        &[prompt.to_owned()],
        (None, prompt_id, native_turn),
        PromptObservationEffect::NotifyAndLease,
        at,
        (evidence, pin),
    )
}
