#[cfg(unix)]
use super::SharedData;
use crate::domain::ids::ChannelId;
#[cfg(unix)]
use crate::{domain::provider::ProviderKind, services::provider::CancelToken};
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
pub mod active_supply;
#[cfg(unix)]
pub mod cleanup;
pub mod done_ledger;
#[cfg(unix)]
mod episode;
pub mod execution_context;
#[cfg(unix)]
mod finalize;
#[cfg(unix)]
pub mod live_turn;
#[cfg(unix)]
pub mod native_control;
#[cfg(unix)]
pub mod native_effects;
#[cfg(unix)]
pub mod native_prepare;
mod recall_feedback;
pub mod terminal_handler;
pub mod transcript_lines;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TurnKey {
    pub(in crate::services::chat) episode: Option<[u8; 32]>,
    pub channel_id: ChannelId,
    pub user_msg_id: u64,
    pub generation: u64,
}

impl TurnKey {
    pub fn new(channel_id: ChannelId, user_msg_id: u64, generation: u64) -> Self {
        Self {
            episode: None,
            channel_id,
            user_msg_id,
            generation,
        }
    }

    pub fn with_episode_nonce(mut self, nonce: Option<&str>) -> Self {
        self.episode = Some(episode_fingerprint(nonce));
        self
    }

    pub fn matches_episode_nonce(self, nonce: Option<&str>) -> bool {
        self.episode
            .is_none_or(|expected| expected == episode_fingerprint(nonce))
    }
}

fn episode_fingerprint(nonce: Option<&str>) -> [u8; 32] {
    nonce
        .filter(|nonce| !nonce.is_empty())
        .map_or([0; 32], |nonce| *blake3::hash(nonce.as_bytes()).as_bytes())
}

#[cfg(unix)]
pub(in crate::services::chat) async fn settle_rowless(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    key: TurnKey,
    token: Arc<CancelToken>,
) -> (Option<Arc<CancelToken>>, Option<String>) {
    finalize::settle(shared, provider, key, token).await
}

#[cfg(all(test, unix))]
mod native_input_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
