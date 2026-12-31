use std::cell::RefCell;
use std::path::Path;

use sqlx::PgPool;

use super::host_reconcile::{HostReconcile, reconcile_hosted};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedLookup, HostedObservation, HostedOwner, HostedRecord, HostedState,
    bind_published_source_pg,
};
use crate::services::claude::hosted_turn::load;
use crate::services::session_host::{ServerWitness, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::pane_registration::{
    register_claude_pane_under_source_authority,
    register_restored_codex_pane_under_source_authority,
};
use crate::services::tui_prompt_dedupe::{self as dedupe, Persisted, Record, TuiRuntimeBinding};
use crate::services::{agent_protocol::RuntimeHandoffKind, session_host::HostedExecutionMatch};
use crate::services::{
    session_host::{self, HostedEndpointId, HostedExecutionReader, HostedPaneReading},
    tui_prompt_dedupe::binding_events::{self, BindingEvent, BindingTarget, SourceId},
};
use dedupe::withhold_hosted_execution;
use dedupe::{admit_hosted_execution, runtime_binding_for_tmux_session_under_source_authority};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedSourceAttach {
    NotHosted,
    Refused(HostReconcile),
    OutsideScope,
    NoBaseline,
    AwaitingClear,
    NotPublished,
    SourceUnproven,
    Published {
        bound: bool,
        agent_agrees: Option<bool>,
    },
}

pub fn claude_tui_rehydrated_binding(
    session_id: &str,
    transcript_path: &Path,
) -> TuiRuntimeBinding {
    TuiRuntimeBinding::claude(
        transcript_path.display().to_string(),
        Some(session_id.to_owned()),
        std::fs::metadata(transcript_path).map_or(0, |meta| meta.len()),
    )
}

struct Recorded<'a> {
    reader: &'a dyn HostedExecutionReader,
    agent: RefCell<Option<String>>,
    peer: RefCell<Option<ServerWitness>>,
}

impl HostedExecutionReader for Recorded<'_> {
    fn endpoint(&self) -> Option<&HostedEndpointId> {
        self.reader.endpoint()
    }

    fn read_pane(&self, pane_id: &str) -> HostedPaneReading {
        let (reading, peer) = self.reader.read_pane_with_peer(pane_id);
        self.peer.replace(peer);
        if let HostedPaneReading::Present(evidence) = &reading {
            self.agent.replace(evidence.agent_session_id.clone());
        }
        reading
    }
}

async fn reconcile(
    pool: &PgPool,
    owner: &HostedOwner,
    reader: &dyn HostedExecutionReader,
) -> (HostReconcile, Option<String>, Option<String>) {
    let lookup = load(pool, owner).await;
    let (verdict, agent, _) = witnessed(&lookup, reader);
    let nonce = match lookup {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) => Some(record.execution_nonce),
            _ => None,
        },
        _ => None,
    };
    (verdict, nonce, agent)
}

fn witnessed(
    lookup: &HostedLookup,
    reader: &dyn HostedExecutionReader,
) -> (HostReconcile, Option<String>, Option<ServerWitness>) {
    let recorded = Recorded {
        reader,
        agent: RefCell::new(None),
        peer: RefCell::new(None),
    };
    let verdict = reconcile_hosted(lookup, &recorded);
    (
        verdict,
        recorded.agent.into_inner(),
        recorded.peer.into_inner(),
    )
}

fn pane_record(channel: u64, logical: &str) -> Option<BindingEvent> {
    binding_events::latest_logged_read(channel, logical)
        .ok()
        .flatten()
}

fn source_of(event: &BindingEvent, nonce: &str) -> Option<SourceId> {
    match &event.new {
        _ if event.execution_nonce.as_deref() != Some(nonce) => None,
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
            Some(source.clone())
        }
        _ => None,
    }
}

fn nonce_baseline(channel: u64, logical: &str, nonce: &str) -> Option<SourceId> {
    source_of(&pane_record(channel, logical)?, nonce)
}

