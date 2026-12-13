//! What the old process left of its turn once it is gone, read from its own transcript.
use std::path::Path;

use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
use crate::services::tui_o::store::restart_end;
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingLog, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::input_facts::InputFacts;
use crate::services::tui_o::writer::restart_end::validated_durable;

/// The transcript the pane last bound, and the bind that names the process reading it.
pub(super) struct Bound {
    binding: SourceBinding,
    event: BindingEvent,
    history: Vec<BindingEvent>,
}

impl Bound {
    /// The bound process's execution nonce: a later bind on the same pane names another process.
    pub(super) fn nonce(&self) -> &str {
        &self.event.execution_nonce
    }
}

/// What `tmux` last bound on the channel, read from the binding log; `None` when the pane bound no
/// transcript, so no open turn of it can wait for an end record.
pub(super) fn bound(
    provider: &ProviderKind,
    channel: u64,
    tmux: &str,
) -> Result<Option<Bound>, String> {
    let shadow = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return Ok(None),
    };
    let history = BindingLog.binding_history(channel)?;
    let found = history.iter().rev().find_map(|event| {
        let source = match &event.record {
            BindingRecord::Bound {
                new: BindingTarget::Source(source),
                ..
            }
            | BindingRecord::Resolved { source, .. } => source,
            _ => return None,
        };
        (event.tmux_session == tmux && event.provider == shadow).then_some((event, source))
    });
    let Some((event, source)) = found else {
        return Ok(None);
    };
    Ok(Some(Bound {
        binding: SourceBinding {
            channel_id: channel,
            provider: shadow,
            source: source.clone(),
        },
        event: event.clone(),
        history,
    }))
}

/// Records that the bound process ended where its transcript ends, when that leaves a turn open;
/// `false` when the provider closed it. An end that cannot be proven is an error, not a record.
pub(super) fn record(root: &Path, bound: Bound, operation: &str) -> Result<bool, String> {
    let Bound {
        binding,
        event,
        history,
    } = bound;
    let mut ends = restart_end::read_durable(root, binding.channel_id)?;
    ends.retain(|e| {
        e.provider == binding.provider
            && crate::services::tui_o::shadow::capture::same_file(&e.source, &binding.source)
    });
    let count = ends.len();
    let previous = validated_durable(ends, &history, &binding)?;
    if previous.len() != count || previous.iter().any(|e| e.binding_seq > event.seq) {
        return Err("unverified previous physical end".into());
    }
    let mut facts = InputFacts::open(binding)?;
    facts.set_restart_ends(previous);
    facts.record_physical_end(root, format!("effort-{operation}"), &event)
}
