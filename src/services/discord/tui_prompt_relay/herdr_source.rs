//! A Herdr Claude pane's source is registered under its logical key, through the binding log's
//! append-before-publish path, only for an admitted execution; a refusal withholds hook switches.
//! A Codex pane's source is the one its own hook published; an attach or restart only confirms it.
#![cfg_attr(not(test), allow(dead_code))]

use std::cell::RefCell;
use std::path::Path;

use sqlx::PgPool;

use super::super::recovery_engine::host_reconcile::{HostReconcile, reconcile_hosted};
use super::launch_script::claude_tui_rehydrated_binding;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedCasOutcome, HostedLookup, HostedLookupKey, HostedObservation, HostedOwner, HostedRecord,
    HostedState, bind_published_source_pg, load_hosted_execution_pg,
};
use crate::services::session_host::{ServerWitness, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::pane_registration::{
    register_claude_pane_under_source_authority,
    register_restored_codex_pane_under_source_authority,
};
use crate::services::tui_prompt_dedupe::{self as dedupe, Persisted, Record, TuiRuntimeBinding};
use crate::services::{agent_protocol::RuntimeHandoffKind, session_host::HerdrExecutionMatch};
use crate::services::{
    session_host::{self, HerdrEndpointId, HerdrExecutionReader, HerdrPaneReading},
    tui_prompt_dedupe::binding_events::{self, BindingEvent, BindingTarget, SourceId},
};
use dedupe::withhold_herdr_execution;
use dedupe::{admit_herdr_execution, runtime_binding_for_tmux_session_under_source_authority};

pub(in crate::services::discord) use super::super::recovery_engine::herdr_attach::HerdrSourceAttach;

/// The caller's reader, keeping the agent session of the pane read the verdict came from.
struct Recorded<'a> {
    reader: &'a dyn HerdrExecutionReader,
    agent: RefCell<Option<String>>,
    peer: RefCell<Option<ServerWitness>>,
}

impl HerdrExecutionReader for Recorded<'_> {
    fn endpoint(&self) -> Option<&HerdrEndpointId> {
        self.reader.endpoint()
    }

    fn read_pane(&self, pane_id: &str) -> HerdrPaneReading {
        let (reading, peer) = self.reader.read_pane_with_peer(pane_id);
        self.peer.replace(peer);
        if let HerdrPaneReading::Present(evidence) = &reading {
            self.agent.replace(evidence.agent_session_id.clone());
        }
        reading
    }
}

async fn load(pool: &PgPool, owner: &HostedOwner) -> HostedLookup {
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &owner.discord_token_hash,
        channel_id: &owner.channel_id,
    };
    let provider = &owner.provider;
    load_hosted_execution_pg(pool, HostedLookupKey::Canonical { provider, identity }).await
}

/// The verdict, the row's execution nonce and the agent session Herdr reported for its pane.
async fn reconcile(
    pool: &PgPool,
    owner: &HostedOwner,
    reader: &dyn HerdrExecutionReader,
) -> (HostReconcile, Option<String>, Option<String>, HostedLookup) {
    let lookup = load(pool, owner).await;
    let (verdict, agent, _) = witnessed(&lookup, reader);
    let nonce = match &lookup {
        HostedLookup::Found(found) => match &found.record {
            HostedRecord::Known(record) => Some(record.execution_nonce.clone()),
            _ => None,
        },
        _ => None,
    };
    (verdict, nonce, agent, lookup)
}

fn witnessed(
    lookup: &HostedLookup,
    reader: &dyn HerdrExecutionReader,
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

/// The pane's logged records in order; refusal audits do not move the pane.
fn pane_records(channel: u64, logical: &str) -> Vec<BindingEvent> {
    let events = binding_events::binding_events_since(channel, 0).unwrap_or_default();
    let moved = |event: &BindingEvent| !matches!(event.new, BindingTarget::Rejected { .. });
    let pane = events
        .into_iter()
        .filter(|event| event.tmux_session == logical);
    pane.filter(moved).collect()
}

/// The source `event` names when execution `nonce` logged it.
fn source_of(event: &BindingEvent, nonce: &str) -> Option<SourceId> {
    match &event.new {
        _ if event.execution_nonce.as_deref() != Some(nonce) => None,
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
            Some(source.clone())
        }
        _ => None,
    }
}

/// The pane's latest logged source when execution `nonce` logged it; a later Pending or another
/// execution's record leaves none.
fn nonce_baseline(channel: u64, logical: &str, nonce: &str) -> Option<SourceId> {
    source_of(pane_records(channel, logical).last()?, nonce)
}

/// Whether execution `nonce`'s own clear Pending awaits its next prompt; no Herdr pane is off unix.
fn awaits_own_clear(channel: u64, logical: &str, nonce: &str) -> bool {
    #[cfg(unix)]
    let awaits = crate::services::claude::herdr_turn::awaited_clear(channel, logical, nonce);
    #[cfg(not(unix))]
    let awaits = {
        let _ = (channel, logical, nonce);
        None::<()>
    };
    awaits.is_some()
}

