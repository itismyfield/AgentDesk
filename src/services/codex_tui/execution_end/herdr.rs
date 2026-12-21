//! Publishes the exact End and first fresh successor of a Herdr clear for writer retirement.

use std::path::{Path, PathBuf};

use super::{attempt, identity};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedOwner, HostedRecord, HostedState,
};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::tui_prompt_dedupe::binding_context::{self, BindingContext};
use crate::services::{
    session_host::{TmuxSourceAuthority, current_tmux_owner_marker, with_tmux_source_authority},
    tui_o::store::codex_end::{self, Appended, CodexEnd, ContextSnapshot, EndBasis, SuccessorSeal},
    tui_prompt_dedupe::binding_events::{self, BindingCause, BindingEvent, BindingTarget, SourceId, codex::settled},
};

/// The pane's settled native source must belong to this execution, even during cursor drain.
pub(crate) fn bound_source(
    channel: u64,
    execution: &HostedExecution,
) -> Result<settled::SettledSource, String> {
    if !owns_channel(channel, &execution.owner) {
        return Err("execution does not own this Codex channel".into());
    }
    settled::read_herdr(
        channel,
        &execution.owner.logical_key,
        &execution.execution_nonce,
    )
    .map_err(|error| format!("binding log unreadable: {error}"))?
    .ok_or_else(|| "execution has no settled native source".into())
}

fn owns_channel(channel: u64, owner: &HostedOwner) -> bool {
    owner.provider == "codex" && owner.channel_id == channel.to_string()
}

/// The caller holds the retirement exclusion and provides its pre-retire execution snapshot.
pub fn record_clear(channel: u64, execution: &HostedExecution) -> Result<(), String> {
    if !owns_channel(channel, &execution.owner) || execution.state != HostedState::Bound {
        return Ok(());
    }
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    with_tmux_source_authority(&execution.owner.logical_key, |authority| {
        attempt::revoke_ticket(channel, authority);
        let slot = attempt::herdr_pending(channel, authority, true)
            .ok_or("no capacity to retain Codex clear evidence")?;
        let mut pending = slot.lock().unwrap_or_else(|error| error.into_inner());
        *pending = None;
        let end = capture(channel, execution)?;
        *pending = Some(PendingPublication::End {
            owner: execution.owner.clone(),
            record: Box::new(end),
        });
        publish_end(&root, authority, &mut pending)
    })
}

fn capture(channel: u64, execution: &HostedExecution) -> Result<CodexEnd, String> {
    let settled = bound_source(channel, execution)?;
    let nonce = &execution.execution_nonce;
    let context = binding_context::execution_context("codex", nonce)?;
    let host = binding_context::stable_host_identity().ok_or("host unavailable")?;
    if context.channel_id != Some(channel)
        || context.tmux_session != execution.owner.logical_key
        || context.owner_runtime_root != current_tmux_owner_marker()
        || context.host.as_deref() != Some(host.as_str())
    {
        return Err("ended execution has a different binding context".into());
    }
    let provider_root =
        herdr_source_root(&context, &settled.source).map_err(|error| match error {
            identity::SourceFailure::Pending(reason)
            | identity::SourceFailure::Rejected(reason) => reason,
        })?;
    let now = chrono::Utc::now();
    Ok(CodexEnd {
        end_id: uuid::Uuid::new_v4().simple().to_string(),
        channel,
        provider: "codex".into(),
        tmux_session: execution.owner.logical_key.clone(),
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
    })
}

/// A repeated clear retries the exact unfinished End or revokes the previous clear's ticket.
pub fn clear_retired(channel: u64, execution: &HostedExecution) -> Result<(), String> {
    if !owns_channel(channel, &execution.owner) || execution.state != HostedState::Retired {
        return Ok(());
    }
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    with_tmux_source_authority(&execution.owner.logical_key, |authority| {
        if let Some(slot) = attempt::herdr_pending(channel, authority, false) {
            let mut pending = slot.lock().unwrap_or_else(|error| error.into_inner());
            match pending.as_ref() {
                Some(PendingPublication::End { owner, record })
                    if *owner == execution.owner
                        && record.execution_nonce == execution.execution_nonce =>
                {
                    return publish_end(&root, authority, &mut pending);
                }
                Some(PendingPublication::Seal(seal))
                    if seal.belongs_to(&execution.owner, &execution.execution_nonce) =>
                {
                    *pending = None;
                }
                _ => {}
            }
        }
        attempt::revoke_ticket(channel, authority);
        Ok(())
    })
}

