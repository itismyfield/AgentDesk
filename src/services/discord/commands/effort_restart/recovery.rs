//! The steps a restart left unfinished, carried on by a restarted server or the owner's next wake.
use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::intent::{Intent, record, stored};
use super::{notice, witness};
use crate::services::discord::SharedData;
use crate::services::discord::queue_io::input_owner::ingress::Intake;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::effort_intent::{PROMPT, Request};

/// Carries the channel's unfinished restart on: cancelled when its old TUI still runs, else its end
/// is recorded and its continuation admitted under the stored ticket, so a repeat adds nothing.
pub(in crate::services::discord) async fn resume_owed(
    shared: &Arc<SharedData>,
    channel: ChannelId,
) {
    // A cancel opens the queue front; the drive is woken once the transition guard is released.
    if resolve(shared, channel).await {
        crate::services::discord::router::message_handler::owner_wake(shared, channel);
    }
}

/// One pass over the owed steps; `true` when it opened the queue front, by settling an unconfirmed
/// commit or by cancelling the intent.
async fn resolve(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    let (intent, released) = owed(shared, channel).await;
    if intent.is_none() {
        return released;
    }
    resolve_held(shared, channel).await || released
}

/// The owed steps proper, re-read once the transition guard is held; `true` when it cancelled.
async fn resolve_held(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    let Ok(_transition) = shared.session_transition_locks.acquire(channel).await else {
        return false;
    };
    let (intent, released) = owed(shared, channel).await;
    let Some(intent) = intent else {
        return released;
    };
    let provider = &shared.provider;
    if !intent.ready {
        // Without the process it was to end, nothing tells whether that end happened.
        let Some(cut) = &intent.cut else {
            return false;
        };
        let Some(nonce) = &cut.herdr else {
            return false;
        };
        let gate = crate::services::discord::queue_io::input_owner::restart_gate::inflight;
        if gate(provider.as_str(), &shared.token_hash, channel.get()) {
            return false;
        }
        match super::herdr::ended(shared, provider, channel, nonce).await {
            None => return false,
            Some(false) => return cancel(shared, channel, &intent.operation).await,
            Some(true) => {}
        }
        super::super::control::consume_reflected(shared, provider, channel).await;
    }
    let step = advance(shared, provider, channel, &intent.operation).await;
    if let Step::Unproven(error) | Step::Refused(error) = step {
        tracing::warn!(channel_id = channel.get(), %error, "owed effort continuation not admitted");
    }
    false
}

/// Starts [`resume_owed`] off the caller's task; the owner drive calls this each time it runs out
/// of fronts.
pub(in crate::services::discord) fn kick(shared: &Arc<SharedData>, channel: ChannelId) {
    let shared = shared.clone();
    tokio::spawn(async move { resume_owed(&shared, channel).await });
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum Restart {
    Restarted { continues: bool, told: bool },
    Admitting { told: bool },
    Kept(String),
    Unfinished(String),
}

pub(super) enum Step {
    Admitted { told: bool },
    Admitting { told: bool },
    Unproven(String),
    Cancelled,
    Refused(String),
}

pub(super) async fn owed(shared: &Arc<SharedData>, channel: ChannelId) -> (Option<Intent>, bool) {
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return (None, false);
    };
    let read = mailbox.v2_request(|slot| match slot.as_mut() {
        Some(owner) => owner.effort_owed_settled(),
        None => Ok((None, false)),
    });
    read.await.unwrap_or((None, false))
}

pub(super) async fn cancel(shared: &Arc<SharedData>, channel: ChannelId, operation: &str) -> bool {
    match super::intent::cancel(shared, channel, operation.to_owned()).await {
        Ok(cancelled) => cancelled,
        Err(error) => {
            tracing::warn!(channel_id = channel.get(), %error, "effort intent not cancelled");
            false
        }
    }
}

pub(super) async fn advance(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    operation: &str,
) -> Step {
    let Some(intent) = stored(shared, channel).await else {
        return Step::Refused("자동 이어하기 기록이 없습니다".into());
    };
    if intent.operation != operation {
        return Step::Refused("다른 재기동이 자동 이어하기를 맡았습니다".into());
    }
    if intent.cancelled {
        return Step::Cancelled;
    }
    let Some(episode) = intent.interrupted_episode.clone() else {
        return Step::Refused("중단한 턴이 없습니다".into());
    };
    if !intent.ready {
        if let Some(cut) = &intent.cut {
            let at = (channel.get(), cut.tmux.clone(), intent.operation.clone());
            if let Err(error) = end_record(provider, at).await {
                tracing::warn!(channel_id = channel.get(), %error, "effort restart end unproven");
                return Step::Unproven(error);
            }
        }
        let request = Request {
            ready: true,
            cut: None,
            ..request_of(&intent)
        };
        match record(shared, channel, request).await {
            Ok(ready) if ready.cancelled => return Step::Cancelled,
            Ok(_) => {}
            Err(reason) if reason.contains("cancelled") => return Step::Cancelled,
            Err(reason) => return Step::Refused(reason),
        }
    }
    let told = match shared.pg_pool.as_ref() {
        Some(pool) => {
            let staged = notice::interrupted(pool, provider.as_str(), channel.get(), &episode);
            staged.await.is_ok()
        }
        None => false,
    };
    match admit(shared, provider, channel, &intent).await {
        Admission::Accepted => Step::Admitted { told },
        Admission::Pending => Step::Admitting { told },
        Admission::Rejected(reason) if reason.contains("cancelled") => Step::Cancelled,
        Admission::Rejected(reason) => Step::Refused(reason),
    }
}

fn request_of(intent: &Intent) -> Request {
    Request {
        operation: intent.operation.clone(),
        native_session: intent.native_session.clone(),
        interrupted_episode: intent.interrupted_episode.clone(),
        desired_revision: intent.desired_revision,
        ready: intent.ready,
        cut: intent.cut.clone(),
    }
}

async fn end_record(
    provider: &ProviderKind,
    (channel, tmux, operation): (u64, String, String),
) -> Result<bool, String> {
    let Some(bound) = witness::bound(provider, channel, &tmux)? else {
        return Ok(false);
    };
    let root = crate::config::runtime_root().ok_or("no runtime root")?;
    let read = move || witness::record(&root, bound, &operation);
    tokio::task::spawn_blocking(read)
        .await
        .map_err(|error| error.to_string())?
}

enum Admission {
    Accepted,
    Pending,
    Rejected(String),
}

async fn admit(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    intent: &Intent,
) -> Admission {
    if matches!(provider, ProviderKind::Claude) {
        crate::services::claude_tui::session::expect_owner_first_submit(&intent.native_session);
    }
    let start = crate::services::discord::router::message_handler::owner_admit_start;
    let turn = format!("effort:{}:{}", channel.get(), intent.operation);
    for wait_ms in [200, 800, 0] {
        match start(shared, channel, (&turn, PROMPT), intent.context()).await {
            Some(Intake::Accepted) => return Admission::Accepted,
            Some(Intake::Pending(_)) if wait_ms > 0 => {
                tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;
            }
            Some(Intake::Pending(_)) => return Admission::Pending,
            Some(Intake::Rejected(reason)) => return Admission::Rejected(reason),
            None => return Admission::Rejected("owner does not take this start".into()),
        }
    }
    Admission::Pending
}
