use tokio::sync::watch;

use super::adoption::{self, Hold};
use super::binding::{BindingEvent, BindingEvents, BindingRecord, BindingTarget};
use super::deferred::{self, Waiting};
use super::host::{HostIo, release, until_owned};
use crate::services::tui_o::channel_policy::{Adoption, Candidate, LateBoundary};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::OStore;

pub mod claude;
pub(super) mod codex;

/// Subscribe before reading; a closed notice still gets the bounded disk fallback.
pub(super) struct Wake {
    binding: watch::Receiver<u64>,
    config: watch::Receiver<Option<std::sync::Arc<crate::config::Config>>>,
    binding_open: bool,
    config_open: bool,
}

impl Wake {
    pub(super) fn new(log: &impl BindingEvents, channel: u64) -> Self {
        Self {
            binding: log.subscribe(channel),
            config: crate::config_live_reload::subscribe(),
            binding_open: true,
            config_open: true,
        }
    }

    pub(super) async fn wait(&mut self) {
        let retry = std::time::Duration::from_secs(5);
        tokio::select! {
            result = self.binding.changed(), if self.binding_open => {
                self.binding_open = result.is_ok();
            }
            result = self.config.changed(), if self.config_open => { self.config_open = result.is_ok(); }
            () = tokio::time::sleep(retry) => {}
        }
    }
}

pub fn first_bound(events: &[BindingEvent]) -> Option<(SourceId, u64)> {
    events.iter().find_map(|event| match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => Some((source.clone(), event.seq)),
        _ => None,
    })
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn thread_plan_for_test(
    events: &[BindingEvent],
    parent: u64,
) -> Option<(
    (SourceId, u64),
    Vec<crate::services::tui_o::store::InitSource>,
)> {
    claude::thread::plan(events, parent)
}

pub(super) async fn unbound<I: HostIo>(
    io: &I,
    at: (u64, ShadowProvider),
    ((store, log), candidate, gate): ((&OStore, &I::Bindings), &Candidate, &OwnershipGate),
) -> Option<bool> {
    if candidate.child_surface().is_some() {
        return None;
    }
    let init =
        super::host::first_init::prelaunch_once(io, at, store, log, candidate, (gate, false));
    init.await.ok()
}

pub async fn activate<I: HostIo>(
    io: &I,
    channel: u64,
    provider: ShadowProvider,
    store: &OStore,
    log: &I::Bindings,
    candidate: &Candidate,
    gate: &OwnershipGate,
) -> bool {
    if provider == ShadowProvider::Codex {
        return codex::activate(io, channel, store, log, candidate, gate).await;
    }
    // A Herdr Claude root launches only once O is ready, so its init comes before any launch.
    if crate::services::tui_o::cutover::intake_route::prelaunch_reserved(channel) {
        let at = (channel, provider);
        return super::host::first_init::prelaunch(io, at, store, log, candidate, gate).await;
    }
    let alarms = io.alarms();
    let mut wake = Wake::new(log, channel);
    let mut checked = false;
    let at = claude::Channel {
        io,
        channel,
        store,
        log,
        candidate,
        gate,
    };
    let (mut short, mut logged) = (0, None);
    loop {
        if candidate.peek() != Adoption::Deferred {
            return false;
        }
        if io.late_adopt_enabled() {
            until_owned(gate).await;
            if !checked {
                let expected = gate.current();
                let facts = io.activation_facts(channel, provider).await;
                if gate.current() != expected || !super::host::owned_now(gate) {
                    continue;
                }
                if let Ok(facts) = facts {
                    if let Some(detail) = facts.final_blocker() {
                        candidate.observe_late_adoption_reason(claude::safe_reason(
                            &detail,
                            "Claude takeover blocked",
                        ));
                        release(candidate, &alarms, channel, &detail);
                        return false;
                    }
                    checked = true;
                }
            }
            let sends = {
                let _adoption = candidate.lock();
                candidate.sends()
            };
            let events = log
                .binding_events_since(channel, 0)
                .map(super::renumbered::first_named);
            let events = match events {
                Ok(events) => events,
                Err(detail) => {
                    candidate.observe_late_adoption_reason("binding log could not be read");
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
            };
            let parts = ((store, log), candidate, gate);
            if let Some(done) = unbound(io, (channel, provider), parts).await {
                return done;
            }
            let boundary = candidate.fix_late_boundary(|| LateBoundary {
                takeover_after: events.last().map_or(0, |event| event.seq),
                sends,
            });
            let floor = claude::Floor {
                seq: boundary.takeover_after,
                sends: boundary.sends,
            };
            let reserved =
                candidate.child_surface().is_some() && claude::thread::is_protected(&events);
            let mut looked = claude::look(&at, &events, floor).await;
            if let claude::Look::Pass(_) = &looked
                && let Some(first) = claude::look_first_successor(&at, &events, sends).await
            {
                looked = first;
            }
            if let Some(reason) = looked.adoption_reason() {
                candidate.observe_late_adoption_reason(reason);
            }
            match looked {
                claude::Look::Committed => {
                    tracing::info!(channel, ?floor, "[tui_o] Claude takeover committed");
                    return true;
                }
                claude::Look::Final(detail) => {
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
                claude::Look::Wait(detail) => {
                    if logged.as_ref() != Some(&detail) {
                        tracing::info!(channel, detail, "[tui_o] Claude takeover waits");
                        logged = Some(detail);
                    }
                    // Claude writes the turn's output records after its prompt; look again soon.
                    if short < 40 {
                        short += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        continue;
                    }
                    wake.wait().await;
                    continue;
                }
                claude::Look::Pass(detail) => {
                    if logged.as_ref() != Some(&detail) {
                        tracing::info!(
                            channel,
                            detail,
                            "[tui_o] Claude takeover skips this source"
                        );
                        logged = Some(detail);
                    }
                }
            }
            if reserved {
                wake.wait().await;
                continue;
            }
            short = 0;
            if let Ok((bound, _)) = adoption::logged(&events)
                && let Some(source) = bound.last()
                && events
                    .iter()
                    .rev()
                    .find(|event| {
                        crate::services::tui_o::writer::rotation::bound_source(event)
                            == Some(*source)
                    })
                    .is_some_and(|event| event.seq <= boundary.takeover_after)
            {
                let waiting = Waiting {
                    io,
                    channel,
                    provider,
                    candidate,
                    gate,
                    store,
                    log,
                };
                match deferred::attempt(&waiting, events).await {
                    Ok(()) => return true,
                    Err(refused) if refused.hold == Hold::Final => {
                        release(candidate, &alarms, channel, &refused.to_string());
                        return false;
                    }
                    Err(refused) => {
                        let detail = refused.to_string();
                        if logged.replace(detail.clone()) != Some(detail.clone()) {
                            tracing::info!(channel, detail, "[tui_o] transcript adoption waits");
                        }
                    }
                }
                wake.wait().await;
                continue;
            }
            let no_bound_source = first_bound(&events).is_none()
                && !events.iter().any(|event| {
                    matches!(
                        &event.record,
                        BindingRecord::Bound {
                            new: BindingTarget::Pending { .. },
                            ..
                        }
                    )
                });
            match adoption::logged(&events) {
                Err(refused) if refused.hold == Hold::Binding => {}
                Err(_) if no_bound_source => {}
                Err(refused) => {
                    candidate.observe_late_adoption_reason(
                        "binding log did not prove an adoptable source",
                    );
                    release(candidate, &alarms, channel, &refused.to_string());
                    return false;
                }
                Ok(_) => {}
            }
        }
        wake.wait().await;
    }
}
