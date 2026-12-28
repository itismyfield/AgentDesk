use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use crate::domain::ids::ChannelId;
use poise::serenity_prelude::cache::Cache;

use super::api::CatchUpDiscordApi;
use super::boot_scan::gateway_read_target;
use super::clock::{CatchUpClock, SYSTEM_CLOCK};
use super::{CatchUpRetryState, SharedData};
use crate::domain::provider::ProviderKind;

pub(in crate::services::discord) type RegisterCandidates =
    fn(&SharedData, &ProviderKind, HashMap<ChannelId, bool>);

pub(super) struct CatchUpDeps<'a, A: CatchUpDiscordApi + ?Sized> {
    pub(super) boot: Option<RegisterCandidates>,
    pub(super) gateway: Option<&'a Cache>,
    pub(super) api: &'a A,
    pub(super) shared: &'a Arc<SharedData>,
    pub(super) provider: &'a ProviderKind,
    pub(super) retry_checkpoints: &'a HashMap<ChannelId, CatchUpRetryState>,
    pub(super) pending_retry_channels: &'a HashSet<ChannelId>,
    pub(super) clock: &'a dyn CatchUpClock,
}

static EMPTY_RETRY_CHECKPOINTS: LazyLock<HashMap<ChannelId, CatchUpRetryState>> =
    LazyLock::new(HashMap::new);
static EMPTY_PENDING_RETRY_CHANNELS: LazyLock<HashSet<ChannelId>> = LazyLock::new(HashSet::new);

impl<'a, A: CatchUpDiscordApi + ?Sized> CatchUpDeps<'a, A> {
    pub(super) fn new(api: &'a A, shared: &'a Arc<SharedData>, provider: &'a ProviderKind) -> Self {
        Self {
            boot: None,
            gateway: None,
            api,
            shared,
            provider,
            retry_checkpoints: &EMPTY_RETRY_CHECKPOINTS,
            pending_retry_channels: &EMPTY_PENDING_RETRY_CHANNELS,
            clock: &SYSTEM_CLOCK,
        }
    }

    pub(super) fn with_retry_checkpoints(
        mut self,
        retry_checkpoints: &'a HashMap<ChannelId, CatchUpRetryState>,
    ) -> Self {
        self.retry_checkpoints = retry_checkpoints;
        self
    }

    pub(super) fn with_pending_retry_channels(
        mut self,
        pending_retry_channels: &'a HashSet<ChannelId>,
    ) -> Self {
        self.pending_retry_channels = pending_retry_channels;
        self
    }

    pub(super) fn announced(&self, channel: ChannelId) -> Option<u64> {
        gateway_read_target(self.gateway?, channel)
    }

    pub(super) fn retry_owed(&self, channel: ChannelId) -> bool {
        self.retry_checkpoints.contains_key(&channel)
            || self.shared.catch_up_retry_pending.contains_key(&channel)
            || self.shared.catch_up_scan_in_progress.contains_key(&channel)
    }

    #[cfg(any(test, all(feature = "test-support", unix)))]
    pub(super) fn with_clock(mut self, clock: &'a dyn CatchUpClock) -> Self {
        self.clock = clock;
        self
    }
}
