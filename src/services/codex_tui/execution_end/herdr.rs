//! Takes an exact Herdr clear through the same durable End and writer retirement as a native clear.

use super::{attempt, identity, producer};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedOwner, HostedRecord, HostedState,
};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::tmux_common::{
    TmuxSourceAuthority, current_tmux_owner_marker, with_tmux_source_authority,
};
use crate::services::tui_o::store::codex_end::{
    self, Appended, CodexEnd, ContextSnapshot, EndBasis, SuccessorSeal,
};
use crate::services::tui_prompt_dedupe::binding_context::{self, BindingContext};
use crate::services::tui_prompt_dedupe::binding_events::{self, BindingCause, SourceId};

/// The most recent settled source of this exact execution, even if other cursors are still draining.
pub fn bound_source(
    channel: u64,
    execution: &HostedExecution,
) -> Result<binding_events::codex::settled::SettledSource, String> {
    let source = binding_events::codex::settled::read(channel, &execution.owner.logical_key)
        .map_err(|error| format!("binding log unreadable: {error}"))?
        .ok_or("execution has no settled native source")?;
    if source.execution_nonce.as_deref() != Some(execution.execution_nonce.as_str()) {
        return Err("settled source belongs to another execution".into());
    }
    Ok(source)
}

/// Called with the exact termination's retirement exclusion still held.
pub fn record_clear(channel: u64, execution: &HostedExecution) -> Result<(), String> {
    if execution.owner.provider != "codex" || execution.state != HostedState::Bound {
        return Ok(());
    }
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    let logical = &execution.owner.logical_key;
    let nonce = &execution.execution_nonce;
    with_tmux_source_authority(logical, |authority| {
        let retries = attempt::herdr_retries_under(channel, authority, true)
            .ok_or("no capacity to retain Codex clear evidence")?;
        let mut retries = retries.lock().unwrap_or_else(|error| error.into_inner());
        retries.successor = None;
        let settled = bound_source(channel, execution)?;
        let context = binding_context::execution_context("codex", nonce)?;
        let host = binding_context::stable_host_identity().ok_or("host unavailable")?;
        if execution.owner.channel_id != channel.to_string()
            || context.channel_id != Some(channel)
            || context.tmux_session != *logical
            || context.owner_runtime_root != current_tmux_owner_marker()
            || context.host.as_deref() != Some(host.as_str())
        {
            return Err("ended execution has a different binding context".into());
        }
        let provider_root = verified_root(&context, &settled.source)?;
        let now = chrono::Utc::now();
        let record = CodexEnd {
            end_id: uuid::Uuid::new_v4().simple().to_string(),
            channel,
            provider: "codex".into(),
            tmux_session: logical.clone(),
            execution_nonce: nonce.clone(),
            host,
            owner_runtime_root: context.owner_runtime_root.clone(),
            provider_root,
            source: settled.source,
            binding_seq: settled.binding_seq,
            captured_at: now,
            ended_at: now,
            basis: EndBasis::HerdrClear,
            context: ContextSnapshot::from(&context),
            successor: None,
        };
        retries.clear = Some((execution.owner.clone(), record));
        retries.persist_clear(&root, authority)
    })
}

/// Retry the exact unfinished clear, or revoke an unspent ticket from an already finished clear.
pub fn clear_retired(channel: u64, execution: &HostedExecution) -> Result<(), String> {
    if execution.owner.provider != "codex"
        || execution.owner.channel_id != channel.to_string()
        || execution.state != HostedState::Retired
    {
        return Ok(());
    }
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    with_tmux_source_authority(&execution.owner.logical_key, |authority| {
        if let Some(retries) = attempt::herdr_retries_under(channel, authority, false) {
            let mut retries = retries.lock().unwrap_or_else(|error| error.into_inner());
            if let Some((owner, end)) = &retries.clear {
                if *owner == execution.owner && end.execution_nonce == execution.execution_nonce {
                    retries.persist_clear(&root, authority)?;
                }
                return Ok(());
            }
        }
        attempt::revoke_ticket_under(channel, authority);
        Ok(())
    })
}

#[derive(Default)]
pub(super) struct Retries {
    clear: Option<(HostedOwner, CodexEnd)>,
    successor: Option<Successor>,
}

impl Retries {
    pub(super) fn is_pending(&self) -> bool {
        self.clear.is_some() || self.successor.is_some()
    }

    fn persist_clear(
        &mut self,
        root: &std::path::Path,
        authority: &TmuxSourceAuthority<'_>,
    ) -> Result<(), String> {
        let Some((_, end)) = &self.clear else {
            return Ok(());
        };
        match codex_end::append(root, end)? {
            Appended::Durable => {
                let epoch = attempt::generation(end.channel, authority);
                if !attempt::install_ticket(end.channel, authority, epoch, &end.end_id) {
                    return Err("launch attempt overlaps clear".into());
                }
                self.clear = None;
                Ok(())
            }
            Appended::PublishedUnsynced(reason) => Err(reason),
        }
    }