fn awaits_own_clear(channel: u64, logical: &str, nonce: &str) -> bool {
    crate::services::claude::hosted_turn::awaited_clear(channel, logical, nonce).is_some()
}

fn live_is(live: &TuiRuntimeBinding, source: &SourceId) -> bool {
    live.session_id.as_deref() == Some(source.session_id.as_str())
        && Path::new(&live.output_path) == source.path
}

fn agent_agrees(agent: Option<String>, source: Option<&SourceId>) -> Option<bool> {
    agent.map(|agent| source.is_some_and(|source| source.session_id == agent))
}

pub async fn attach_launched_hosted_source(
    pool: &PgPool,
    owner: &HostedOwner,
    channel: u64,
    nonce: &str,
    session_id: &str,
    transcript: &Path,
    reader: &dyn HostedExecutionReader,
) -> HostedSourceAttach {
    let logical = owner.logical_key.as_str();
    let (verdict, row_nonce, agent) = reconcile(pool, owner, reader).await;
    match verdict {
        HostReconcile::NotHosted => return HostedSourceAttach::NotHosted,
        HostReconcile::Pending(HostedExecutionMatch::Match)
            if row_nonce.as_deref() == Some(nonce) => {}
        verdict => {
            withhold_hosted_execution(logical, Some(nonce));
            return HostedSourceAttach::Refused(verdict);
        }
    }
    let binding = claude_tui_rehydrated_binding(session_id, transcript);
    dedupe::register_tmux_channel(logical, channel);
    let child = matches!(
        session_host::thread_host::parent_policy_for(channel, &owner.provider),
        session_host::thread_host::PolicyHost::Hosted {
            via_parent: Some(_),
            ..
        }
    ) && !dedupe::binding_context::execution_context("claude", nonce)
        .is_ok_and(|context| context.launch_mode == "resume");
    let published = with_tmux_source_authority(logical, |authority| {
        if session_host::execution_closing(nonce) {
            return false;
        }
        if child {
            return register_claude_pane_under_source_authority(
                authority,
                channel,
                binding,
                Record::AwaitFirst,
            )
            .is_some_and(Persisted::published);
        }
        dedupe::register_launched_tmux_runtime_binding_under_source_authority(authority, binding)
    });
    if !published {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::NotPublished;
    }
    admit_hosted_execution(logical, nonce);
    let Some((_, observed)) = own_live(load(pool, owner).await, owner, nonce) else {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::NotPublished;
    };
    if child {
        return HostedSourceAttach::Published {
            bound: false,
            agent_agrees: agent.map(|id| id == session_id),
        };
    }
    let baseline = nonce_baseline(channel, logical, nonce);
    let bound = if let Some(source) = &baseline {
        let proof = (
            source.session_id.as_str(),
            source.path.as_path(),
            (source.dev, source.ino),
        );
        bind_published_source_pg(pool, &observed, owner, nonce, Some(proof)).await
            == Ok(HostedCasOutcome::Written)
    } else {
        false
    };
    let agent_agrees = agent_agrees(agent, baseline.as_ref());
    HostedSourceAttach::Published {
        bound,
        agent_agrees,
    }
}

