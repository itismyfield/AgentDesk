//! Recheck owner-only bindings after the ordinary health reads finish.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::ChannelId;
use tokio::time::{Instant, timeout_at};

use super::super::ProviderEntry;
use super::super::reachability::ledger::ledger_path;
use super::super::session_enrichment::{
    ExecutorWitness, TmuxObservationBudget, witness_tmux_session_within,
};
use super::{DiscordHealthSnapshot, HealthStatus};
use crate::services::discord::SharedData;
use crate::services::discord::inflight::load_inflight_state_read_only_result;
use crate::services::discord::tmux_watcher_registry::{
    AuthoritativeSessionBinding, owner_observation_epoch, with_owner_publication,
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

pub(super) fn mailbox_idle(mailbox: &ChannelMailboxSnapshot) -> bool {
    !mailbox.holds_input()
        && mailbox.pending_user_dispatch.is_none()
        && mailbox.cancel_token.is_none()
        && mailbox.active_request_owner.is_none()
        && mailbox.recovery_started_at.is_none()
}

pub(super) struct PendingIdleRelayVote {
    shared: Arc<SharedData>,
    provider: String,
    provider_kind: ProviderKind,
    channel: ChannelId,
    owners: Vec<AuthoritativeSessionBinding>,
    tmux: TmuxObservationBudget,
}

impl fmt::Debug for PendingIdleRelayVote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingIdleRelayVote")
            .field("provider", &self.provider)
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl PendingIdleRelayVote {
    pub(super) fn new(
        entry: &ProviderEntry,
        provider_kind: ProviderKind,
        channel: ChannelId,
        owners: Vec<AuthoritativeSessionBinding>,
        tmux: &TmuxObservationBudget,
    ) -> Self {
        Self {
            shared: Arc::clone(&entry.shared),
            provider: entry.name.clone(),
            provider_kind,
            channel,
            owners,
            tmux: tmux.with_remaining(Duration::ZERO),
        }
    }

    async fn idle_at(&self, deadline: Instant) -> Option<u64> {
        let epoch = owner_observation_epoch()?;
        let left = deadline.checked_duration_since(Instant::now())?;
        let mut tmux = self.tmux.with_remaining(left);
        let registry = &self.shared.tmux_watchers;
        if registry.authoritative_session_bindings(self.channel) != self.owners
            || registry.channel_binding(&self.channel).is_some()
        {
            return None;
        }
        for owner in &self.owners {
            if witness_tmux_session_within(Some(&owner.tmux_session_name), &mut tmux).await
                != ExecutorWitness::Absent
            {
                return None;
            }
        }

        let mailbox = self.shared.mailbox_peek(self.channel)?;
        let observed = mailbox.try_snapshot().await.ok()?;
        let row = load_inflight_state_read_only_result(&self.provider_kind, self.channel.get());
        let ledger = ledger_path(&self.provider_kind, self.channel.get())?;
        let ledger_absent = std::fs::symlink_metadata(ledger)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        (mailbox_idle(&observed)
            && matches!(row, Ok(None))
            && ledger_absent
            && self
                .shared
                .mailbox_peek(self.channel)
                .is_some_and(|current| current.same_actor(&mailbox)))
        .then_some(epoch)
    }

    fn withdraw(&self, snapshot: &mut DiscordHealthSnapshot) -> bool {
        let vote = format!("relay_verdict_unknown_{}_{}", self.provider, self.channel);
        let Some(index) = snapshot
            .degraded_reasons
            .iter()
            .position(|reason| *reason == vote)
        else {
            return false;
        };
        snapshot
            .idle_unobserved_relays
            .push(snapshot.degraded_reasons.remove(index));
        if let Some(entry) = snapshot
            .mailboxes
            .iter_mut()
            .find(|entry| entry.provider == self.provider && entry.channel_id == self.channel.get())
        {
            entry.reachability.health_polarity_abstained = true;
        }
        true
    }
}

impl DiscordHealthSnapshot {
    /// Withdraw votes only while the observed owner set is still current and the deadline holds.
    pub(crate) async fn settle_idle_relay_votes(&mut self, deadline: Instant) -> bool {
        let mut changed = false;
        for pending in std::mem::take(&mut self.pending_idle_relay_votes) {
            if Instant::now() >= deadline {
                break;
            }
            if let Ok(Some(epoch)) = timeout_at(deadline, pending.idle_at(deadline)).await {
                changed |= with_owner_publication(epoch, |_| {
                    Instant::now() < deadline && pending.withdraw(self)
                })
                .unwrap_or(false);
            }
        }
        if changed && self.status == HealthStatus::Degraded && self.degraded_reasons.is_empty() {
            self.status = HealthStatus::Healthy;
        }
        changed
    }
}