pub(super) enum PendingPublication {
    End {
        owner: HostedOwner,
        record: Box<CodexEnd>,
    },
    Seal(Box<Successor>),
}

fn publish_end(
    root: &Path,
    authority: &TmuxSourceAuthority<'_>,
    pending: &mut Option<PendingPublication>,
) -> Result<(), String> {
    let Some(PendingPublication::End { record, .. }) = pending else {
        return Ok(());
    };
    if let Appended::PublishedUnsynced(reason) = codex_end::append(root, record)? {
        return Err(reason);
    }
    let epoch = attempt::generation(record.channel, authority);
    if !attempt::install_ticket(record.channel, authority, epoch, &record.end_id) {
        return Err("launch attempt overlaps clear".into());
    }
    *pending = None;
    Ok(())
}

/// A launch spends its claimed ticket as soon as its source is attached.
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
        let ticket = attempt::take_ticket_under(&id, authority);
        if !attempt::bound_under(&id, authority, &context.execution_nonce) {
            return;
        }
        let (Some(end_id), Some(HostedRecord::Known(row))) = (ticket, predecessor) else {
            return;
        };
        if row.state != HostedState::Retired
            || row.owner != *owner
            || context.launch_mode != "fresh"
            || context.expected_native_session_id.is_some()
            || !row.location.as_ref().is_some_and(|location| {
                location.host == "herdr"
                    && location.execution_node == endpoint.execution_node
                    && location.endpoint_config_key == endpoint.config_key
                    && location.socket_addr == endpoint.socket_addr
                    && location.named_session == endpoint.herdr_session
            })
        {
            return;
        }
        let Some(slot) = attempt::herdr_pending(channel, authority, false) else {
            return;
        };
        let mut pending = slot.lock().unwrap_or_else(|error| error.into_inner());
        *pending = Some(PendingPublication::Seal(Box::new(Successor {
            owner: owner.clone(),
            end_id,
            predecessor_nonce: row.execution_nonce.clone(),
            context: context.clone(),
            source: source.clone(),
        })));
        publish_seal(id.root(), channel, &mut pending);
    });
}

/// Only the already confirmed Bound successor can retry its own Seal.
pub(crate) fn retry_successor(channel: u64, owner: &HostedOwner, nonce: &str) {
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    with_tmux_source_authority(&owner.logical_key, |authority| {
        let Some(slot) = attempt::herdr_pending(channel, authority, false) else {
            return;
        };
        let mut pending = slot.lock().unwrap_or_else(|error| error.into_inner());
        if matches!(pending.as_ref(), Some(PendingPublication::Seal(seal)) if seal.belongs_to(owner, nonce))
        {
            publish_seal(&root, channel, &mut pending);
        }
    });
}

fn publish_seal(root: &Path, channel: u64, pending: &mut Option<PendingPublication>) {
    let Some(PendingPublication::Seal(seal)) = pending else {
        return;
    };
    let (retry, reason) = match seal.publish(root, channel) {
        Ok(()) => {
            *pending = None;
            return;
        }
        Err(SealFailure::Retry(reason)) => (true, reason),
        Err(SealFailure::Rejected(reason)) => (false, reason),
    };
    tracing::warn!(
        channel,
        nonce = seal.context.execution_nonce,
        %reason,
        "Herdr Codex clear successor was not recorded"
    );
    if !retry {
        *pending = None;
    }
}

enum SealFailure {
    Retry(String),
    Rejected(String),
}

