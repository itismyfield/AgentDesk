//! Source-aware entries keep the existing observation fold and publication path.

use chrono::{DateTime, Utc};

use super::capture_hook;
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
use crate::services::tui_prompt_dedupe::{
    self as dedupe, PromptObservation, observation::observe_inner,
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
    observe_inner(
        provider,
        logical,
        &[prompt.to_owned()],
        (None, prompt_id, native_turn),
        at,
        pin,
    )
}
