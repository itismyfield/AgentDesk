//! A channel's first activation: the init it starts from, written only under the gate's admission
//! and only unless Legacy took it.
//! A Codex channel may start with no source bound yet, or over sources holding only metadata.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::watch;

use super::{
    Custody, HostIo, ReadinessClaim, hold, owned_now, release, stop, stopped, unless_stopped,
    until_owned,
};
use crate::db::dispatched_sessions::hosted_execution::record::HostedExecution;
use crate::services::session_host::adopted::source_id;
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::capture::{FileMatch, file_match};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::{ChannelStore, InitOrigin, InitSource, OStore};
use crate::services::tui_o::writer::activation;
use crate::services::tui_o::writer::adoption::{self, logged};
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingRecord, BindingTarget, record_source,
};
use crate::services::tui_o::writer::codex_adoption::scan::{Scanned, scan};
use crate::services::tui_o::writer::codex_adoption::{Parse, Suffix};
use crate::services::tui_o::writer::rotation::bound_source;
use crate::services::tui_o::writer::{
    AlarmSink, ProducerPresence, deferred, late_adopt, renumbered,
};
use crate::services::tui_prompt_dedupe::binding_events::claude_fold;

use super::super::actor::native_input::hold_after_policy;
use super::recover::{self, Recovered, Unrecovered};

impl ReadinessClaim {
    pub(super) async fn recover_boot(
        &self,
        root: &Path,
        stopping: &watch::Receiver<bool>,
        alarms: &impl AlarmSink,
    ) -> Option<Result<Recovered, Unrecovered>> {
        recover::recover_boot(root, self.channel, stopping, |detail, alarm| {
            hold_after_policy(alarms, self.channel, detail, alarm)
        })
        .await
    }

