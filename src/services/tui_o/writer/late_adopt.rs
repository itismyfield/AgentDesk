use tokio::sync::watch;

use super::binding::BindingEvents;
use super::host::{BootRetry, HostIo, release, until_owned};
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::OStore;

pub mod claude;
pub(super) mod codex;

/// Subscribe before reading; a closed notice still gets the bounded disk fallback.
pub(super) struct Wake {
    binding: watch::Receiver<u64>,
    config: watch::Receiver<Option<std::sync::Arc<crate::config::Config>>>,
    binding_open: bool,
    config_open: bool,
    retry: BootRetry,
}

impl Wake {
    pub(super) fn new(log: &impl BindingEvents, channel: u64) -> Self {
        Self {
            binding: log.subscribe(channel),
            config: crate::config_live_reload::subscribe(),
            binding_open: true,
            config_open: true,
            retry: BootRetry::default(),
        }
    }

    pub(super) async fn wait(&mut self) {
        let retry = std::time::Duration::from_secs(5);
        tokio::select! {
            result = self.binding.changed(), if self.binding_open => {
                self.binding_open = result.is_ok();
                self.retry.reset();
            }
            result = self.config.changed(), if self.config_open => {
                self.config_open = result.is_ok();
                self.retry.reset();
            }
            () = self.retry.wait(retry) => {}
        }
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn thread_plan_for_test(
    events: &[super::binding::BindingEvent],
    parent: u64,
) -> Option<(
    (crate::services::tui_o::shadow::SourceId, u64),
    Vec<crate::services::tui_o::store::InitSource>,
)> {
    claude::thread::plan(events, parent)
}

pub(super) async fn unbound<I: HostIo>(
    io: &I,
    at: (u64, ShadowProvider),
    ((store, log), candidate, gate): ((&OStore, &I::Bindings), &Candidate, &OwnershipGate),
) -> Option<bool> {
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
    let Some(surface) = candidate.child_surface() else {
        return super::host::first_init::prelaunch(
            io,
            (channel, provider),
            store,
            log,
            candidate,
            gate,
        )
        .await;
    };
    let parent = surface.parent();
    let takeover = codex::Takeover {
        io,
        channel,
        store,
        log,
        candidate,
        gate,
        provider,
        origin: crate::services::tui_o::store::InitOrigin::LateClaudeTakeover,
        protected_parent: Some(parent),
    };
    let alarms = io.alarms();
    let mut wake = Wake::new(log, channel);
    let mut checked = false;
    let (mut short, mut logged) = (0, None);
    while candidate.peek() == Adoption::Deferred {
        until_owned(gate).await;
        if !checked {
            let expected = gate.current();
            let facts = io.activation_facts(channel, provider).await;
            if gate.current() != expected || !super::host::owned_now(gate) {
                continue;
            }
            if let Ok(facts) = facts {
                if let Some(detail) = facts.final_blocker() {
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
                checked = true;
            }
        }
        let events = match takeover.events() {
            Ok(events) => events,
            Err(error) => {
                release(candidate, &alarms, channel, error.detail());
                return false;
            }
        };
        if let Some(done) = unbound(io, (channel, provider), ((store, log), candidate, gate)).await
        {
            return done;
        }
        if let Some(result) = claude::attempt(&takeover, &events, parent).await {
            use codex::Taken;
            match result {
                Ok(()) => return true,
                Err(Taken::Final(detail)) => {
                    release(candidate, &alarms, channel, &detail);
                    return false;
                }
                Err(Taken::Retry(_) | Taken::Again(_)) if short < 40 => {
                    short += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    continue;
                }
                Err(error) => {
                    let detail = error.detail();
                    if logged.as_deref() != Some(detail) {
                        tracing::info!(channel, detail, "[tui_o] Claude thread adoption waits");
                        logged = Some(detail.to_owned());
                    }
                }
            }
        }
        wake.wait().await;
    }
    false
}
