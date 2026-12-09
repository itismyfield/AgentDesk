//! A channel's first activation: the init it starts from, written only under the gate's admission
//! and only unless Legacy took it.
//! A Codex channel may start with no source bound yet, or over sources holding only metadata.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::watch;

use super::{
    Custody, HostIo, ReadinessClaim, hold, owned_now, release, stop, unless_stopped, until_owned,
};
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::capture::{FileMatch, file_match};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::{ChannelStore, InitSource, OStore};
use crate::services::tui_o::writer::activation::{self, ActivationFacts};
use crate::services::tui_o::writer::adoption::{self, LegacyView, logged};
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::codex_adoption::scan::{Scanned, scan};
use crate::services::tui_o::writer::codex_adoption::{Parse, Suffix};
use crate::services::tui_o::writer::{deferred, late_adopt, renumbered};
use crate::services::tui_prompt_dedupe::binding_context::{self, SpawnNonceMarker};

use super::recover::{Recovered, recover_boot};

/// Bytes a channel's metadata prefixes may hold; the read runs under the adoption lock.
const METADATA_BUDGET: u64 = 1 << 20;

/// The store a first activation committed and the binding log it judged.
pub(super) struct Started<B> {
    pub(super) store: ChannelStore,
    pub(super) bindings: Arc<B>,
}

/// Activates `fresh` for `channel`; `None` once the channel was held, released or told to stop.
pub(super) async fn start<I: HostIo>(
    io: &Arc<I>,
    (channel, provider): (u64, ShadowProvider),
    runtime_root: &Path,
    fresh: OStore,
    candidate: &Candidate,
    (gate, stopping, claim): (&Arc<OwnershipGate>, &watch::Receiver<bool>, &ReadinessClaim),
) -> Option<Started<I::Bindings>> {
    let alarms = io.alarms();
    let log = io.bindings(channel, provider);
    let owner_fresh = io.execution_permit(channel).is_some_and(|permit| {
        permit.is_ok_and(|permit| {
            matches!(
                permit.session_ref,
                crate::services::tui_o::ownership::execution::SessionRef::Fresh
            )
        })
    });
    if owner_fresh {
        if !Box::pin(activate_owner(
            io,
            (channel, provider),
            &fresh,
            candidate,
            &*log,
            (gate, stopping),
        ))
        .await?
        {
            return None;
        }
    } else if candidate.late_adopt_origin() {
        let late = late_adopt::activate(&**io, channel, provider, &fresh, &*log, candidate, gate);
        if unless_stopped(stopping, late).await != Some(true) {
            return None;
        }
    } else {
        let held = provider == ShadowProvider::Claude && adoption::holds_output(&*log, channel);
        let legacy = held.then(|| io.legacy());
        if let Some(legacy) = &legacy
            && unless_stopped(stopping, adoption::legacy_started(&**legacy)).await != Some(true)
        {
            release(candidate, &alarms, channel, "legacy cursor not established");
            return None;
        }
        let created = loop {
            let facts = loop {
                unless_stopped(stopping, until_owned(gate)).await?;
                let facts =
                    unless_stopped(stopping, io.activation_facts(channel, provider)).await?;
                // Facts read before a lost gate are not acted on; wait for Owned and read again.
                if owned_now(gate) {
                    break facts;
                }
            };
            let local = || Ok(io.local_custody(channel, provider)? != Custody::Free);
            let decided = match legacy.clone() {
                None if provider == ShadowProvider::Codex => {
                    let sources = || codex_sources(&*log, channel);
                    admitted(channel, gate, || {
                        activation::activate_with(&fresh, channel, facts, local, candidate, sources)
                    })
                }
                None => admitted(channel, gate, || {
                    activation::activate(&fresh, channel, facts, &*log, local, candidate)
                }),
                Some(legacy) => 'held: {
                    // Sessions on another node or an override end it before an open turn defers it.
                    let last = facts.as_ref().ok().and_then(ActivationFacts::final_blocker);
                    if let Some(detail) = last {
                        release(candidate, &alarms, channel, &detail);
                        return None;
                    }
                    let events = log.binding_events_since(channel, 0);
                    let events = events.map_err(|error| format!("binding log: {error}"));
                    // O's own copy names each file once; the shared log keeps every dev it read.
                    let events = events.map(renumbered::first_named);
                    let seq = events.as_ref().map_or(0, |e| e.last().map_or(0, |e| e.seq));
                    let current = events.as_deref().ok().and_then(adoption::current);
                    let first = deferred::first(&**io, channel, provider, &legacy, events);
                    let snapshot = match unless_stopped(stopping, first).await? {
                        deferred::First::Adopt(snapshot) => snapshot,
                        deferred::First::Wait(refused) => {
                            let detail = refused.to_string();
                            let Some((source, _)) = current else {
                                release(candidate, &alarms, channel, &detail);
                                return None;
                            };
                            if !candidate.defer(channel) {
                                release(candidate, &alarms, channel, &detail);
                                return None;
                            }
                            tracing::info!(channel, %refused, "[tui_o] adoption waits for Legacy");
                            let waiting = deferred::Waiting {
                                io: &**io,
                                channel,
                                provider,
                                candidate,
                                gate: &**gate,
                                store: &fresh,
                                log: &*log,
                                legacy,
                                bound: (source, seq),
                                late: false,
                                owed: Vec::new(),
                            };
                            let retried = deferred::retry(waiting, refused, seq);
                            let retried = unless_stopped(stopping, retried).await;
                            if !matches!(retried, Some(deferred::Retried::Committed)) {
                                return None;
                            }
                            break 'held Some(Ok(()));
                        }
                        deferred::First::Leave(refused) => {
                            release(candidate, &alarms, channel, &refused.to_string());
                            return None;
                        }
                    };
                    let sources = || {
                        snapshot
                            .recheck(&*legacy, &*log, channel)
                            .map_err(String::from)
                    };
                    admitted(channel, gate, || {
                        activation::activate_with(&fresh, channel, facts, local, candidate, sources)
                    })
                }
            };
            // A gate closed after the facts were judged wrote nothing; wait for Owned again.
            if let Some(created) = decided {
                break created;
            }
        };
        if let Err(detail) = created {
            stop(
                candidate,
                &alarms,
                channel,
                &format!("first activation: {detail}"),
            );
            return None;
        }
    }
    match recover_boot(runtime_root, channel, stopping).await? {
        Ok(Recovered::Store(store)) => {
            io.adopted(channel, provider);
            let bindings = log;
            Some(Started { store, bindings })
        }
        Ok(Recovered::Fresh(_)) => {
            claim.record_startup_failure("init missing after activation");
            hold(&alarms, channel, "init missing after activation");
            None
        }
        Err(error) => {
            claim.record_startup_failure(&error.detail);
            hold(&alarms, channel, &error.detail);
            None
        }
    }
}

