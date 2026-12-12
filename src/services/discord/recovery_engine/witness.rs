use std::path::Path;

use sha2::{Digest, Sha256};

use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
use crate::services::tui_o::store::restart_end::{self, RestartEnd};
use crate::services::tui_o::writer::binding::{BindingEvent, BindingEvents, BindingLog};
use crate::services::tui_o::writer::input_facts::InputFacts;
use crate::services::tui_o::writer::rotation::bound_source;

const READ_BYTES: u64 = 8 * 1024 * 1024;

pub fn bound(
    provider: &ProviderKind,
    channel: u64,
    tmux: &str,
) -> Result<Option<BindingEvent>, String> {
    let shadow = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return Ok(None),
    };
    Ok(BindingLog
        .binding_history(channel)?
        .into_iter()
        .rev()
        .find(|event| {
            event.tmux_session == tmux && event.provider == shadow && bound_source(event).is_some()
        }))
}

pub fn record(root: &Path, bound: BindingEvent, operation: &str) -> Result<bool, String> {
    let Some((end, _)) = prepare(bound, format!("effort-{operation}"))? else {
        return Ok(false);
    };
    restart_end::append(root, &end).map(|_| true)
}

pub(super) fn prepare(
    bound: BindingEvent,
    end_id: String,
) -> Result<Option<(RestartEnd, Vec<u8>)>, String> {
    let source = bound_source(&bound).ok_or("unbound source")?.clone();
    let mut facts = InputFacts::open(SourceBinding {
        channel_id: bound.channel_id,
        provider: bound.provider,
        source: source.clone(),
    })?;
    let mut through = facts.poll(READ_BYTES)?.through;
    while facts.observation_progress().0 < facts.source_len()? {
        through = facts.poll(READ_BYTES)?.through;
    }
    let Some((open_after, native_turn_id)) = facts.open_window() else {
        return Ok(None);
    };
    let bytes = std::fs::read(&source.path).map_err(|error| error.to_string())?;
    let tail = bytes
        .get(through as usize..)
        .ok_or("the transcript shrank")?;
    if tail.contains(&b'\n') || facts.observation_progress().0 != bytes.len() as u64 {
        return Err("the transcript changed".into());
    }
    if serde_json::from_slice::<serde_json::Value>(tail).is_ok() {
        through = bytes.len() as u64;
    }
    let prefix = &bytes[..through as usize];
    let end = RestartEnd {
        end_id,
        channel: bound.channel_id,
        provider: bound.provider,
        tmux_session: bound.tmux_session,
        execution_nonce: bound.execution_nonce,
        binding_seq: bound.seq,
        source,
        cutoff: through,
        prefix_hash: hex::encode(Sha256::digest(prefix)),
        open_after,
        native_turn_id,
    };
    Ok(Some((end, bytes)))
}
