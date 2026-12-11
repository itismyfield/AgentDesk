use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use poise::serenity_prelude::ChannelId;

#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_o::writer::{deliver::posts_in_flight, progress};
use crate::services::tui_o::{cutover, shadow::SourceId, shadow::capture::file_identity};
use crate::services::tui_turn_state::{TuiTurnState, latest_provider_record_unix_nanos};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

use super::SharedData;

fn o_kind(channel: u64) -> Option<RuntimeHandoffKind> {
    cutover::boot_ownership()
        .into_iter()
        .find_map(|(id, kind, candidate)| {
            (id == channel && candidate.is_some_and(|candidate| candidate.peek().owned()))
                .then_some(kind)
                .flatten()
        })
}

pub(super) fn o_owns(channel: u64) -> bool {
    o_kind(channel).is_some()
}

pub(super) struct Turn<'a> {
    pub message: u64,
    pub owner: Option<u64>,
    pub session: String,
    pub age_secs: u64,
    actor: &'a Arc<CancelToken>,
    started: DateTime<Utc>,
    nonce: Option<&'a str>,
    provider: &'a ProviderKind,
}

impl<'a> Turn<'a> {
    pub fn current(
        channel: ChannelId,
        provider: &'a ProviderKind,
        mailbox: &'a ChannelMailboxSnapshot,
    ) -> Option<Self> {
        let kind = match provider {
            ProviderKind::Claude => RuntimeHandoffKind::ClaudeTui,
            ProviderKind::Codex => RuntimeHandoffKind::CodexTui,
            _ => return None,
        };
        let actor = mailbox.cancel_token.as_ref()?;
        let started = mailbox.turn_started_at?;
        let age_secs = u64::try_from((Utc::now() - started).num_seconds()).ok()?;
        let session = actor.tmux_session_name()?;
        (o_kind(channel.get()) == Some(kind)).then_some(Self {
            message: mailbox.active_user_message_id?.get(),
            owner: mailbox.active_request_owner.map(|id| id.get()),
            session,
            age_secs,
            actor,
            started,
            nonce: mailbox.active_turn_nonce.as_deref(),
            provider,
        })
    }

    #[cfg(unix)]
    pub async fn hosted_live(&self, shared: &SharedData) -> Option<bool> {
        let herdr = self.actor.herdr_interrupt_state()?;
        let live = async {
            let start = herdr.turn_start.get()?;
            let pool = shared.pg_pool.as_ref()?;
            let HostedLookup::Found(found) =
                crate::services::claude::herdr_turn::load(pool, &herdr.owner).await
            else {
                return None;
            };
            let HostedRecord::Known(record) = found.record else {
                return None;
            };
            if record.owner != herdr.owner
                || record.execution_nonce != start.execution_nonce
                || record.state != HostedState::Bound
            {
                return None;
            }
            let target = crate::services::session_host::herdr_endpoints().target(&record)?;
            tokio::task::spawn_blocking(move || target.execution_alive())
                .await
                .ok()
        };
        Some(live.await.unwrap_or(false))
    }

    #[cfg(not(unix))]
    pub async fn hosted_live(&self, _: &SharedData) -> Option<bool> {
        self.actor.herdr_interrupt_state().map(|_| false)
    }

    pub fn still_current(&self, mailbox: &ChannelMailboxSnapshot) -> bool {
        mailbox.active_user_message_id.map(|id| id.get()) == Some(self.message)
            && mailbox.active_turn_nonce.as_deref() == self.nonce
            && mailbox.turn_started_at == Some(self.started)
            && mailbox.active_request_owner.map(|id| id.get()) == self.owner
            && mailbox
                .cancel_token
                .as_ref()
                .is_some_and(|actor| Arc::ptr_eq(actor, self.actor))
            && self.actor.tmux_session_name().as_deref() == Some(&self.session)
    }

    pub fn delivery(&self, shared: &SharedData, channel: ChannelId) -> Option<Delivery> {
        let position = progress::read_position(channel.get())?;
        let (source, _) = position.source.as_ref()?;
        let (since, offset) = self.source_floor(shared, channel, source)?;
        let path = &source.path;
        let before = std::fs::metadata(path).ok()?;
        if source.ino == 0
            || file_identity(&before) != (source.dev, source.ino)
            || before.len() <= offset
        {
            return None;
        }
        let state = match self.provider {
            ProviderKind::Claude => {
                crate::services::claude_tui::transcript_tail::observe_transcript_turn_state(path)
            }
            ProviderKind::Codex => {
                crate::services::codex_tui::rollout_tail::observe_rollout_turn_state(path)
            }
            _ => return None,
        };
        let progressed =
            DateTime::from_timestamp_nanos(latest_provider_record_unix_nanos(self.provider, path)?);
        let after = std::fs::metadata(path).ok()?;
        let current = progress::read_position(channel.get())?;
        let (current_source, captured) = current.source.as_ref()?;
        if progressed < since
            || before.len() != after.len()
            || before.modified().ok()? != after.modified().ok()?
            || file_identity(&after) != (source.dev, source.ino)
            || current.actor != position.actor
            || current_source != source
        {
            return None;
        }
        Some(Delivery {
            actor: current.actor,
            serial: current.progress.serial,
            debt: current
                .progress
                .debt
                .max(posts_in_flight(channel.get()).unwrap_or_default())
                .max(usize::from(*captured < after.len())),
            unsealed: current.progress.unsealed || state != TuiTurnState::Idle,
            idle_secs: u64::try_from((Utc::now() - progressed).num_seconds()).ok()?,
        })
    }

    fn source_floor(
        &self,
        shared: &SharedData,
        channel: ChannelId,
        source: &SourceId,
    ) -> Option<(DateTime<Utc>, u64)> {
        if let Some(herdr) = self.actor.herdr_interrupt_state() {
            let start = herdr.turn_start.get()?;
            return (herdr.owner.channel_id == channel.get().to_string()
                && herdr.owner.discord_token_hash == shared.token_hash
                && herdr.owner.provider == self.provider.as_str()
                && herdr.owner.logical_key == self.session
                && self.actor.turn_nonce() == self.nonce
                && !start.execution_nonce.is_empty()
                && start.source == source.path
                && start
                    .file
                    .is_none_or(|file| file == (source.dev, source.ino)))
            .then_some((
                self.started.max(start.submitted_at.unwrap_or(self.started)),
                start.offset,
            ));
        }
        let watcher = shared.tmux_watchers.channel_binding(&channel)?;
        (watcher.owner_channel_id == channel
            && watcher.tmux_session_name == self.session
            && watcher.output_path.as_deref().map(Path::new) == Some(source.path.as_path()))
        .then_some((self.started, 0))
    }
}

pub(super) struct Delivery {
    pub actor: u64,
    pub serial: u64,
    pub debt: usize,
    pub unsealed: bool,
    pub idle_secs: u64,
}