/// Writes the first `init` under the gate's admission: a drain's close or a lease transition waits
/// for its synchronous I/O and the activation serial lock. `None` once the gate is not Owned.
fn admitted(
    _channel: u64,
    gate: &OwnershipGate,
    activate: impl FnOnce() -> Result<(), String>,
) -> Option<Result<(), String>> {
    #[cfg(any(test, feature = "test-support"))]
    {
        use activation::test_hook::{Step, note_refused, run};
        if let Err(detail) = run(_channel, Step::BeforeAdmit) {
            return Some(Err(detail));
        }
        let admitted = gate.admit(|_| activate());
        if admitted.is_none() {
            note_refused(_channel);
        }
        admitted
    }
    #[cfg(not(any(test, feature = "test-support")))]
    gate.admit(|_| activate())
}

/// A Codex init judged under the adoption lock: none while the typed log names no source, else
/// each bound source from the end of a prefix holding only metadata.
pub(super) fn codex_sources<B: BindingEvents>(
    bindings: &B,
    channel: u64,
) -> Result<Vec<InitSource>, String> {
    let events = bindings.binding_events_since(channel, 0);
    let events = events.map_err(|error| format!("binding log: {error}"))?;
    if !events.iter().any(names_source) {
        return Ok(Vec::new());
    }
    let events = renumbered::first_named(events);
    let (bound, named) = logged(&events).map_err(|refused| refused.to_string())?;
    let mut budget = METADATA_BUDGET;
    let mut sources: Vec<InitSource> = Vec::new();
    for source in bound.iter().chain(&named) {
        if sources.iter().any(|s| s.source_id == **source) {
            continue;
        }
        let scanned = metadata_only(source, &mut budget)?;
        if bound.contains(source) {
            sources.push(InitSource {
                source_id: (*source).clone(),
                delivery_start: scanned.len,
                prefix_hash: scanned.hash,
            });
        }
    }
    Ok(sources)
}

/// Whether `event` names a source as bound, resolved, replaced or parent.
fn names_source(event: &BindingEvent) -> bool {
    match &event.record {
        BindingRecord::Bound {
            old,
            new,
            parent_hint,
            ..
        } => old.is_some() || parent_hint.is_some() || matches!(new, BindingTarget::Source(_)),
        BindingRecord::Resolved { .. } => true,
        BindingRecord::Rejected { .. } => false,
    }
}