pub async fn attach_launched_codex_hosted_source(
    pool: &PgPool,
    owner: &HostedOwner,
    channel: u64,
    nonce: &str,
    source: &SourceId,
    reader: &dyn HostedExecutionReader,
) -> HostedSourceAttach {
    let logical = owner.logical_key.as_str();
    let (verdict, row_nonce, agent) = reconcile(pool, owner, reader).await;
    let bound = match verdict {
        HostReconcile::NotHosted => return HostedSourceAttach::NotHosted,
        _ if row_nonce.as_deref() != Some(nonce) => None,
        HostReconcile::Pending(HostedExecutionMatch::Match) => Some(false),
        HostReconcile::Hosted(HostedExecutionMatch::Match) => Some(true),
        _ => None,
    };
    if bound.is_none() {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::Refused(verdict);
    }
    let baseline = nonce_baseline(channel, logical, nonce);
    let order = dedupe::hosted_listing_order(logical);
    let live = {
        let _listed = order.lock().unwrap_or_else(|p| p.into_inner());
        with_tmux_source_authority(logical, |authority| {
            let current = || runtime_binding_for_tmux_session_under_source_authority(authority);
            current().or_else(|| {
                let binding = (baseline.as_ref() == Some(source))
                    .then(|| codex_restored_binding(logical, source))
                    .flatten()?;
                dedupe::admit_hosted_execution_under_source_authority(authority, nonce)
                    .then(|| {
                        register_restored_codex_pane_under_source_authority(
                            authority,
                            channel,
                            binding,
                            source.clone(),
                        )
                    })
                    .flatten()
                    .filter(|persisted| persisted.published())
                    .and_then(|_| current())
            })
        })
    };
    let live = live.filter(|live| live.runtime_kind == RuntimeHandoffKind::CodexTui);
    if baseline.as_ref() != Some(source) || !live.is_some_and(|live| live_is(&live, source)) {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::NotPublished;
    }
    admit_hosted_execution(logical, nonce);
    if !bound_after_admit(pool, owner, nonce, source).await {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::NotPublished;
    }
    HostedSourceAttach::Published {
        bound: true,
        agent_agrees: agent_agrees(agent, baseline.as_ref()),
    }
}

fn own_live(
    lookup: HostedLookup,
    owner: &HostedOwner,
    nonce: &str,
) -> Option<(HostedState, HostedObservation)> {
    let HostedLookup::Found(observed) = lookup else {
        return None;
    };
    let state = match &observed.record {
        HostedRecord::Known(record)
            if record.owner == *owner && record.execution_nonce == nonce =>
        {
            record.state
        }
        _ => return None,
    };
    matches!(state, HostedState::Pending | HostedState::Bound).then_some((state, observed))
}

async fn bound_after_admit(
    pool: &PgPool,
    owner: &HostedOwner,
    nonce: &str,
    source: &SourceId,
) -> bool {
    let current = |lookup: HostedLookup| own_live(lookup, owner, nonce);
    match current(load(pool, owner).await) {
        Some((HostedState::Bound, _)) => true,
        Some((HostedState::Pending, observed)) => {
            let proof = (
                source.session_id.as_str(),
                source.path.as_path(),
                (source.dev, source.ino),
            );
            match bind_published_source_pg(pool, &observed, owner, nonce, Some(proof)).await {
                Ok(HostedCasOutcome::Written) => true,
                Ok(HostedCasOutcome::Stale) => matches!(
                    current(load(pool, owner).await),
                    Some((HostedState::Bound, _))
                ),
                Err(_) => false,
            }
        }
        _ => false,
    }
}

fn codex_restored_binding(logical: &str, source: &SourceId) -> Option<TuiRuntimeBinding> {
    super::codex_marker::codex_tui_rehydrated_binding_from_rollout_path(
        logical,
        &source.path,
        Some(source.session_id.clone()),
    )
}

