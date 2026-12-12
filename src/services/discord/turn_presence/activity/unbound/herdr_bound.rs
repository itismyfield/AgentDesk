//! A Herdr channel's own admitted Bound execution, found before any watcher claims it.
use super::*;
use crate::services::discord::SharedData;
use crate::services::session_host::thread_host::current_execution_cached;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

/// The logical session of this node's Bound Herdr execution on `channel` once a reconcile admitted
/// it, judged as a claimed watcher would be; `None` leaves the channel to the Unbound read.
pub(in crate::services::discord::turn_presence::activity) async fn admitted(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    let endpoint = current_execution_cached(channel.get()).endpoint()?;
    let pool = shared.pg_pool.as_ref()?;
    let row = live::canonical(pool, provider, &shared.token_hash, channel).await;
    let admission = Admission::local(shared, provider, channel, &row, &endpoint)?;
    admission.admitted.then_some(admission.logical)
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Admission {
    logical: String,
    nonce: String,
    pub(super) admitted: bool,
}

impl Admission {
    pub(super) fn local(
        shared: &SharedData,
        provider: &ProviderKind,
        channel: ChannelId,
        row: &HostedLookup,
        endpoint: &ChannelEndpoint,
    ) -> Option<Self> {
        let HostedLookup::Found(found) = row else {
            return None;
        };
        let HostedRecord::Known(record) = &found.record else {
            return None;
        };
        let owner = &record.owner;
        let logical = &owner.logical_key;
        if !local_owner(
            owner,
            provider,
            channel.get(),
            &shared.token_hash,
            logical,
            crate::config::session_hosts::local_node().as_deref(),
        ) || owner.runtime_root != crate::config::runtime_root()?.display().to_string()
            || !herdr_record_at(found, HostedState::Bound, owner, endpoint)
        {
            return None;
        }
        Some(Self {
            logical: logical.clone(),
            nonce: record.execution_nonce.clone(),
            admitted: Self::read(logical, &record.execution_nonce),
        })
    }

    fn read(logical: &str, nonce: &str) -> bool {
        crate::services::tui_prompt_dedupe::herdr_listing(logical)
            .is_some_and(|(listed, admitted)| admitted && listed == nonce)
    }

    pub(super) fn current(&self) -> bool {
        self.admitted == Self::read(&self.logical, &self.nonce)
    }
}
