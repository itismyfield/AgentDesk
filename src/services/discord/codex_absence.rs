//! Read-only inflight observations for absent Codex TUI launch checks.

pub mod replacement;
pub mod row;

use crate::services::provider::{CancelToken, ProviderKind, cancel_requested};
use crate::services::provider_hosting::{
    ProviderSessionDriver, resolve_provider_session_selection_with_channel,
};
use crate::services::tui_prompt_dedupe::codex_verified::provenance::TurnEpisodeRef;
use std::future::Future;
use std::sync::Arc;

pub struct InflightObs {
    channel: u64,
    tmux: String,
    kind: ObservationKind,
}

enum ObservationKind {
    NoPriorRow,
    ExactSelf {
        episode: TurnEpisodeRef,
        token: Arc<CancelToken>,
    },
}

fn local_tui(channel: u64, tmux: &str) -> bool {
    channel != 0
        && !tmux.trim().is_empty()
        && !crate::config::session_hosts::has_herdr_endpoint(channel)
        && {
            #[cfg(unix)]
            {
                crate::services::claude::is_tmux_available()
            }
            #[cfg(not(unix))]
            {
                false
            }
        }
        && resolve_provider_session_selection_with_channel(
            &ProviderKind::Codex,
            true,
            Some(channel),
        )
        .driver
            == ProviderSessionDriver::TuiHosting
}

pub fn readiness(channel: u64, tmux: &str) -> Option<InflightObs> {
    if !local_tui(channel, tmux)
        || (!crate::services::tui_o::cutover::owns_output(channel)
            && !matches!(row::load_read_only(channel), Ok(None)))
    {
        return None;
    }
    Some(InflightObs {
        channel,
        tmux: tmux.to_owned(),
        kind: ObservationKind::NoPriorRow,
    })
}

/// The async caller checks the mailbox once, before entering the blocking provider; `episode`
/// is the caller's unpolled mailbox observation and runs only for a local TUI.
pub async fn observe_turn(
    channel: u64,
    tmux: &str,
    token: &Arc<CancelToken>,
    episode: impl Future<Output = Result<TurnEpisodeRef, &'static str>>,
) -> Option<InflightObs> {
    if !local_tui(channel, tmux) {
        return None;
    }
    let episode = episode.await.ok()?;
    Some(InflightObs {
        channel,
        tmux: tmux.to_owned(),
        kind: ObservationKind::ExactSelf {
            episode,
            token: Arc::clone(token),
        },
    })
}

impl InflightObs {
    #[cfg(any(test, feature = "test-support"))]
    pub fn matches_token_for_test(&self, current: &Arc<CancelToken>) -> bool {
        self.matches_token(current)
    }

    pub(crate) fn matches_token(&self, current: &Arc<CancelToken>) -> bool {
        matches!(&self.kind, ObservationKind::ExactSelf { token, .. } if Arc::ptr_eq(token, current))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn recheck_for_test(&self, channel: u64, tmux: &str) -> bool {
        self.recheck(channel, tmux)
    }

    /// Late checks read only the row and token; they do not re-observe the mailbox actor.
    pub(crate) fn recheck(&self, channel: u64, tmux: &str) -> bool {
        if self.channel != channel || self.tmux != tmux || !local_tui(channel, tmux) {
            return false;
        }
        let owned = crate::services::tui_o::cutover::owns_output(channel);
        match &self.kind {
            ObservationKind::NoPriorRow => {
                owned || matches!(row::load_read_only(channel), Ok(None))
            }
            ObservationKind::ExactSelf { episode, token } => {
                !cancel_requested(Some(token.as_ref()))
                    && episode.channel_id == channel
                    && episode.user_message_id != 0
                    && episode.request_owner_id != 0
                    && !episode.turn_nonce.is_empty()
                    && token.turn_nonce() == Some(episode.turn_nonce.as_str())
                    && (owned
                        || row::load_read_only(channel)
                            .ok()
                            .flatten()
                            .is_some_and(|row| {
                                row.provider == "codex"
                                    && row.channel_id == channel
                                    && row.identity.tmux_session_name.as_deref() == Some(tmux)
                                    && row.identity.user_msg_id == episode.user_message_id
                                    && row.request_owner_user_id == episode.request_owner_id
                                    && row.turn_nonce.as_deref()
                                        == Some(episode.turn_nonce.as_str())
                            }))
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_setup;
