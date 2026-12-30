use tokio::sync::watch;

use super::adoption::{self, Hold};
use super::binding::{BindingEvent, BindingEvents, BindingRecord, BindingTarget, bound_source};
use super::deferred;
use super::host::{BootRetry, HostIo, Waiting, release, until_owned};
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::capture::Fingerprint;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::OStore;

pub mod claude;
pub(super) mod codex;

pub(super) struct Wake {
    binding: watch::Receiver<u64>,
    config: watch::Receiver<Option<std::sync::Arc<crate::config::Config>>>,
    binding_open: bool,
    config_open: bool,
    quick: Option<u8>,
    retry: BootRetry,
}

impl Wake {
    pub(super) fn new(log: &impl BindingEvents, channel: u64) -> Self {
        Self {
            binding: log.subscribe(channel),
            config: crate::config_live_reload::subscribe(),
            binding_open: true,
            config_open: true,
            quick: None,
            retry: BootRetry::default(),
        }
    }

    pub(super) async fn wait(&mut self) -> bool {
        let retry = match &mut self.quick {
            Some(left) if *left > 0 => {
                *left -= 1;
                std::time::Duration::from_millis(250)
            }
            _ => std::time::Duration::from_secs(5),
        };
        tokio::select! {
            result = self.binding.changed(), if self.binding_open => {
                self.binding_open = result.is_ok();
                self.retry.reset();
                true
            }
            result = self.config.changed(), if self.config_open => {
                self.config_open = result.is_ok();
                self.retry.reset();
                true
            }
            () = self.retry.wait(retry) => false
        }
    }
}

pub(super) struct Observed {
    seq: u64,
    files: Vec<(SourceId, Option<Fingerprint>)>,
}

impl Observed {
    pub(super) fn new(events: &[BindingEvent]) -> Self {
        let files = events
            .iter()
            .filter_map(bound_source)
            .map(|source| (source.clone(), Fingerprint::path(source).ok()))
            .collect();
        Self {
            seq: events.last().map_or(0, |event| event.seq),
            files,
        }
    }

    pub(super) async fn wait<I: HostIo>(&self, wake: &mut Wake, at: &Waiting<'_, I>, hold: Hold) {
        use notify::Watcher;
        let mut owner = at.gate.subscribe();
        let epoch = at.gate.current().epoch();
        let signal = std::sync::Arc::new(tokio::sync::Notify::new());
        let _watch = if hold == Hold::OpenTurn
            && let Some((source, _)) = self.files.last()
        {
            let wake = signal.clone();
            notify::recommended_watcher(move |_: notify::Result<notify::Event>| wake.notify_one())
                .ok()
                .and_then(|mut watcher| {
                    watcher
                        .watch(&source.path, notify::RecursiveMode::NonRecursive)
                        .ok()?;
                    Some(watcher)
                })
        } else {
            None
        };
        let mut first = at.candidate.first_changes();
        loop {
            tokio::select! {
                _ = owner.wait_for(|now| now.epoch() != epoch) => return,
                _ = signal.notified() => {},
                _ = first.changed() => return,
                changed = wake.wait() => if changed {return;},
            }
            if at.candidate.peek() != Adoption::Deferred || !super::host::owned_now(at.gate) {
                return;
            }
            let unchanged = match hold {
                Hold::Binding | Hold::OpenTurn => {
                    self.files
                        .iter()
                        .all(|(source, old)| Fingerprint::path(source).ok() == *old)
                        && at
                            .log
                            .binding_events_since(at.channel, self.seq)
                            .is_ok_and(|new| new.is_empty())
                }
                Hold::Mailbox => at.io.intake_busy(at.channel).await,
                Hold::Intake => at
                    .io
                    .activation_facts(at.channel, at.provider)
                    .await
                    .is_ok_and(|facts| {
                        facts.final_blocker(at.candidate).is_none()
                            && facts.transient_blocker().is_some()
                    }),
                Hold::Final | Hold::Retry => false,
            };
            if !unchanged {
                return;
            }
        }
    }
}