/// `source` read whole as complete session, turn and token-count records of the same file.
fn metadata_only(source: &SourceId, budget: &mut u64) -> Result<Scanned, String> {
    let path = source.path.display();
    let scanned = scan(&source.path, *budget)?;
    *budget -= scanned.len;
    if file_match(source, scanned.file) == FileMatch::Other {
        return Err(format!("source {path} was replaced"));
    }
    if scanned.prefix != Parse::Strict || scanned.suffix(0) != Suffix::Quiet {
        let len = scanned.len;
        return Err(format!(
            "source {path} holds more than metadata in {len} bytes"
        ));
    }
    Ok(scanned)
}

async fn activate_owner<I: HostIo>(
    io: &Arc<I>,
    (channel, provider): (u64, ShadowProvider),
    store: &OStore,
    candidate: &Candidate,
    log: &I::Bindings,
    (gate, stopping): (&Arc<OwnershipGate>, &watch::Receiver<bool>),
) -> Option<bool> {
    unless_stopped(stopping, until_owned(gate)).await?;
    let fenced = unless_stopped(stopping, io.intake_fence(channel, provider)).await?;
    let fenced = match fenced {
        Ok(fenced) => fenced,
        Err(reason) => {
            hold(&io.alarms(), channel, &reason);
            return Some(false);
        }
    };
    let sources = || {
        let events = log.binding_events_since(channel, 0)?;
        if events.is_empty() {
            Ok(Vec::new())
        } else if provider == ShadowProvider::Codex {
            codex_sources(log, channel)
        } else {
            activation::empty_sources(log, channel)
        }
    };
    let local = || Ok(io.local_custody(channel, provider)? != Custody::Free);
    let created = admitted(channel, gate, || {
        activation::activate_with(store, channel, Ok(fenced.facts), local, candidate, sources)
    });
    let released = fenced.hold.release().await;
    match (created, released) {
        (Some(Ok(())), Ok(())) => Some(true),
        (result, released) => {
            let reason = released
                .err()
                .map(|e| e.to_string())
                .or_else(|| result.and_then(Result::err))
                .unwrap_or_else(|| "execution gate closed before init".into());
            hold(&io.alarms(), channel, &reason);
            Some(false)
        }
    }
}

/// A reserved Herdr Claude root's first init, before the launch that waits for its readiness: the
/// log so far is Legacy's settled prefix, so O starts above it. `false` once no longer deferred.
pub(in crate::services::tui_o::writer) async fn prelaunch<I: HostIo>(
    io: &I,
    (channel, provider): (u64, ShadowProvider),
    store: &OStore,
    log: &I::Bindings,
    candidate: &Candidate,
    gate: &OwnershipGate,
) -> bool {
    use crate::services::tui_o::channel_policy::Adoption;
    let mut wake = late_adopt::Wake::new(log, channel);
    let mut logged = None;
    while candidate.peek() == Adoption::Deferred {
        if io.late_adopt_enabled() {
            until_owned(gate).await;
            let detail =
                match prelaunch_once(io, (channel, provider), store, log, candidate, gate).await {
                    Ok(done) => return done,
                    Err(detail) => detail,
                };
            if candidate.peek() == Adoption::Held {
                hold(&io.alarms(), channel, &detail);
                return false;
            }
            if logged.replace(detail.clone()) != Some(detail.clone()) {
                tracing::info!(channel, detail, "[tui_o] Claude prelaunch init waits");
            }
            candidate.observe_late_adoption_reason("Claude prelaunch init waits");
        }
        wake.wait().await;
    }
    false
}

