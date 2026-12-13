//! What the old process left of its turn once it is gone, read from its own transcript.
use std::path::Path;

use crate::services::provider::ProviderKind;
use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding, capture::Fingerprint};
use crate::services::tui_o::store::restart_end::{self, RestartEnd};
use crate::services::tui_o::writer::binding::{
    BindingEvents, BindingLog, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::input_facts::InputFacts;

const READ_BYTES: u64 = 8 * 1024 * 1024;

/// The transcript the pane last bound, and the bind that names the process reading it.
pub(super) struct Bound {
    binding: SourceBinding,
    tmux_session: String,
    execution_nonce: String,
    seq: u64,
}

impl Bound {
    /// The bound process's execution nonce: a later bind on the same pane names another process.
    pub(super) fn nonce(&self) -> &str {
        &self.execution_nonce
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
        tmux_session: event.tmux_session.clone(),
        execution_nonce: event.execution_nonce.clone(),
        seq: event.seq,
    }))
}

/// Records that the bound process ended where its transcript ends, when that leaves a turn open;
/// `false` when the provider closed it. An end that cannot be proven is an error, not a record.
pub(super) fn record(root: &Path, bound: Bound, operation: &str) -> Result<bool, String> {
    let Bound {
        binding,
        tmux_session,
        execution_nonce,
        seq,
    } = bound;
    let (channel, shadow, source) = (binding.channel_id, binding.provider, binding.source.clone());
    let eof = Fingerprint::path(&source).map_err(|(_, error)| error)?;
    let mut facts = InputFacts::open(binding)?;
    let mut read = 0;
    let tail_start = loop {
        let fact = facts.poll_physical_eof(READ_BYTES, &eof)?;
        if fact.through == eof.len && facts.caught_up()? {
            break fact.tail_start;
        }
        let next = facts.observation_progress().0;
        if next == read {
            return Err("the transcript does not reach its physical end".into());
        }
        read = next;
    };
    if Fingerprint::path(&source).map_err(|(_, error)| error)? != eof {
        return Err("the transcript changed during physical end capture".into());
    }
    let Some((open_after, native_turn_id)) = facts.open_window() else {
        return Ok(false);
    };
    let end = RestartEnd {
        end_id: format!("effort-{operation}"),
        channel,
        provider: shadow,
        tmux_session,
        execution_nonce,
        binding_seq: seq,
        source,
        cutoff: eof.len,
        tail_start,
        prefix_hash: facts
            .physical_prefix_hash()
            .ok_or("physical end prefix is not contiguous")?,
        open_after,
        native_turn_id,
    };
    restart_end::append(root, &end).map(|_| true)
}