    fn seal(&mut self, root: &std::path::Path, channel: u64) {
        let Some(successor) = &self.successor else {
            return;
        };
        match successor.seal(root, channel) {
            Ok(()) => self.successor = None,
            Err(reason) => tracing::warn!(
                channel,
                nonce = successor.context.execution_nonce,
                reason,
                "Herdr Codex clear successor was not recorded"
            ),
        }
    }
}

/// Owns the ticket before any store read, once the first fresh attempt has attached its source.
pub(crate) fn observe_successor(
    channel: u64,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    predecessor: Option<&HostedRecord>,
    context: &BindingContext,
    source: &SourceId,
) {
    let Some(id) = attempt::current(channel, &owner.logical_key) else {
        return;
    };
    with_tmux_source_authority(id.pane(), |authority| {
        let Some(end_id) = attempt::take_ticket_under(&id, authority) else {
            return;
        };
        let Some(HostedRecord::Known(row)) = predecessor else {
            return;
        };
        let Some(location) = &row.location else {
            return;
        };
        if row.state != HostedState::Retired
            || row.owner != *owner
            || location.execution_node != endpoint.execution_node
            || location.endpoint_config_key != endpoint.config_key
            || location.socket_addr != endpoint.socket_addr
            || location.named_session != endpoint.herdr_session
            || context.launch_mode != "fresh"
            || context.expected_native_session_id.is_some()
            || !attempt::bound_under(&id, authority, &context.execution_nonce)
        {
            return;
        }
        let Some(retries) = attempt::herdr_retries_under(channel, authority, false) else {
            return;
        };
        let mut retries = retries.lock().unwrap_or_else(|error| error.into_inner());
        retries.successor = Some(Successor {
            owner: owner.clone(),
            end_id,
            predecessor_nonce: row.execution_nonce.clone(),
            context: context.clone(),
            source: source.clone(),
        });
        retries.seal(id.root(), channel);
    });
}

/// A follow-up on the confirmed Bound execution may finish its own first seal.
pub(crate) fn retry_successor(channel: u64, owner: &HostedOwner, nonce: &str) {
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    with_tmux_source_authority(&owner.logical_key, |authority| {
        let Some(retries) = attempt::herdr_retries_under(channel, authority, false) else {
            return;
        };
        let mut retries = retries.lock().unwrap_or_else(|error| error.into_inner());
        if retries.successor.as_ref().is_some_and(|successor| {
            successor.owner == *owner && successor.context.execution_nonce == nonce
        }) {
            retries.seal(&root, channel);
        }
    });
}

struct Successor {
    owner: HostedOwner,
    end_id: String,
    predecessor_nonce: String,
    context: BindingContext,
    source: SourceId,
}

impl Successor {
    fn seal(&self, root: &std::path::Path, channel: u64) -> Result<(), String> {
        let end = codex_end::read(root, channel)?
            .into_iter()
            .find(|end| {
                end.end_id == self.end_id
                    && end.basis == EndBasis::HerdrClear
                    && end.execution_nonce == self.predecessor_nonce
            })
            .ok_or("the Herdr clear End is absent")?;
        let (context, source) = (&self.context, &self.source);
        let events = binding_events::records_strict(end.channel)
            .map_err(|error| error.to_string())?
            .map_err(|error| format!("binding log corrupt: {error:?}"))?;
        let rows: Vec<_> = events
            .iter()
            .filter(|event| event.seq > end.binding_seq && event.tmux_session == end.tmux_session)
            .collect();
        let first = rows.first().ok_or("successor has no binding")?;
        if first.cause != BindingCause::Startup || first.old.as_ref() != Some(&end.source) {
            return Err("first binding does not follow the cleared source".into());
        }
        let (binding_seq, bound) = producer::first_source(first, &rows, &context.execution_nonce)?;
        if bound != Some(source)
            || *source == end.source
            || verified_root(context, source)? != end.provider_root
        {
            return Err("first binding does not identify the fresh source".into());
        }
        let seal = SuccessorSeal {
            execution_nonce: context.execution_nonce.clone(),
            binding_seq,
            source: source.clone(),
            context: ContextSnapshot::from(context),
        };
        match codex_end::seal(root, channel, &end.end_id, &seal)? {
            Appended::Durable => Ok(()),
            Appended::PublishedUnsynced(reason) => Err(reason),
        }
    }
}

fn verified_root(
    context: &BindingContext,
    source: &SourceId,
) -> Result<std::path::PathBuf, String> {
    identity::verify_source_for(context, source, None).map_err(|error| match error {
        identity::SourceFailure::Pending(reason) | identity::SourceFailure::Rejected(reason) => {
            reason
        }
    })
}
