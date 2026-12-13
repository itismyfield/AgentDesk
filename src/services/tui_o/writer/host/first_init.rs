//! A channel's first activation: the init it starts from, written only under the gate's admission
//! and only unless Legacy took it.
//! A Codex channel may start with no source bound yet, or over sources holding only metadata.

use std::path::Path;
use std::sync::Arc;

use tokio::sync::watch;

use super::{Custody, FencedFacts, HostIo, ReadinessClaim, hold, unless_stopped, until_owned};
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::capture::{FileMatch, file_match};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::{ChannelStore, InitSource, OStore};
use crate::services::tui_o::writer::activation;
use crate::services::tui_o::writer::adoption::logged;
use crate::services::tui_o::writer::binding::{
    BindingEvent, BindingEvents, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::codex_adoption::scan::{Scanned, scan};
use crate::services::tui_o::writer::codex_adoption::{Parse, Suffix};
use crate::services::tui_o::writer::renumbered;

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
    loop {
        unless_stopped(stopping, until_owned(gate)).await?;
        let Some(epoch) = gate.current().epoch() else {
            continue;
        };
        let read = io.prelaunch_fence(channel, provider);
        let fenced = unless_stopped(stopping, read).await?;
        let FencedFacts {
            hold: fence,
            facts,
            queued_bodies,
        } = match fenced {
            Ok(fenced) => fenced,
            Err(_) if gate.current().epoch() != Some(epoch) => continue,
            Err(detail) => {
                claim.record_startup_failure(&detail);
                hold(&alarms, channel, &detail);
                return None;
            }
        };
        let local =
            || Ok(queued_bodies != 0 || io.local_custody(channel, provider)? != Custody::Free);
        let init = || match provider {
            ShadowProvider::Codex => {
                activation::activate_with(&fresh, channel, Ok(facts), local, candidate, || {
                    codex_sources(&*log, channel)
                })
            }
            _ => activation::activate(&fresh, channel, Ok(facts), &*log, local, candidate),
        };
        let result = admitted(channel, gate, epoch, init);
        if let Err(error) = fence.release().await {
            tracing::warn!(channel, %error, "[tui_o] first init fence release failed");
        }
        match result {
            Some(Ok(())) => break,
            Some(Err(detail)) => {
                claim.record_startup_failure(&detail);
                hold(&alarms, channel, &detail);
                return None;
            }
            None => {}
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
    epoch: u64,
    activate: impl FnOnce() -> Result<(), String>,
) -> Option<Result<(), String>> {
    #[cfg(any(test, feature = "test-support"))]
    {
        use activation::test_hook::{Step, note_refused, run};
        if let Err(detail) = run(_channel, Step::BeforeAdmit) {
            return Some(Err(detail));
        }
        let admitted = gate
            .admit(|current| (current == epoch).then(activate))
            .flatten();
        if admitted.is_none() {
            note_refused(_channel);
        }
        admitted
    }
    #[cfg(not(any(test, feature = "test-support")))]
    gate.admit(|current| (current == epoch).then(activate))
        .flatten()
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
