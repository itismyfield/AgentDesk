//! Read-only episode evidence uses the existing mailbox incarnation and never repairs its row.

use super::load_inflight_state_read_only_result;
use crate::services::provider::{CancelToken, ProviderKind, cancel_requested};
use crate::services::tui_prompt_dedupe::codex_verified::provenance::TurnEpisodeRef;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

pub struct CodexEpisodeOwnerSnapshot {
    mailbox: ChannelMailboxHandle,
    token: Arc<CancelToken>,
    episode: TurnEpisodeRef,
    tmux: String,
}

pub async fn codex_episode_snapshot(
    channel: u64,
    tmux: &str,
    token: &Arc<CancelToken>,
) -> Result<CodexEpisodeOwnerSnapshot, &'static str> {
    if channel == 0 || tmux.is_empty() {
        return Err("episode_identity_missing");
    }
    let mailbox = ChannelMailboxRegistry::global_handle(ChannelId::new(channel))
        .ok_or("episode_mailbox_missing")?;
    let mut snapshot = CodexEpisodeOwnerSnapshot {
        mailbox,
        token: Arc::clone(token),
        episode: TurnEpisodeRef {
            channel_id: channel,
            user_message_id: 0,
            request_owner_id: 0,
            turn_nonce: String::new(),
            native_turn_id: String::new(),
        },
        tmux: tmux.to_owned(),
    };
    snapshot.episode = snapshot.observe().await?;
    Ok(snapshot)
}

impl CodexEpisodeOwnerSnapshot {
    pub fn episode(&self) -> &TurnEpisodeRef {
        &self.episode
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn token(&self) -> &Arc<CancelToken> {
        &self.token
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn recheck(&self) -> Result<(), &'static str> {
        (self.observe().await? == self.episode)
            .then_some(())
            .ok_or("episode_row_changed")
    }

    async fn observe(&self) -> Result<TurnEpisodeRef, &'static str> {
        let channel = self.episode.channel_id;
        let current = ChannelMailboxRegistry::global_handle(ChannelId::new(channel))
            .ok_or("episode_mailbox_missing")?;
        if !current.same_actor(&self.mailbox) {
            return Err("episode_mailbox_changed");
        }
        let active = self
            .mailbox
            .try_snapshot()
            .await
            .map_err(|_| "episode_mailbox_unreachable")?;
        let row = load_inflight_state_read_only_result(&ProviderKind::Codex, channel)
            .map_err(|_| "episode_row_unreadable")?
            .ok_or("episode_row_missing")?;
        let nonce = self.token.turn_nonce().ok_or("episode_nonce_missing")?;
        if cancel_requested(Some(self.token.as_ref()))
            || !active
                .cancel_token
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &self.token))
            || row.provider != "codex"
            || row.channel_id != channel
            || row.tmux_session_name.as_deref() != Some(&self.tmux)
            || row.user_msg_id == 0
            || row.request_owner_user_id == 0
            || row.turn_nonce.as_deref() != Some(nonce)
            || active.active_turn_nonce.as_deref() != Some(nonce)
            || active.active_request_owner.map(|id| id.get()) != Some(row.request_owner_user_id)
            || active.active_user_message_id.map(|id| id.get()) != Some(row.user_msg_id)
        {
            return Err("episode_owner_mismatch");
        }
        Ok(TurnEpisodeRef {
            channel_id: channel,
            user_message_id: row.user_msg_id,
            request_owner_id: row.request_owner_user_id,
            turn_nonce: nonce.to_owned(),
            native_turn_id: String::new(),
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn save_actual_episode_for_tests(
    channel: u64,
    tmux: &str,
    message: u64,
    token: &Arc<CancelToken>,
) -> std::path::PathBuf {
    crate::config::test_env_lock::assert_shared_test_env_lock_held();
    let mut row = super::InflightTurnState::new(
        ProviderKind::Codex,
        channel,
        None,
        8,
        message,
        message + 1,
        "actual warm prompt".into(),
        None,
        Some(tmux.into()),
        None,
        None,
        0,
    );
    row.turn_nonce = token.turn_nonce().map(str::to_owned);
    let root = super::inflight_runtime_root().unwrap();
    super::save_inflight_state_in_root(&root, &row).unwrap();
    super::inflight_state_path(&root, &ProviderKind::Codex, channel)
}
