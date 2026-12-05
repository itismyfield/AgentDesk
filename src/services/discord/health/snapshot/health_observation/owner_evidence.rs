//! Owner-binding evidence for a withdrawn vote, gathered after every health read ends; a channel
//! without it keeps its vote, and the channel is re-read so absence and idleness hold together.

use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;
use serde_json::Value;
use tokio::time::{Instant, timeout_at};

use super::super::super::session_enrichment::{
    TmuxObservationBudget, mailbox_idle, owned_executors_absent,
};
use super::super::super::{HealthRegistry, ProviderEntry};
use super::super::HealthStatus;
use crate::services::discord::tmux_watcher_registry::{
    AuthoritativeSessionBinding, owner_observation_epoch, with_owner_publication,
};
use crate::services::discord::{self, SharedData};
use crate::services::provider::ProviderKind;

tokio::task_local! {
    /// The channels of this request whose vote waits only on their owner bindings.
    static AWAITING: RefCell<Vec<Awaiting>>;
}

struct Awaiting {
    shared: Arc<SharedData>,
    provider: String,
    provider_kind: ProviderKind,
    channel: ChannelId,
    /// The owner sessions the observation saw, sorted.
    owners: Vec<String>,
    tmux: TmuxObservationBudget,
}

fn session_names(bindings: &[AuthoritativeSessionBinding]) -> Vec<String> {
    let mut names: Vec<_> = bindings
        .iter()
        .map(|b| b.tmux_session_name.clone())
        .collect();
    names.sort_unstable();
    names
}

/// Leaves `channel`'s `owners` to the end of the request. Outside a request nothing gathers them
/// and the vote stands, as it does without a provider whose in-flight row could be read again.
pub(super) fn defer(
    entry: &ProviderEntry,
    provider_kind: Option<&ProviderKind>,
    channel: ChannelId,
    owners: &[AuthoritativeSessionBinding],
    tmux: &TmuxObservationBudget,
) {
    let Some(provider_kind) = provider_kind.cloned() else {
        return;
    };
    let awaiting = Awaiting {
        shared: entry.shared.clone(),
        provider: entry.name.clone(),
        provider_kind,
        channel,
        owners: session_names(owners),
        tmux: tmux.with_remaining(std::time::Duration::ZERO),
    };
    let _ = AWAITING.try_with(|all| all.borrow_mut().push(awaiting));
}

impl HealthRegistry {
    pub(crate) async fn owner_evidence_scope<F: Future>(request: F) -> F::Output {
        AWAITING.scope(RefCell::default(), request).await
    }

    /// Withdraws the votes whose owner bindings are all witnessed absent in the time left before
    /// `deadline`.
    pub(crate) async fn settle_owner_evidence(
        mut status: HealthStatus,
        mut json: Value,
        deadline: Instant,
    ) -> (HealthStatus, Value) {
        for waiting in AWAITING.try_with(RefCell::take).unwrap_or_default() {
            let left = deadline.saturating_duration_since(Instant::now());
            let mut tmux = waiting.tmux.with_remaining(left);
            let idle = waiting.still_idle(&mut tmux);
            if let Ok(Some(epoch)) = timeout_at(deadline, idle).await {
                let _ = with_owner_publication(epoch, |_| {
                    waiting.withdraw(&mut status, &mut json);
                });
            }
        }
        (status, json)
    }
}

impl Awaiting {
    /// Tie the owner probes and mailbox read to one registry epoch.
    async fn still_idle(&self, tmux: &mut TmuxObservationBudget) -> Option<u64> {
        let Self {
            shared,
            provider_kind,
            channel,
            owners,
            ..
        } = self;
        let epoch = owner_observation_epoch()?;
        let bound = shared
            .tmux_watchers
            .authoritative_session_bindings(*channel);
        let row_absent = || {
            matches!(
                discord::inflight::load_inflight_state_read_only_result(
                    provider_kind,
                    channel.get()
                ),
                Ok(None)
            )
        };
        if session_names(&bound) != *owners
            || shared.tmux_watchers.channel_binding(channel).is_some()
            || !owned_executors_absent(owners, tmux).await
            || !row_absent()
        {
            return None;
        }
        let mailbox = shared.mailbox_peek(*channel)?;
        let snapshot = mailbox.try_snapshot().await.ok()?;
        (mailbox_idle(&snapshot)
            && row_absent()
            && shared
                .mailbox_peek(*channel)
                .is_some_and(|current| current.same_actor(&mailbox)))
        .then_some(epoch)
    }

    /// Moves the vote beside the degraded reasons. Every `Degraded` of a snapshot names a reason,
    /// so one left without any was degraded by these votes alone.
    fn withdraw(&self, status: &mut HealthStatus, json: &mut Value) {
        let Self {
            provider, channel, ..
        } = self;
        let mailboxes = json.get_mut("mailboxes").and_then(Value::as_array_mut);
        for mailbox in mailboxes.into_iter().flatten() {
            if mailbox["provider"] == *provider && mailbox["channel_id"] == channel.get() {
                mailbox["reachability"]["health_polarity_abstained"] = true.into();
            }
        }
        let vote = Value::from(format!("relay_verdict_unknown_{provider}_{channel}"));
        let reasons = json.get_mut("degraded_reasons");
        let Some(reasons) = reasons.and_then(Value::as_array_mut) else {
            return;
        };
        let Some(at) = reasons.iter().position(|reason| *reason == vote) else {
            return;
        };
        reasons.remove(at);
        if reasons.is_empty() && *status == HealthStatus::Degraded {
            *status = HealthStatus::Healthy;
        }
        let idle = json.get_mut("idle_unobserved_relays");
        if let Some(idle) = idle.and_then(Value::as_array_mut) {
            idle.push(vote);
        }
    }
}