    pub(super) async fn quarantine_boot(
        &self,
        io: &impl HostIo,
        stopping: &watch::Receiver<bool>,
        detail: &str,
    ) {
        if !*stopping.borrow() {
            self.record_startup_failure(detail);
            io.writer_unavailable(self.channel);
        }
        stopped(stopping.clone()).await;
    }
}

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
    let registered = crate::services::session_host::thread_host::registration(channel).is_some();
    let owner_fresh = io.execution_permit(channel).is_some_and(|permit| {
        permit.is_ok_and(|permit| {
            matches!(
                permit.session_ref,
                crate::services::tui_o::ownership::execution::SessionRef::Fresh
            )
        })
    });
    let adopted = io
        .execution_permit(channel)
        .and_then(Result::ok)
        .and_then(|permit| permit.external().cloned());
    if let Some(record) = adopted {
        if let Err(detail) =
            activate_external(io, (channel, provider), &fresh, candidate, gate, &record)
        {
            stop(
                candidate,
                &alarms,
                channel,
                &format!("external adoption: {detail}"),
            );
            return None;
        }
    } else if registered {
        if candidate.peek() == Adoption::Pending && !candidate.defer(channel) {
            return None;
        }
        let init = prelaunch(&**io, (channel, provider), &fresh, &*log, candidate, gate);
        if !unless_stopped(stopping, init).await? {
            return None;
        }
    } else if owner_fresh {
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
    } else if provider == ShadowProvider::Claude && adoption::holds_output(&*log, channel) {
        if !candidate.defer(channel) {
            stop(
                candidate,
                &alarms,
                channel,
                &format!(
                    "first activation: adoption is already {:?}",
                    candidate.peek()
                ),
            );
            return None;
        }
        let waiting = deferred::Waiting {
            io: &**io,
            channel,
            provider,
            candidate,
            gate: &**gate,
            store: &fresh,
            log: &*log,
        };
        if unless_stopped(stopping, deferred::retry(waiting)).await != Some(true) {
            return None;
        }
    } else {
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
            let decided = if provider == ShadowProvider::Codex {
                let sources = || codex_sources(&*log, channel);
                admitted(channel, gate, None, || {
                    activation::activate_with(&fresh, channel, facts, local, candidate, sources)
                })
            } else {
                admitted(channel, gate, None, || {
                    activation::activate(&fresh, channel, facts, &*log, local, candidate)
                })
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
    match claim.recover_boot(runtime_root, stopping, &alarms).await? {
        Ok(Recovered::Store(store)) => {
            io.adopted(channel, provider);
            let bindings = log;
            Some(Started {
                store: *store,
                bindings,
            })
        }
        Ok(Recovered::Fresh(_)) => {
            claim.record_startup_failure("init missing after activation");
            hold(&alarms, channel, "init missing after activation");
            None
        }
        Err(error) => {
            claim.quarantine_boot(&**io, stopping, &error.detail).await;
            None
        }
    }
}

/// Writes the first `init` under the gate's admission: a drain's close or a lease transition waits
/// for its synchronous I/O and the activation serial lock. `None` once the gate is not Owned.
fn admitted(
    _channel: u64,
    gate: &OwnershipGate,
    expected: Option<u64>,
    activate: impl FnOnce() -> Result<(), String>,
) -> Option<Result<(), String>> {
    let activate = |epoch| {
        if expected.is_some_and(|expected| expected != epoch) {
            return Err("gateway ownership changed".into());
        }
        activate()
    };
    #[cfg(any(test, feature = "test-support"))]
    {
        use activation::test_hook::{Step, note_refused, run};
        if let Err(detail) = run(_channel, Step::BeforeAdmit) {
            return Some(Err(detail));
        }
        let admitted = gate.admit(activate);
        if admitted.is_none() {
            note_refused(_channel);
        }
        admitted
    }
    #[cfg(not(any(test, feature = "test-support")))]
    gate.admit(activate)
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

fn activate_external<I: HostIo>(
    io: &Arc<I>,
    (channel, provider): (u64, ShadowProvider),
    store: &OStore,
    candidate: &Candidate,
    gate: &OwnershipGate,
    record: &HostedExecution,
) -> Result<(), String> {
    let adoption = record.external().ok_or("adoption record missing")?;
    if !candidate.defer(channel) {
        return Err(format!("adoption is already {:?}", candidate.peek()));
    }
    let bound = || {
        record_source(record)?;
        let pinned = std::iter::once(&adoption.parent).chain(&adoption.children);
        Ok(pinned
            .map(|pinned| InitSource {
                source_id: source_id(pinned),
                delivery_start: pinned.delivery_start,
                prefix_hash: pinned.prefix_hash.clone(),
            })
            .collect())
    };
    let local = || Ok(io.local_custody(channel, provider)? != Custody::Free);
    admitted(channel, gate, None, || {
        activation::activate_takeover(
            store,
            channel,
            (activation::ActivationFacts::default(), 0),
            local,
            candidate,
            bound,
            InitOrigin::ExternalAdopted,
        )
    })
    .unwrap_or_else(|| Err("execution gate closed before init".into()))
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
    let created = admitted(channel, gate, None, || {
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

pub(in crate::services::tui_o::writer) async fn prelaunch<I: HostIo>(
    io: &I,
    (channel, provider): (u64, ShadowProvider),
    store: &OStore,
    log: &I::Bindings,
    candidate: &Candidate,
    gate: &OwnershipGate,
) -> bool {
    let mut wake = late_adopt::Wake::new(log, channel);
    let mut logged = None;
    while candidate.peek() == Adoption::Deferred {
        if io.late_adopt_enabled()
            || crate::services::session_host::thread_host::registration(channel).is_some()
        {
            until_owned(gate).await;
            let at = (channel, provider);
            let detail = match prelaunch_once(io, at, store, log, candidate, (gate, true)).await {
                Ok(done) => return done,
                Err(detail) => detail,
            };
            if logged.replace(detail.clone()) != Some(detail.clone()) {
                tracing::info!(channel, detail, "[tui_o] Claude prelaunch init waits");
            }
            candidate.observe_late_adoption_reason("Claude prelaunch init waits");
        }
        wake.wait().await;
    }
    false
}

pub(in crate::services::tui_o::writer) async fn prelaunch_once<I: HostIo>(
    io: &I,
    (channel, provider): (u64, ShadowProvider),
    store: &OStore,
    log: &I::Bindings,
    candidate: &Candidate,
    (gate, prelaunch): (&OwnershipGate, bool),
) -> Result<bool, String> {
    #[cfg(unix)]
    if let Some(intent) = crate::services::session_host::thread_host::registration(channel) {
        use crate::services::session_host::adopted;
        if !io
            .producer_observation(channel, provider)
            .await
            .is_some_and(|r| r.presence == ProducerPresence::Absent)
        {
            return Err("waiting for external session".into());
        }
        let path = intent.original.ok_or("missing registration")?.path;
        let settled = || {
            let floor = settled_prefix(&log.binding_history(channel)?, channel)?;
            let pin = adopted::pin_transcript(&intent.native_session, &path)
                .map_err(|e| e.to_string())?;
            let source = InitSource {
                source_id: source_id(&pin),
                delivery_start: pin.delivery_start,
                prefix_hash: pin.prefix_hash,
            };
            Ok((vec![source], floor))
        };
        let local = || Ok(io.local_custody(channel, provider)? != Custody::Free);
        let facts = Default::default();
        let activate =
            || activation::activate_prelaunch(store, channel, facts, local, candidate, settled);
        return admitted(channel, gate, None, activate)
            .unwrap_or_else(|| Err("execution gate closed before init".into()))
            .map(|()| true);
    }
    let fresh_thread = !prelaunch
        && matches!(provider, ShadowProvider::Claude | ShadowProvider::Codex)
        && candidate.child_surface().is_some();
    let history = || {
        if prelaunch {
            return log.binding_events_since(channel, 0);
        }
        let events = log.binding_history(channel)?;
        if fresh_thread {
            return if io.execution_permit(channel).is_none()
                && events.is_empty()
                && (provider == ShadowProvider::Codex
                    || claude_fold::read_thread_resumes(channel)
                        .is_ok_and(|resumes| resumes.is_empty()))
            {
                Ok(events)
            } else {
                Err("a fresh thread requires no execution, binding or resume history".into())
            };
        }
        if events.iter().any(names_source)
            || logged(&events).is_err_and(|r| r.hold == adoption::Hold::Binding)
        {
            return Err("the binding log names a source or pending launch".into());
        }
        Ok(events)
    };
    let events = history()?;
    let judged = settled_prefix(&events, channel)?;
    let expected = gate.current();
    let absent = if prelaunch
        && provider == ShadowProvider::Claude
        && adoption::prelaunch_needs_absence(&events)
    {
        Box::pin(io.producer_observation(channel, provider))
            .await
            .filter(|noted| noted.presence == ProducerPresence::Absent)
            .and_then(|noted| {
                noted
                    .incarnation
                    .or_else(|| adoption::sessionless_startup_nonce(&events).map(str::to_owned))
            })
    } else {
        None
    };
    let (pinned, dead_pending) = match logged(&events) {
        Ok(_) => (
            Some(pin_prelaunch(events, channel, absent.clone()).await?),
            false,
        ),
        Err(refused) if refused.hold == adoption::Hold::Binding => {
            if !only_dead_pending(&events, channel, absent.as_deref()) {
                return Err(refused.to_string());
            }
            (None, true)
        }
        Err(_) => (None, false),
    };
    let mut fenced = if prelaunch || fresh_thread {
        io.prelaunch_fence(channel, provider).await?
    } else {
        io.intake_fence(channel, provider).await?
    };
    let saved_session = if fresh_thread {
        fenced
            .hold
            .has_saved_provider_session(
                if provider == ShadowProvider::Codex {
                    "codex"
                } else {
                    "claude"
                },
                &channel.to_string(),
            )
            .await
    } else {
        Ok(false)
    };
    // Facts a fence read under an earlier gateway epoch are not acted on, as late adoption's.
    let epoch = expected.epoch();
    let current = epoch.is_some() && gate.current() == expected;
    let blocker = fenced.facts.final_blocker().filter(|_| current);
    let facts = (fenced.facts, fenced.queued_bodies);
    let local = || {
        if saved_session.map_err(|error| format!("saved provider session: {error}"))? {
            return Err("the thread already has a saved provider session".into());
        }
        let current = history()?;
        if settled_prefix(&current, channel)? != judged {
            return Err(format!("the binding log moved past seq {judged}"));
        }
        if dead_pending && !only_dead_pending(&current, channel, absent.as_deref()) {
            return Err("the pending launch or its settlement changed".into());
        }
        Ok(io.local_custody(channel, provider)? != Custody::Free)
    };
    let recheck = |pinned: &adoption::PrelaunchPin| pinned.recheck(log, channel);
    let settled = || {
        let sources = pinned.as_ref().map(recheck).transpose()?;
        Ok((sources.unwrap_or_default(), judged))
    };
    let activate =
        || activation::activate_prelaunch(store, channel, facts, local, candidate, settled);
    let created = (current && blocker.is_none()).then(|| admitted(channel, gate, epoch, activate));
    if let Err(error) = fenced.hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] prelaunch fence release failed");
    }
    if let Some(detail) = blocker {
        release(candidate, &io.alarms(), channel, &detail);
        return Ok(false);
    }
    if let Err(detail) = created.flatten().ok_or("gateway ownership changed")? {
        if candidate.peek() == Adoption::Deferred {
            return Err(detail);
        }
        stop(candidate, &io.alarms(), channel, &detail);
        return Ok(false);
    }
    Ok(true)
}

async fn pin_prelaunch(
    events: Vec<BindingEvent>,
    channel: u64,
    absent: Option<String>,
) -> Result<adoption::PrelaunchPin, String> {
    let events = renumbered::first_named(events);
    tokio::task::spawn_blocking(move || adoption::pin_for_prelaunch(&events, channel, absent))
        .await
        .map_err(|error| format!("pin task: {error}"))?
        .map_err(String::from)
}

pub(in crate::services::tui_o::writer) fn only_dead_pending(
    events: &[BindingEvent],
    channel: u64,
    absent_nonce: Option<&str>,
) -> bool {
    use crate::services::tui_o::cutover::claude_thread::owns_binding_context;
    let retired = events
        .iter()
        .rfind(|event| !matches!(event.record, BindingRecord::Rejected { .. }))
        .filter(|event| {
            absent_nonce == Some(event.execution_nonce.as_str())
                && event.channel_id == channel
                && matches!(
                    event.record,
                    BindingRecord::Bound {
                        parent_hint: None,
                        ..
                    }
                )
                && adoption::dead_pending(event, |native| {
                    adoption::prelaunch_ended(event, native, absent_nonce, events)
                })
        });
    let ended = |event: &BindingEvent, native: &str| {
        adoption::prelaunch_ended(event, native, absent_nonce, events)
            || retired.is_some_and(|retired| {
                !native.is_empty()
                    && event.seq < retired.seq
                    && event.channel_id == channel
                    && event.tmux_session == retired.tmux_session
                    && event.execution_nonce != retired.execution_nonce
                    && owns_binding_context(event)
            })
    };
    events.iter().all(|event| {
        if matches!(
            event.record,
            BindingRecord::Bound {
                new: BindingTarget::Pending { .. },
                ..
            }
        ) {
            return adoption::dead_pending(event, |native| ended(event, native));
        }
        bound_source(event).is_none_or(|source| {
            activation::still_empty(source).is_ok()
                || (adoption::missing_source(source) && ended(event, &source.session_id))
        })
    })
}

/// A gapless log of the channel's own binds, whose last seq a prelaunch init starts above.
fn settled_prefix(events: &[BindingEvent], channel: u64) -> Result<u64, String> {
    let mut seqs = events.iter().zip(1..);
    let gapless = seqs.all(|(event, seq)| event.seq == seq && event.channel_id == channel);
    let gap = || "the binding log is not one gapless log of the channel".to_owned();
    gapless.then_some(events.len() as u64).ok_or_else(gap)
}
