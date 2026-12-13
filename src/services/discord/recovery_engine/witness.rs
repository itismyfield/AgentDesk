use std::path::Path;

use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, SourceId};
use crate::services::tui_o::store::restart_end;
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingLog, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::input_facts::InputFacts;
use crate::services::tui_o::writer::restart_end::{VerifiedEnd, validated_durable};

pub type Bound = (BindingEvent, Vec<BindingEvent>);

fn source_of(event: &BindingEvent) -> Option<&SourceId> {
    match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => Some(source),
        _ => None,
    }
}

pub fn bound(provider: &ProviderKind, channel: u64, tmux: &str) -> Result<Option<Bound>, String> {
    let Some(shadow) = shadow_provider(provider) else {
        return Ok(None);
    };
    let history = BindingLog.binding_history(channel)?;
    let event = history
        .iter()
        .rev()
        .find(|event| {
            event.tmux_session == tmux && event.provider == shadow && source_of(event).is_some()
        })
        .cloned();
    Ok(event.map(|event| (event, history)))
}

fn binding_of(event: &BindingEvent) -> Result<SourceBinding, String> {
    Ok(SourceBinding {
        channel_id: event.channel_id,
        provider: event.provider,
        source: source_of(event).ok_or("binding source absent")?.clone(),
    })
}

fn shadow_provider(provider: &ProviderKind) -> Option<ShadowProvider> {
    match provider {
        ProviderKind::Claude => Some(ShadowProvider::Claude),
        ProviderKind::Codex => Some(ShadowProvider::Codex),
        _ => None,
    }
}

fn current_event(history: &[BindingEvent]) -> Option<&BindingEvent> {
    history
        .iter()
        .rev()
        .find(|event| !matches!(&event.record, BindingRecord::Rejected { .. }))
}

pub(super) struct LiveBinding {
    pub event: BindingEvent,
    pub source: SourceBinding,
    pub ends: Vec<VerifiedEnd>,
}

impl LiveBinding {
    pub fn read(
        root: &Path,
        provider: &ProviderKind,
        channel: u64,
        logical: &str,
        execution: &str,
    ) -> Result<Self, String> {
        let history = BindingLog.binding_history(channel)?;
        let event = current_event(&history).ok_or("binding absent")?;
        if event.channel_id != channel
            || Some(event.provider) != shadow_provider(provider)
            || event.tmux_session != logical
            || event.execution_nonce != execution
        {
            return Err("live binding superseded".into());
        }
        let source = binding_of(event)?;
        let ends = previous(root, event, &history, &source)?;
        Ok(Self {
            event: event.clone(),
            source,
            ends,
        })
    }

    pub fn is_current(&self) -> bool {
        BindingLog
            .binding_history(self.event.channel_id)
            .is_ok_and(|history| current_event(&history) == Some(&self.event))
    }
}

fn previous(
    root: &Path,
    event: &BindingEvent,
    history: &[BindingEvent],
    binding: &SourceBinding,
) -> Result<Vec<VerifiedEnd>, String> {
    let mut ends = restart_end::read_durable(root, binding.channel_id)?;
    ends.retain(|e| {
        e.provider == binding.provider
            && crate::services::tui_o::shadow::capture::same_file(&e.source, &binding.source)
    });
    let count = ends.len();
    let previous = validated_durable(ends, history, binding)?;
    if previous.len() != count || previous.iter().any(|e| e.binding_seq > event.seq) {
        return Err("unverified previous physical end".into());
    }
    Ok(previous)
}

pub fn record(root: &Path, (event, history): Bound, operation: &str) -> Result<bool, String> {
    let binding = binding_of(&event)?;
    let previous = previous(root, &event, &history, &binding)?;
    let mut facts = InputFacts::open(binding)?;
    facts.set_restart_ends(previous);
    facts.record_physical_end(root, format!("effort-{operation}"), &event)
}
