//! The owner-binding evidence a withdrawn vote needs. It is gathered only once every read of the
//! health request has ended, so no read waits on it; a channel left without it keeps its vote.
//! The channel is read again after it: an absence and an idle channel seen at different times
//! never prove the two held together (#8478 review P1-1).

use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;
use serde_json::Value;
use tokio::time::{Instant, timeout_at};

use super::super::super::reachability::idle_unobserved;
use super::super::super::session_enrichment::{TmuxObservationBudget, owned_executors_absent};
use super::super::super::{HealthRegistry, ProviderEntry};
use super::super::HealthStatus;
use crate::services::discord::tmux_watcher_registry::AuthoritativeSessionBinding;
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
            if timeout_at(deadline, idle).await.unwrap_or(false) {
                waiting.withdraw(&mut status, &mut json);
            }
        }
        (status, json)
    }
}

impl Awaiting {
    /// Every owner seen is witnessed absent, and after that the channel still has those owners
    /// only, no watcher, no in-flight row and an idle mailbox.
    async fn still_idle(&self, tmux: &mut TmuxObservationBudget) -> bool {
        let Self {
            shared,
            provider_kind,
            channel,
            owners,
            ..
        } = self;
        if !owned_executors_absent(owners, tmux).await {
            return false;
        }
        let bound = shared
            .tmux_watchers
            .authoritative_session_bindings(*channel);
        let row =
            discord::inflight::load_inflight_state_read_only_result(provider_kind, channel.get());
        session_names(&bound) == *owners
            && shared.tmux_watchers.channel_binding(channel).is_none()
            && matches!(row, Ok(None))
            && idle_unobserved::mailbox_idle(&discord::mailbox_snapshot(shared, *channel).await)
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
