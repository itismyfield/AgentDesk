use std::sync::LazyLock;
use std::sync::atomic::Ordering;

use poise::serenity_prelude::ChannelId;

use super::RelayFrontierToken;
use super::retry_delay::{
    REDRIVE_BACKOFF_SECS, REDRIVE_CAPPED_REARM_SECS, REDRIVE_MAX_NO_PROGRESS_ATTEMPTS,
    relay_recovery_retry_delay_secs,
};
use crate::services::discord::SharedData;
use crate::services::discord::inflight::InflightTurnIdentity;
use crate::services::provider::ProviderKind;

use state::{RedriveAttemptState, RedriveEpisode};

type RedriveKey = (String, String, u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RedriveAttemptDecision {
    pub attempt: Option<u8>,
    pub emit_capped_alarm: bool,
}

pub struct RedriveObservation<'a> {
    pub frontier: u64,
    pub identity: Option<&'a InflightTurnIdentity>,
    pub reconnect_count: u64,
}

static REDRIVE_ATTEMPTS: LazyLock<dashmap::DashMap<RedriveKey, RedriveAttemptState>> =
    LazyLock::new(dashmap::DashMap::new);
static REDRIVE_PLACEHOLDER_SHIELDS: LazyLock<dashmap::DashMap<RedriveKey, (RedriveEpisode, i64)>> =
    LazyLock::new(dashmap::DashMap::new);

impl SharedData {
    fn redrive_key(&self, provider: &ProviderKind, channel_id: ChannelId) -> RedriveKey {
        (
            self.token_hash.clone(),
            provider.as_str().to_string(),
            channel_id.get(),
        )
    }

    fn redrive_episode(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
        observation: RedriveObservation<'_>,
    ) -> RedriveEpisode {
        let turn_nonce =
            crate::services::discord::inflight::load_inflight_state(provider, channel_id.get())
                .filter(|state| {
                    observation
                        .identity
                        .is_some_and(|identity| identity.matches_state(state))
                })
                .and_then(|state| state.turn_nonce.filter(|nonce| !nonce.is_empty()));
        RedriveEpisode {
            frontier: observation.frontier,
            reset_incarnation: self.relay_frontier_token(channel_id).reset_incarnation,
            identity: observation.identity.cloned(),
            turn_nonce,
            reconnect_count: observation.reconnect_count,
        }
    }

    pub fn redrive_attempt_decision(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
        observation: RedriveObservation<'_>,
        now_unix: i64,
    ) -> RedriveAttemptDecision {
        let key = self.redrive_key(provider, channel_id);
        let episode = self.redrive_episode(provider, channel_id, observation);
        let mut state = REDRIVE_ATTEMPTS
            .entry(key)
            .or_insert_with(|| RedriveAttemptState::new(episode.clone(), now_unix));
        if episode.resets(&state.episode) {
            *state = RedriveAttemptState::new(episode, now_unix);
        }
        if state.attempts >= REDRIVE_MAX_NO_PROGRESS_ATTEMPTS {
            debug_assert_eq!(state.attempts, REDRIVE_MAX_NO_PROGRESS_ATTEMPTS);
            debug_assert_eq!(REDRIVE_BACKOFF_SECS[REDRIVE_BACKOFF_SECS.len() - 1], 960);
            let emit_capped_alarm = !state.capped_alarm_emitted;
            state.capped_alarm_emitted = true;
            if now_unix.saturating_sub(state.last_attempt_unix).max(0) < REDRIVE_CAPPED_REARM_SECS {
                return RedriveAttemptDecision {
                    attempt: None,
                    emit_capped_alarm,
                };
            }
            state.attempts = 0;
            state.capped_alarm_emitted = false;
        }
        if state.attempts > 0 {
            let delay = relay_recovery_retry_delay_secs(u32::from(state.attempts));
            if now_unix.saturating_sub(state.last_attempt_unix).max(0) < delay {
                return RedriveAttemptDecision {
                    attempt: None,
                    emit_capped_alarm: false,
                };
            }
        }
        RedriveAttemptDecision {
            attempt: Some(state.attempts + 1),
            emit_capped_alarm: false,
        }
    }

    pub fn commit_redrive_success(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
        shield_channel_id: ChannelId,
        now_unix: i64,
    ) -> RedriveAttemptDecision {
        let now_millis = chrono::Utc::now().timestamp_millis();
        let key = self.redrive_key(provider, channel_id);
        let mut state = REDRIVE_ATTEMPTS
            .get_mut(&key)
            .expect("redrive success must follow an admitted attempt");
        let decision = state.advance(now_unix);
        let first_attempt_of_episode = state.attempts == 1;
        let shield_started_at_millis = *state.shield_started_at_millis.get_or_insert(now_millis);
        let episode = if shield_channel_id == channel_id {
            state.episode.clone()
        } else {
            let owner_inflight = crate::services::discord::inflight::load_inflight_state(
                provider,
                shield_channel_id.get(),
            );
            let shield_token = self.relay_frontier_token(shield_channel_id);
            RedriveEpisode {
                frontier: shield_token.committed_offset,
                reset_incarnation: shield_token.reset_incarnation,
                identity: owner_inflight
                    .as_ref()
                    .map(InflightTurnIdentity::from_state),
                turn_nonce: owner_inflight
                    .and_then(|post| post.turn_nonce.filter(|nonce| !nonce.is_empty())),
                reconnect_count: self
                    .tmux_relay_coord(shield_channel_id)
                    .reconnect_count
                    .load(Ordering::Acquire),
            }
        };
        drop(state);

        let mut shield = REDRIVE_PLACEHOLDER_SHIELDS
            .entry(self.redrive_key(provider, shield_channel_id))
            .or_insert_with(|| (episode.clone(), shield_started_at_millis));
        if first_attempt_of_episode {
            shield.0 = episode;
        } else if shield_channel_id == channel_id {
            shield.0 = episode;
        }
        shield.1 = shield_started_at_millis;
        decision
    }

