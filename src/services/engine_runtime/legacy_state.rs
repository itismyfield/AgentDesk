//! Transitional storage keeps SDK map keys at the adapter boundary.

use poise::serenity_prelude::ChannelId;

pub struct LegacyState {
    /// Weak entries are pruned by the existing transition-lock lookup.
    pub session_transition_locks:
        crate::services::discord::session_transition::SessionTransitionLocks,
    pub core: tokio::sync::Mutex<super::session::CoreState>,
    pub turn_start_times: dashmap::DashMap<ChannelId, std::time::Instant>,
}
