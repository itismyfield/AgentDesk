//! Takes an exact Herdr clear through the same durable End and writer retirement as a native clear.

use super::{attempt, identity, producer};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedOwner, HostedRecord, HostedState,
};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::tmux_common::{current_tmux_owner_marker, with_tmux_source_authority};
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
        match codex_end::append(&root, &record)? {
            Appended::Durable => {
                let epoch = attempt::generation(channel, authority);
                attempt::install_ticket(channel, authority, epoch, &record.end_id)
                    .then_some(())
                    .ok_or_else(|| "launch attempt overlaps clear".into())
            }
            Appended::PublishedUnsynced(reason) => Err(reason),
        }
    })
}

/// A new clear of a previously retired execution supersedes its unclaimed successor.
pub fn forget_ticket(channel: u64, execution: &HostedExecution) {
    if execution.owner.provider == "codex" && execution.owner.channel_id == channel.to_string() {
        with_tmux_source_authority(&execution.owner.logical_key, |authority| {
            attempt::forget_ticket(channel, authority);
        });
    }
}

pub fn clear_retired(channel: u64, execution: &HostedExecution) -> Result<(), String> {
    forget_ticket(channel, execution);
    Ok(())
}

pub(crate) fn observe_successor(
    channel: u64,
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    predecessor: Option<&HostedRecord>,
    context: &BindingContext,
    source: &SourceId,
) {
    if let Some(claim) = Claim::take(channel, owner, endpoint, predecessor) {
        claim.seal(context, source);
    }
}

pub(crate) fn retry_successor(_channel: u64, _owner: &HostedOwner, _nonce: &str) {}

pub(crate) struct Claim {
    attempt: attempt::AttemptId,
    end: CodexEnd,
}

impl Claim {
    /// Spends the ticket on entry, including when this attempt is refused or resumes a session.
    pub(crate) fn take(
        channel: u64,
        owner: &HostedOwner,
        endpoint: &HerdrLaunchEndpoint,
        predecessor: Option<&HostedRecord>,
    ) -> Option<Self> {
        let attempt = attempt::current(channel, &owner.logical_key)?;
        let id = attempt::take_ticket(&attempt)?;
        let Some(HostedRecord::Known(row)) = predecessor else {
            return None;
        };
        let location = row.location.as_ref()?;
        if row.state != HostedState::Retired
            || row.owner != *owner
            || location.execution_node != endpoint.execution_node
            || location.endpoint_config_key != endpoint.config_key
            || location.socket_addr != endpoint.socket_addr
            || location.named_session != endpoint.herdr_session
        {
            return None;
        }
        let end = codex_end::read(attempt.root(), channel)
            .ok()?
            .into_iter()
            .find(|end| {
                end.end_id == id
                    && end.basis == EndBasis::HerdrClear
                    && end.execution_nonce == row.execution_nonce
            })?;
        Some(Self { attempt, end })
    }

    /// The newly created pane attached its first durable binding before this can seal the hop.
    pub(crate) fn seal(self, context: &BindingContext, source: &SourceId) {
        if context.launch_mode != "fresh" || context.expected_native_session_id.is_some() {
            return;
        }
        let nonce = &context.execution_nonce;
        let result = with_tmux_source_authority(self.attempt.pane(), |authority| {
            if !attempt::bound_under(&self.attempt, authority, nonce) {
                return Err("successor attempt changed".into());
            }
            self.seal_bound(context, source)
        });
        if let Err(reason) = result {
            tracing::warn!(
                channel = self.end.channel,
                nonce,
                reason,
                "Herdr Codex clear successor was not recorded"
            );
        }
    }

    fn seal_bound(&self, context: &BindingContext, source: &SourceId) -> Result<(), String> {
        let end = &self.end;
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
        match codex_end::seal(self.attempt.root(), end.channel, &end.end_id, &seal)? {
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
