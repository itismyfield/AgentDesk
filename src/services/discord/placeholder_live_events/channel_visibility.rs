//! Channel-kind authority for optional panel surfaces. It lives beside, not inside,
//! the per-turn panel state so turn clears and session resets keep a known DM.

use dashmap::DashMap;
use poise::serenity_prelude::{Channel, ChannelId};

/// Ordered so that merging keeps any known kind and lets Dm win over Guild.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum PanelChannelKind {
    #[default]
    Unknown,
    Guild,
    Dm,
}

impl PanelChannelKind {
    fn from_dm_hint(dm_hint: Option<bool>) -> Self {
        match dm_hint {
            Some(true) => Self::Dm,
            Some(false) => Self::Guild,
            None => Self::Unknown,
        }
    }

    /// A failed or unsupported lookup is not an observation.
    fn from_lookup(channel: Option<&Channel>) -> Self {
        match channel {
            Some(Channel::Private(_)) => Self::Dm,
            Some(Channel::Guild(_)) => Self::Guild,
            _ => Self::Unknown,
        }
    }
}

/// Never cleared: a channel's kind outlives its turns and sessions.
#[derive(Debug, Default)]
pub(super) struct PanelChannelKinds(DashMap<ChannelId, PanelChannelKind>);

impl PanelChannelKinds {
    fn record(&self, channel_id: ChannelId, observed: PanelChannelKind) {
        if observed == PanelChannelKind::Unknown {
            return;
        }
        let mut kind = self.0.entry(channel_id).or_default();
        *kind = (*kind).max(observed);
    }
}

impl super::PlaceholderLiveEvents {
    /// Records the gateway DM hint and a successful lookup; absent ones record nothing.
    pub fn observe_panel_channel_kind(
        &self,
        channel_id: ChannelId,
        dm_hint: Option<bool>,
        lookup: Option<&Channel>,
    ) {
        let observed =
            PanelChannelKind::from_dm_hint(dm_hint).max(PanelChannelKind::from_lookup(lookup));
        self.panel_channel_kinds.record(channel_id, observed);
    }
}