fn live_is(live: &TuiRuntimeBinding, source: &SourceId) -> bool {
    live.session_id.as_deref() == Some(source.session_id.as_str())
        && Path::new(&live.output_path) == source.path
}

fn agent_agrees(agent: Option<String>, source: Option<&SourceId>) -> Option<bool> {
    agent.map(|agent| source.is_some_and(|source| source.session_id == agent))
}

/// Attaches launch `nonce`'s native session only for its own matched Pending execution; the row turns
/// Bound once the log names this execution's source, so a cold start or old-source resume waits.
pub(in crate::services::discord) async fn attach_launched_herdr_source(
    pool: &PgPool,
    owner: &HostedOwner,
    channel: u64,
    nonce: &str,
    session_id: &str,
    transcript: &Path,
    reader: &dyn HerdrExecutionReader,
) -> HerdrSourceAttach {
    let logical = owner.logical_key.as_str();
    let (verdict, row_nonce, agent, _) = reconcile(pool, owner, reader).await;
    match verdict {
        HostReconcile::Legacy => return HerdrSourceAttach::NotHerdr,
        HostReconcile::Pending(HerdrExecutionMatch::Match)
            if row_nonce.as_deref() == Some(nonce) => {}
        verdict => {
            // Only this launch's execution is withheld; a newer one keeps its own gate.
            withhold_herdr_execution(logical, Some(nonce));
            return HerdrSourceAttach::Refused(verdict);
        }
    }
    // The tmux launch handoff's registration, naming the launched native session.
    let binding = TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::ClaudeTui,
        output_path: transcript.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session_id.to_owned()),
        last_offset: std::fs::metadata(transcript).map_or(0, |meta| meta.len()),
        relay_last_offset: None,
    };
    dedupe::register_tmux_channel(logical, channel);
    // A termination that chose this execution publishes and binds nothing of it.
    let child = matches!(
        session_host::thread_host::parent_policy(channel),
        session_host::thread_host::PolicyHost::Herdr {
            via_parent: Some(_),
            ..
        }
    );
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
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::NotPublished;
    }
    admit_herdr_execution(logical, nonce);
    // A retire or another launch since the reconcile read must not leave this execution admitted.
    let Some((_, observed)) = own_live(load(pool, owner).await, owner, nonce) else {
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::NotPublished;
    };
    if child {
        return HerdrSourceAttach::Published {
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
    HerdrSourceAttach::Published {
        bound,
        agent_agrees,
    }
}

/// Attaches Codex launch `nonce` to the source its own hook published, while it is the pane's
/// latest and live one; nothing is published here, so no binding event or cursor moves.
pub(in crate::services::discord) async fn attach_launched_codex_herdr_source(
    pool: &PgPool,
    owner: &HostedOwner,
    channel: u64,
    nonce: &str,
    source: &SourceId,
    reader: &dyn HerdrExecutionReader,
) -> HerdrSourceAttach {
    let logical = owner.logical_key.as_str();
    let (verdict, row_nonce, agent, _) = reconcile(pool, owner, reader).await;
    let bound = match verdict {
        HostReconcile::Legacy => return HerdrSourceAttach::NotHerdr,
        _ if row_nonce.as_deref() != Some(nonce) => None,
        HostReconcile::Pending(HerdrExecutionMatch::Match) => Some(false),
        HostReconcile::Herdr(HerdrExecutionMatch::Match) => Some(true),
        _ => None,
    };
    if bound.is_none() {
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::Refused(verdict);
    }
    let baseline = nonce_baseline(channel, logical, nonce);
    let order = dedupe::herdr_listing_order(logical);
    let live = {
        let _listed = order.lock().unwrap_or_else(|p| p.into_inner());
        with_tmux_source_authority(logical, |authority| {
            let current = || runtime_binding_for_tmux_session_under_source_authority(authority);
            current().or_else(|| {
                let binding = (baseline.as_ref() == Some(source))
                    .then(|| codex_restored_binding(logical, source))
                    .flatten()?;
                dedupe::admit_herdr_execution_under_source_authority(authority, nonce)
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
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::NotPublished;
    }
    admit_herdr_execution(logical, nonce);
    // A retire or another launch since the reconcile read must not leave this execution admitted.
    if !bound_after_admit(pool, owner, nonce, source).await {
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::NotPublished;
    }
    HerdrSourceAttach::Published {
        bound: true,
        agent_agrees: agent_agrees(agent, baseline.as_ref()),
    }
}

/// The row read as `owner`'s execution `nonce` while it is Pending or Bound, with its state.
fn own_live(
    lookup: HostedLookup,
    owner: &HostedOwner,
    nonce: &str,
) -> Option<(
    HostedState,
    crate::db::dispatched_sessions::hosted_execution::HostedObservation,
)> {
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

/// Whether the row now holds `owner`'s execution `nonce` Bound, binding it from Pending; a stale
/// bind counts only when another attach bound this same execution first.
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

/// The binding a restart restores for a Codex source, read from its rollout's current end; no
/// Herdr pane runs off unix.
fn codex_restored_binding(logical: &str, source: &SourceId) -> Option<TuiRuntimeBinding> {
    #[cfg(unix)]
    let binding = super::rehydration::codex_tui_rehydrated_binding_from_rollout_path(
        logical,
        &source.path,
        Some(source.session_id.clone()),
    );
    #[cfg(not(unix))]
    let binding = {
        let _ = (logical, source);
        None
    };
    binding
}

/// Re-attaches a Bound execution after a restart: only a confirmed match restores the source the
/// log names for that execution, and only while its path still names that same file. A Claude
/// execution's own pending clear admits input without restoring a source; Codex has no clear.
pub(in crate::services::discord) async fn attach_restarted_herdr_source(
    pool: &PgPool,
    found: &HostedObservation,
    channel: u64,
    reader: &(dyn HerdrExecutionReader + Sync),
) -> HerdrSourceAttach {
    let stored = match &found.record {
        HostedRecord::Legacy => return HerdrSourceAttach::NotHerdr,
        HostedRecord::Known(stored) if stored.owner.channel_id == channel.to_string() => stored,
        _ => return HerdrSourceAttach::NotPublished,
    };
    let owner = &stored.owner;
    let logical = owner.logical_key.as_str();
    let observed = HostedLookup::Found(found.clone());
    let nonce = stored.execution_nonce.as_str();
    let baseline = pane_records(channel, logical).pop();
    let (verdict, agent, peer) = witnessed(&observed, reader);
    if !verdict.admits_reconnect() {
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::Refused(verdict);
    }
    let codex = owner.provider == "codex";
    let source = baseline
        .as_ref()
        .filter(|event| event.provider == owner.provider)
        .and_then(|event| source_of(event, nonce));
    let clearing = !codex && source.is_none() && awaits_own_clear(channel, logical, nonce);
    let checked = load(pool, owner).await;
    if checked != observed {
        return HerdrSourceAttach::NotPublished;
    }
    let (confirmed, _, current_peer) = witnessed(&checked, reader);
    if !confirmed.admits_reconnect() {
        withhold_herdr_execution(logical, Some(nonce));
        return HerdrSourceAttach::Refused(confirmed);
    }
    if peer.is_none() || current_peer != peer {
        return HerdrSourceAttach::NotPublished;
    }
    let order = dedupe::herdr_listing_order(logical);
    let listed = match order.try_lock() {
        Ok(lock) => lock,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return HerdrSourceAttach::NotPublished,
    };
    let attached = session_host::try_with_tmux_source_authority(logical, |authority| {
        if !reader.reconnect_scope_matches() {
            return HerdrSourceAttach::OutsideScope;
        }
        if !reader.reconnect_scope_is_current()
            || session_host::execution_closing(nonce)
            || dedupe::herdr_listing(logical).is_some_and(|(current, _)| current != nonce)
            || pane_records(channel, logical).last() != baseline.as_ref()
        {
            return HerdrSourceAttach::NotPublished;
        }
        if !session_host::restore_execution_fence(stored) {
            return HerdrSourceAttach::NotPublished;
        }
        let admit = || {
            reader.reconnect_scope_is_current()
                && dedupe::admit_herdr_execution_under_source_authority(authority, nonce)
        };
        let Some(source) = source else {
            let awaiting_clear = clearing && awaits_own_clear(channel, logical, nonce);
            if awaiting_clear && admit() {
                return HerdrSourceAttach::AwaitingClear;
            }
            dedupe::withhold_herdr_execution_under_source_authority(authority, nonce);
            return if awaiting_clear {
                HerdrSourceAttach::NotPublished
            } else {
                HerdrSourceAttach::NoBaseline
            };
        };
        let binding = match runtime_binding_for_tmux_session_under_source_authority(authority) {
            None if codex => match codex_restored_binding(logical, &source) {
                Some(binding) => binding,
                None => {
                    dedupe::withhold_herdr_execution_under_source_authority(authority, nonce);
                    return HerdrSourceAttach::NotPublished;
                }
            },
            None => claude_tui_rehydrated_binding(&source.session_id, &source.path),
            Some(live) if live_is(&live, &source) => live,
            Some(_) => {
                dedupe::withhold_herdr_execution_under_source_authority(authority, nonce);
                return HerdrSourceAttach::NotPublished;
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
            return HerdrSourceAttach::Published {
                bound: true,
                agent_agrees,
            };
        }
        dedupe::withhold_herdr_execution_under_source_authority(authority, nonce);
        match persisted {
            Some(Persisted::Recheck) if !codex => HerdrSourceAttach::SourceUnproven,
            _ => HerdrSourceAttach::NotPublished,
        }
    });
    drop(listed);
    attached.unwrap_or(HerdrSourceAttach::NotPublished)
}

#[cfg(test)]
#[path = "herdr_source_tests.rs"]
pub(crate) mod tests;