pub(super) struct Successor {
    owner: HostedOwner,
    end_id: String,
    predecessor_nonce: String,
    context: BindingContext,
    source: SourceId,
}

impl Successor {
    fn belongs_to(&self, owner: &HostedOwner, nonce: &str) -> bool {
        self.owner == *owner && self.context.execution_nonce == nonce
    }

    fn publish(&self, root: &Path, channel: u64) -> Result<(), SealFailure> {
        use SealFailure::{Rejected, Retry};
        let end = codex_end::read(root, channel)
            .map_err(Retry)?
            .into_iter()
            .find(|end| {
                end.end_id == self.end_id
                    && end.basis == EndBasis::HerdrClear
                    && end.execution_nonce == self.predecessor_nonce
            })
            .ok_or_else(|| Rejected("the Herdr clear End is absent".into()))?;
        let events = binding_events::records_strict(channel)
            .map_err(|error| Retry(error.to_string()))?
            .map_err(|error| Rejected(format!("binding log corrupt: {error:?}")))?;
        let rows: Vec<_> = events
            .iter()
            .filter(|event| event.seq > end.binding_seq && event.tmux_session == end.tmux_session)
            .collect();
        let first = rows
            .first()
            .ok_or_else(|| Retry("successor has no binding".into()))?;
        if first.cause != BindingCause::Startup || first.old.as_ref() != Some(&end.source) {
            return Err(Rejected(
                "first binding does not follow the cleared source".into(),
            ));
        }
        let (binding_seq, bound) =
            first_source(first, &rows, &self.context.execution_nonce)
                .map_err(Rejected)?;
        if bound != Some(&self.source) || self.source == end.source {
            return Err(Rejected(
                "first binding does not identify the fresh source".into(),
            ));
        }
        let provider_root =
            herdr_source_root(&self.context, &self.source).map_err(|error| match error {
                identity::SourceFailure::Pending(reason) => Retry(reason),
                identity::SourceFailure::Rejected(reason) => Rejected(reason),
            })?;
        if provider_root != end.provider_root {
            return Err(Rejected(
                "fresh source has a different provider root".into(),
            ));
        }
        let seal = SuccessorSeal {
            execution_nonce: self.context.execution_nonce.clone(),
            binding_seq,
            source: self.source.clone(),
            context: ContextSnapshot::from(&self.context),
        };
        match codex_end::seal(root, channel, &end.end_id, &seal).map_err(Retry)? {
            Appended::Durable => Ok(()),
            Appended::PublishedUnsynced(reason) => Err(Retry(reason)),
        }
    }
}

fn herdr_source_root(
    context: &BindingContext,
    source: &SourceId,
) -> Result<PathBuf, identity::SourceFailure> {
    identity::verify_source_for(context, source, None)
}

fn first_source<'a>(
    first: &'a BindingEvent,
    rows: &[&'a BindingEvent],
    nonce: &str,
) -> Result<(u64, Option<&'a SourceId>), String> {
    let same_execution = |row: &&BindingEvent| {
        row.provider == "codex" && row.execution_nonce.as_deref() == Some(nonce)
    };
    if rows.iter().any(|row| !same_execution(row)) {
        return Err("successor binding execution changed".into());
    }
    match &first.new {
        BindingTarget::Source(source) if rows.len() == 1 => Ok((first.seq, Some(source))),
        BindingTarget::Pending {
            payload_session_id,
            payload_transcript_path,
        } => {
            let Some(resolved) = rows.get(1) else {
                return Ok((first.seq, None));
            };
            match &resolved.new {
                BindingTarget::Resolved {
                    pending_seq,
                    source,
                } if *pending_seq == first.seq
                    && rows.len() == 2
                    && payload_session_id == &source.session_id
                    && payload_transcript_path
                        .as_deref()
                        .is_some_and(|path| std::path::Path::new(path) == source.path) =>
                {
                    Ok((resolved.seq, Some(source)))
                }
                _ => Err("first Pending was not exactly resolved".into()),
            }
        }
        _ => Err("first binding is not an exact fresh source".into()),
    }
}