pub fn first_bound(events: &[BindingEvent]) -> Option<(SourceId, u64)> {
    events
        .iter()
        .find_map(|event| Some((bound_source(event)?.clone(), event.seq)))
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

async fn unbound<I: HostIo>(
    io: &I,
    at: (u64, ShadowProvider),
    ((store, log), candidate, gate): ((&OStore, &I::Bindings), &Candidate, &OwnershipGate),
) -> Result<bool, adoption::Refused> {
    super::host::first_init::prelaunch_once(io, at, store, log, candidate, (gate, false)).await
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
    if crate::services::tui_o::cutover::intake_route::prelaunch_reserved(channel) {
        let at = (channel, provider);
        return super::host::first_init::prelaunch(io, at, store, log, candidate, gate).await;
    }
    let alarms = io.alarms();
    let mut wake = Wake::new(log, channel);
    let mut checked = false;
    let at = Waiting {
        provider,
        io,
        channel,
        store,
        log,
        candidate,
        gate,
    };
    let (mut logged, mut skipped) = (None, None);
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
                    if let Some(detail) = facts.final_blocker(candidate) {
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
            let observed = Observed::new(&events);
            let parts = ((store, log), candidate, gate);
            let refusal = match unbound(io, (channel, provider), parts).await {
                Ok(done) => return done,
                Err(reason) => reason,
            };
            let floor = candidate.fix_late_boundary(|| events.last().map_or(0, |event| event.seq));
            let prelaunch = refusal.to_string();
            let mut looked = claude::look(&at, &events, floor, &prelaunch).await;
            if let claude::Look::Pass(_) = &looked
                && let Some(first) = claude::look_first_successor(&at, &events).await
            {
                looked = first;
            }
            if let Some(reason) = looked.adoption_reason() {
                candidate.observe_late_adoption_reason(reason);
            }
            match looked {
                claude::Look::Committed => {
                    tracing::info!(channel, floor, "[tui_o] Claude takeover committed");
                    return true;
                }
                claude::Look::Final(detail) => {
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
                claude::Look::Wait(detail, hold) => {
                    if logged.as_ref() != Some(&detail) {
                        tracing::info!(channel, detail, "[tui_o] Claude takeover waits");
                        logged = Some(detail);
                    }
                    wake.quick.get_or_insert(40);
                    observed.wait(&mut wake, &at, hold).await;
                    continue;
                }
                claude::Look::Pass(detail) => {
                    let reasons = (detail, prelaunch);
                    if skipped.as_ref() != Some(&reasons) {
                        tracing::info!(channel, floor, detail = %reasons.0, prelaunch = %reasons.1, "[tui_o] Claude takeover skips this source");
                        skipped = Some(reasons);
                    }
                }
            }
            if candidate.child_surface().is_some() {
                observed.wait(&mut wake, &at, refusal.hold).await;
                continue;
            }
            wake.quick = None;
            let Some(refused) = adoption::logged(&events).err() else {
                match deferred::attempt(&at, events, true).await {
                    Ok(()) => return true,
                    Err(refused) if deferred::stop_after_refusal(&at, &alarms, &refused) => {
                        return false;
                    }
                    Err(refused) => {
                        let detail = refused.to_string();
                        if logged.replace(detail.clone()) != Some(detail.clone()) {
                            tracing::info!(channel, detail, "[tui_o] transcript adoption waits");
                        }
                        observed.wait(&mut wake, &at, refused.hold).await;
                    }
                }
                continue;
            };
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
            if refused.hold != Hold::Binding && !no_bound_source {
                candidate
                    .observe_late_adoption_reason("binding log did not prove an adoptable source");
                release(candidate, &alarms, channel, &refused.to_string());
                return false;
            }
            if refused.hold == Hold::Binding {
                observed.wait(&mut wake, &at, Hold::Binding).await;
                continue;
            }
        }
        wake.wait().await;
    }
}
