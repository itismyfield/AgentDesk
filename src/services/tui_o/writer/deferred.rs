use super::activation;
use super::adoption::{self, Hold, Refused, Snapshot};
use super::binding::{BindingEvent, BindingEvents};
use super::host::{FencedFacts, HostIo, release, stop, until_owned};
use super::late_adopt::{Observed, Wake};
use crate::services::tui_o::channel_policy::{Adoption, Candidate};
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::OStore;

pub(super) struct Waiting<'a, I: HostIo> {
    pub(super) io: &'a I,
    pub(super) channel: u64,
    pub(super) provider: ShadowProvider,
    pub(super) candidate: &'a Candidate,
    pub(super) gate: &'a OwnershipGate,
    pub(super) store: &'a OStore,
    pub(super) log: &'a I::Bindings,
}

pub(super) async fn pin(
    events: Vec<BindingEvent>,
    channel: u64,
    require_close: bool,
) -> Result<Snapshot, Refused> {
    tokio::task::spawn_blocking(move || {
        if require_close {
            adoption::pin_closed(&events, channel)
        } else {
            adoption::pin(&events, channel)
        }
    })
    .await
    .map_err(|error| Refused::retry(format!("pin task: {error}")))?
}

pub(super) async fn retry<I: HostIo>(waiting: Waiting<'_, I>) -> bool {
    let (candidate, channel) = (waiting.candidate, waiting.channel);
    let alarms = waiting.io.alarms();
    let mut wake = Wake::new(waiting.log, channel);
    let mut logged = None;
    while candidate.peek() == Adoption::Deferred {
        until_owned(waiting.gate).await;
        let events = waiting
            .log
            .binding_events_since(channel, 0)
            .map(super::renumbered::first_named);
        let observed = Observed::new(events.as_deref().unwrap_or_default());
        let result = match events {
            Ok(events) => attempt(&waiting, events, false).await,
            Err(detail) => Err(Refused::retry(detail)),
        };
        match result {
            Ok(()) => return true,
            Err(refused) if stop_after_refusal(&waiting, &alarms, &refused) => return false,
            Err(refused) => {
                let detail = refused.to_string();
                if logged.replace(detail.clone()) != Some(detail.clone()) {
                    tracing::info!(channel, detail, "[tui_o] transcript adoption waits");
                }
                observed.wait(&mut wake, &waiting, refused.hold).await;
            }
        }
    }
    false
}

pub(super) fn stop_after_refusal<I: HostIo>(
    waiting: &Waiting<'_, I>,
    alarms: &I::Alarms,
    refused: &Refused,
) -> bool {
    let (candidate, channel) = (waiting.candidate, waiting.channel);
    if candidate.peek() != Adoption::Deferred {
        stop(
            candidate,
            alarms,
            channel,
            &format!("first activation: {refused}"),
        );
    } else if refused.hold == Hold::Final {
        release(candidate, alarms, channel, &refused.to_string());
    } else {
        return false;
    }
    true
}

pub(super) async fn attempt<I: HostIo>(
    waiting: &Waiting<'_, I>,
    events: Vec<BindingEvent>,
    require_close: bool,
) -> Result<(), Refused> {
    let (io, channel, provider) = (waiting.io, waiting.channel, waiting.provider);
    let Some(expected) = waiting.gate.current().epoch() else {
        return Err(Refused::retry(
            "gateway ownership changed before O activation",
        ));
    };
    if io.intake_busy(channel).await {
        return Err(Refused::new(
            Hold::Mailbox,
            "an active turn or pending input holds the channel",
        ));
    }
    let snapshot = pin(events, channel, require_close).await?;
    #[cfg(any(test, feature = "test-support"))]
    activation::test_hook::run(channel, activation::test_hook::Step::BeforeFence)
        .map_err(Refused::retry)?;
    let FencedFacts { hold, facts } = io
        .intake_fence(channel, provider)
        .await
        .map_err(Refused::retry)?;
    let activated = (|| {
        #[cfg(any(test, feature = "test-support"))]
        activation::test_hook::run(channel, activation::test_hook::Step::AfterFence)
            .map_err(Refused::retry)?;
        if let Some(detail) = facts.final_blocker(waiting.candidate) {
            return Err(Refused::new(Hold::Final, detail));
        }
        if let Some(detail) = facts.transient_blocker() {
            return Err(Refused::new(Hold::Intake, detail));
        }
        let mut rechecked = None;
        let sources = || {
            snapshot.recheck(waiting.log, channel).map_err(|refused| {
                let detail = refused.to_string();
                rechecked = Some(refused);
                detail
            })
        };
        waiting
            .gate
            .admit(|epoch| {
                (epoch == expected).then(|| {
                    activation::activate_with(
                        waiting.store,
                        channel,
                        Ok(facts),
                        waiting.candidate,
                        sources,
                    )
                })
            })
            .flatten()
            .ok_or_else(|| Refused::retry("gateway ownership changed before O activation"))?
            .map_err(|detail| rechecked.unwrap_or_else(|| Refused::retry(detail)))
    })();
    if let Err(error) = hold.release().await {
        tracing::warn!(channel, %error, "[tui_o] intake fence rollback failed");
    }
    activated
}