    /// A refusal counts toward the attempt cap without creating a placeholder shield.
    pub fn commit_redrive_refusal(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
        now_unix: i64,
    ) -> RedriveAttemptDecision {
        REDRIVE_ATTEMPTS
            .get_mut(&self.redrive_key(provider, channel_id))
            .expect("redrive refusal must follow an admitted attempt")
            .advance(now_unix)
    }

    pub fn redrive_placeholder_shield_context(
        &self,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<(i64, RelayFrontierToken, Option<InflightTurnIdentity>)> {
        REDRIVE_PLACEHOLDER_SHIELDS
            .get(&self.redrive_key(provider, channel_id))
            .filter(|shield| {
                self.relay_frontier_token(channel_id).reset_incarnation
                    == shield.0.reset_incarnation
            })
            .map(|shield| {
                (
                    shield.1,
                    RelayFrontierToken {
                        reset_incarnation: shield.0.reset_incarnation,
                        committed_offset: shield.0.frontier,
                    },
                    shield.0.identity.clone(),
                )
            })
    }
}

mod state {
    use super::{InflightTurnIdentity, REDRIVE_MAX_NO_PROGRESS_ATTEMPTS, RedriveAttemptDecision};

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct RedriveEpisode {
        pub frontier: u64,
        pub reset_incarnation: u64,
        pub identity: Option<InflightTurnIdentity>,
        pub turn_nonce: Option<String>,
        pub reconnect_count: u64,
    }

    impl RedriveEpisode {
        pub(super) fn resets(&self, previous: &Self) -> bool {
            self.reset_incarnation != previous.reset_incarnation
                || self.frontier > previous.frontier
                || (self.identity.is_some() && self.identity != previous.identity)
                || (self.turn_nonce.is_some() && self.turn_nonce != previous.turn_nonce)
                || self.reconnect_count != previous.reconnect_count
        }
    }

    #[derive(Clone, Debug)]
    pub struct RedriveAttemptState {
        pub episode: RedriveEpisode,
        pub attempts: u8,
        pub last_attempt_unix: i64,
        pub capped_alarm_emitted: bool,
        pub shield_started_at_millis: Option<i64>,
    }

    impl RedriveAttemptState {
        pub(super) fn new(episode: RedriveEpisode, now_unix: i64) -> Self {
            Self {
                episode,
                attempts: 0,
                last_attempt_unix: now_unix,
                capped_alarm_emitted: false,
                shield_started_at_millis: None,
            }
        }

        /// One attempt ran, nudge or refusal alike: backoff restarts, the cap counts it.
        pub(super) fn advance(&mut self, now_unix: i64) -> RedriveAttemptDecision {
            self.attempts += 1;
            self.last_attempt_unix = now_unix;
            let emit_capped_alarm =
                self.attempts == REDRIVE_MAX_NO_PROGRESS_ATTEMPTS && !self.capped_alarm_emitted;
            self.capped_alarm_emitted |= emit_capped_alarm;
            RedriveAttemptDecision {
                attempt: Some(self.attempts),
                emit_capped_alarm,
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::{
        ChannelId, ProviderKind, REDRIVE_ATTEMPTS, REDRIVE_PLACEHOLDER_SHIELDS, SharedData,
    };

    pub use super::state::{RedriveAttemptState, RedriveEpisode};

    pub fn clear(shared: &SharedData, provider: &ProviderKind, channel_id: ChannelId) {
        let key = shared.redrive_key(provider, channel_id);
        REDRIVE_ATTEMPTS.remove(&key);
        REDRIVE_PLACEHOLDER_SHIELDS.remove(&key);
    }

    pub fn attempt(
        shared: &SharedData,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<RedriveAttemptState> {
        REDRIVE_ATTEMPTS
            .get(&shared.redrive_key(provider, channel_id))
            .map(|state| state.clone())
    }

    pub fn shield(
        shared: &SharedData,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> Option<(RedriveEpisode, i64)> {
        REDRIVE_PLACEHOLDER_SHIELDS
            .get(&shared.redrive_key(provider, channel_id))
            .map(|shield| shield.clone())
    }

    pub fn seed_shield(
        shared: &SharedData,
        provider: &ProviderKind,
        channel_id: ChannelId,
        episode: RedriveEpisode,
        started_at_millis: i64,
    ) {
        REDRIVE_PLACEHOLDER_SHIELDS.insert(
            shared.redrive_key(provider, channel_id),
            (episode, started_at_millis),
        );
    }

    pub fn set_shield_start(
        shared: &SharedData,
        provider: &ProviderKind,
        channel_id: ChannelId,
        started_at_millis: i64,
    ) -> Option<()> {
        let mut shield =
            REDRIVE_PLACEHOLDER_SHIELDS.get_mut(&shared.redrive_key(provider, channel_id))?;
        shield.1 = started_at_millis;
        Some(())
    }

    pub fn remove_shield(shared: &SharedData, provider: &ProviderKind, channel_id: ChannelId) {
        REDRIVE_PLACEHOLDER_SHIELDS.remove(&shared.redrive_key(provider, channel_id));
    }
}