/// One fenced try: `Ok(false)` once a final blocker released the channel to Legacy. A log that
/// already holds output starts O at Legacy's delivered end of it, and waits while Legacy owes any.
async fn prelaunch_once<I: HostIo>(
    io: &I,
    (channel, provider): (u64, ShadowProvider),
    store: &OStore,
    log: &I::Bindings,
    candidate: &Candidate,
    gate: &OwnershipGate,
) -> Result<bool, String> {
    let legacy = io.legacy();
    let events = log.binding_events_since(channel, 0);
    let events = events.map_err(|error| format!("binding log: {error}"))?;
    let judged = events.last().map_or(0, |event| event.seq);
    // A pending bind may still name output: only a log binding no source starts O with none.
    let dead = || only_dead_pending(&*legacy, &events, channel);
    let pinned = match logged(&events) {
        Ok(_) => Some(pin_settled(Arc::clone(&legacy), events, channel).await?),
        Err(r) if r.hold == adoption::Hold::Binding && !dead() => return Err(r.to_string()),
        Err(_) => None,
    };
    let expected = gate.current();
    let fenced = io.prelaunch_fence(channel, provider).await?;
    // Facts a fence read under an earlier gateway epoch are not acted on, as late adoption's.
    let current = gate.current() == expected && owned_now(gate);
    let blocker = fenced.facts.final_blocker().filter(|_| current);
    let facts = (fenced.facts, fenced.queued_bodies);
    let local = || Ok(io.local_custody(channel, provider)? != Custody::Free);
    let recheck = |pinned: &adoption::Snapshot| pinned.recheck(&*legacy, log, channel);
    let settled = || {
        let sources = pinned.as_ref().map(recheck).transpose()?;
        let floor = settled_prefix(log, channel)?;
        let moved = || format!("the binding log moved past seq {judged}");
        (floor == judged)
            .then(|| (sources.unwrap_or_default(), floor))
            .ok_or_else(moved)
    };
    let activate =
        || activation::activate_prelaunch(store, channel, facts, local, candidate, settled);
    let created = (current && blocker.is_none()).then(|| admitted(channel, gate, activate));
    if let Err(error) = fenced.hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] prelaunch fence release failed");
    }
    if let Some(detail) = blocker {
        release(candidate, &io.alarms(), channel, &detail);
        return Ok(false);
    }
    let changed = || Err("gateway ownership changed".into());
    created.flatten().unwrap_or_else(changed).map(|()| true)
}

/// The log's sources pinned off the runtime's threads where Legacy delivered them, refused while a
/// turn is open or its frontier stops short of its cursor; a cleared session's at its end.
async fn pin_settled(
    legacy: Arc<dyn adoption::LegacyView>,
    events: Vec<BindingEvent>,
    channel: u64,
) -> Result<adoption::Snapshot, String> {
    let events = renumbered::first_named(events);
    let current = adoption::current(&events);
    let cleared = current.is_some_and(|(_, tmux)| cleared(&*legacy, &tmux, channel));
    let pinned = tokio::task::spawn_blocking(move || match cleared {
        true => adoption::pin_at(&*legacy, &events, channel, adoption::At::Cleared),
        false => adoption::pin_late(&*legacy, &events, channel),
    });
    let pinned = pinned.await.map_err(|error| format!("pin task: {error}"))?;
    pinned.map_err(|refused| format!("Legacy may still owe output: {refused}"))
}

/// Whether Legacy's session on `tmux` ended and was cleaned as `!clear` leaves it: pane gone, spawn
/// markers removed and no inflight turn, so nothing it ran can still write or deliver.
fn cleared(legacy: &dyn LegacyView, tmux: &str, channel: u64) -> bool {
    #[cfg(unix)]
    let marked = {
        use crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns as generation;
        let nonce = binding_context::observe_spawn_nonce_marker(tmux);
        generation(tmux) != 0 || nonce != SpawnNonceMarker::Absent
    };
    #[cfg(not(unix))]
    let marked = true;
    let idle = legacy.late_epoch(channel);
    let idle = idle.is_ok_and(|epoch| epoch.delivery.is_none() && epoch.turn.is_none());
    !marked && idle && legacy.session_ended(tmux) == Ok(true)
}

/// Whether `path` holds no byte, where a missing file counts as `absent`.
fn bare(p: &Path, absent: bool) -> bool {
    (absent && p.try_exists().is_ok_and(|e| !e)) || std::fs::metadata(p).is_ok_and(|m| m.len() == 0)
}

/// Whether every Pending in `events` is of a cleared session and no transcript holds a byte:
/// a launch that died before its transcript leaves nothing for O to start at.
fn only_dead_pending(legacy: &dyn LegacyView, events: &[BindingEvent], channel: u64) -> bool {
    let dead = |event: &BindingEvent| match &event.record {
        BindingRecord::Bound { new, .. } if matches!(new, BindingTarget::Pending { .. }) => {
            let unwritten = matches!(new, BindingTarget::Pending { payload_transcript_path: p, .. } if bare(p, true));
            unwritten && cleared(legacy, &event.tmux_session, channel)
        }
        _ => crate::services::tui_o::writer::rotation::bound_source(event)
            .is_none_or(|source| bare(&source.path, false)),
    };
    events.iter().all(dead)
}

/// A gapless log of the channel's own binds, whose last seq a prelaunch init starts above.
fn settled_prefix<B: BindingEvents>(log: &B, channel: u64) -> Result<u64, String> {
    let events = log.binding_events_since(channel, 0);
    let events = events.map_err(|error| format!("binding log: {error}"))?;
    let mut seqs = events.iter().zip(1..);
    let gapless = seqs.all(|(event, seq)| event.seq == seq && event.channel_id == channel);
    let gap = || "the binding log is not one gapless log of the channel".to_owned();
    gapless.then_some(events.len() as u64).ok_or_else(gap)
}