pub async fn attach_restarted_hosted_source(
    pool: &PgPool,
    found: &HostedObservation,
    channel: u64,
    reader: &(dyn HostedExecutionReader + Sync),
) -> HostedSourceAttach {
    let stored = match &found.record {
        HostedRecord::Legacy => return HostedSourceAttach::NotHosted,
        HostedRecord::Known(stored) if stored.owner.channel_id == channel.to_string() => stored,
        _ => return HostedSourceAttach::NotPublished,
    };
    let owner = &stored.owner;
    let logical = owner.logical_key.as_str();
    let observed = HostedLookup::Found(found.clone());
    let nonce = stored.execution_nonce.as_str();
    let baseline = pane_record(channel, logical);
    let (verdict, agent, peer) = witnessed(&observed, reader);
    if !verdict.admits_reconnect() {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::Refused(verdict);
    }
    let codex = owner.provider == "codex";
    let source = baseline
        .as_ref()
        .filter(|event| event.provider == owner.provider)
        .and_then(|event| source_of(event, nonce));
    let clearing = !codex && source.is_none() && awaits_own_clear(channel, logical, nonce);
    let checked = load(pool, owner).await;
    if checked != observed {
        return HostedSourceAttach::NotPublished;
    }
    let (confirmed, _, current_peer) = witnessed(&checked, reader);
    if !confirmed.admits_reconnect() {
        withhold_hosted_execution(logical, Some(nonce));
        return HostedSourceAttach::Refused(confirmed);
    }
    if peer.is_none() || current_peer != peer {
        return HostedSourceAttach::NotPublished;
    }
    let order = dedupe::hosted_listing_order(logical);
    let listed = match order.try_lock() {
        Ok(lock) => lock,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return HostedSourceAttach::NotPublished,
    };
    let attached = session_host::try_with_tmux_source_authority(logical, |authority| {
        if !reader.reconnect_scope_matches() {
            return HostedSourceAttach::OutsideScope;
        }
        if !reader.reconnect_scope_is_current()
            || session_host::execution_closing(nonce)
            || dedupe::hosted_listing(logical).is_some_and(|(current, _)| current != nonce)
            || pane_record(channel, logical) != baseline
        {
            return HostedSourceAttach::NotPublished;
        }
        if !session_host::restore_execution_fence(stored) {
            return HostedSourceAttach::NotPublished;
        }
        let admit = || {
            reader.reconnect_scope_is_current()
                && dedupe::admit_hosted_execution_under_source_authority(authority, nonce)
        };
        let Some(source) = source else {
            let awaiting_clear = clearing && awaits_own_clear(channel, logical, nonce);
            if awaiting_clear && admit() {
                return HostedSourceAttach::AwaitingClear;
            }
            dedupe::withhold_hosted_execution_under_source_authority(authority, nonce);
            return if awaiting_clear
                || (codex && dedupe::restore_pending_codex_hosted_source(authority, channel, nonce))
            {
                HostedSourceAttach::NotPublished
            } else {
                HostedSourceAttach::NoBaseline
            };
        };
        let binding = match runtime_binding_for_tmux_session_under_source_authority(authority) {
            None if codex => match codex_restored_binding(logical, &source) {
                Some(binding) => binding,
                None => {
                    dedupe::withhold_hosted_execution_under_source_authority(authority, nonce);
                    return HostedSourceAttach::NotPublished;
                }
            },
            None => claude_tui_rehydrated_binding(&source.session_id, &source.path),
            Some(live) if live_is(&live, &source) => live,
            Some(_) => {
                dedupe::withhold_hosted_execution_under_source_authority(authority, nonce);
                return HostedSourceAttach::NotPublished;
            }
        };
        let agent_agrees = agent_agrees(agent, Some(&source));
        let register = || {
            if codex {
                register_restored_codex_pane_under_source_authority(
                    authority, channel, binding, source,
                )
            } else {
                register_claude_pane_under_source_authority(
                    authority,
                    channel,
                    binding,
                    Record::RestoreLogged(source),
                )
            }
        };
        let persisted = admit().then(register).flatten();
        if persisted.is_some_and(Persisted::published) {
            return HostedSourceAttach::Published {
                bound: true,
                agent_agrees,
            };
        }
        dedupe::withhold_hosted_execution_under_source_authority(authority, nonce);
        match persisted {
            Some(Persisted::Recheck) if !codex => HostedSourceAttach::SourceUnproven,
            _ => HostedSourceAttach::NotPublished,
        }
    });
    drop(listed);
    attached.unwrap_or(HostedSourceAttach::NotPublished)
}
