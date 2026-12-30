use std::sync::atomic::Ordering;
use std::time::Instant;

use super::codex_stop_verdict::{command_deadline, user_command};
use super::{Arc, CancelToken, ChannelId, ProviderKind, SharedData, TmuxCleanupPolicy};
use super::{StopOutcome, StopTarget, stop_active_turn_on};
#[cfg(unix)]
use crate::services::agents::turn::AgentHostedStop;
use crate::services::chat::queue::settle_cancelled;
use crate::services::provider::{CancelSource, cancel_token_claude_interrupt::StopCancel};
use crate::services::turn_orchestrator::{
    CancelActiveTurnResult, ChannelMailboxHandle, fenced_execution,
};
#[cfg(windows)]
use std::convert::Infallible as AgentHostedStop;

const CANCEL_REASON: &str = "mailbox_cancel_active_turn";

#[derive(Debug)]
pub struct StopUnobserved {
    closed_receiver: bool,
    reason: &'static str,
}

impl StopUnobserved {
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

pub type ChannelJudgement = Result<Option<ChannelStop>, StopUnobserved>;

pub fn keeps_turn(judgement: &ChannelJudgement) -> bool {
    match judgement {
        Ok(stop) => stop.as_ref().is_some_and(ChannelStop::refused),
        Err(_) => true,
    }
}

pub struct ChannelStop {
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    token: Arc<CancelToken>,
    mailbox: ChannelMailboxHandle,
    target: StopTarget,
}

impl ChannelStop {
    pub async fn judge(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        approved: Option<Option<&str>>,
    ) -> ChannelJudgement {
        let fenced = fenced_execution();
        let changed = || {
            let mut error = unobserved(channel, "fenced execution is not active".to_string());
            error.reason = "execution_changed";
            error
        };
        let Some(handle) = shared.mailbox_peek(channel) else {
            return fenced.map_or(Ok(None), |_| Err(changed()));
        };
        let active = match fenced {
            None => handle.cancel_token().await,
            Some(expected) => match handle.try_snapshot().await {
                Ok(snapshot)
                    if snapshot.active_user_message_id == Some(expected)
                        && snapshot.cancel_token.is_some() =>
                {
                    Ok(snapshot.cancel_token)
                }
                _ => return Err(changed()),
            },
        };
        let token = match active {
            Ok(token) => token,
            Err(_) => {
                let mut error = unobserved(channel, "mailbox actor unreachable".to_string());
                error.closed_receiver = handle.is_closed();
                error.reason = "actor_unreachable";
                return Err(error);
            }
        };
        let Some(token) = token else {
            return Ok(None);
        };
        let stop = Self::judge_token(shared, provider, channel, handle, token, approved);
        Ok(Some(stop))
    }

    pub fn offline_if_closed(judged: ChannelJudgement) -> ChannelJudgement {
        match judged {
            Err(error) if error.closed_receiver => Ok(None),
            other => other,
        }
    }

    fn judge_token(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        mailbox: ChannelMailboxHandle,
        token: Arc<CancelToken>,
        approved: Option<Option<&str>>,
    ) -> Self {
        Self {
            shared: shared.clone(),
            provider: provider.clone(),
            channel,
            target: StopTarget::judge(token.tmux_session_name(), approved),
            token,
            mailbox,
        }
    }

    pub fn refused(&self) -> bool {
        matches!(self.target, StopTarget::Refused { .. })
    }

    pub fn session(&self) -> Option<&str> {
        match &self.target {
            StopTarget::Refused { name, .. } => Some(name),
            _ => None,
        }
    }

    pub fn token(&self) -> &Arc<CancelToken> {
        &self.token
    }

    pub fn intend_termination(&self, policy: TmuxCleanupPolicy) {
        if self.target.effective_policy(policy).should_cleanup_tmux() {
            let expected = self.target.expected_binding();
            self.token.intend_termination(Some(expected));
        }
    }

    pub async fn cancel(&self) -> CancelActiveTurnResult {
        let mailbox = self.shared.mailbox(self.channel);
        let expected = self.token.clone();
        let reason = CANCEL_REASON.to_string();
        mailbox
            .cancel_active_turn_if_current_with_reason(expected, reason)
            .await
    }

    pub async fn cancel_user(&self) -> StopCancel {
        if !self.same_actor() {
            return StopCancel::NotCurrent;
        }
        let mailbox = &self.mailbox;
        let reason = CancelSource::ExplicitStop.as_label().to_owned();
        let expected = self.token.clone();
        mailbox
            .cancel_active_turn_if_current_unless_hosted(expected, reason)
            .await
    }

    fn same_actor(&self) -> bool {
        self.shared
            .mailbox_peek(self.channel)
            .is_some_and(|handle| handle.same_actor(&self.mailbox))
    }

    fn turn_in_progress(&self) -> bool {
        self.same_actor()
            && !self.token.cancelled.load(Ordering::Acquire)
            && !self.token.is_completion_cleanup()
    }

    pub async fn stop(&self, policy: TmuxCleanupPolicy, reason: &str) -> StopOutcome {
        let (target, provider) = (&self.target, &self.provider);
        stop_active_turn_on(target, provider, &self.token, policy, reason).await
    }

    pub fn unstopped(&self) -> StopOutcome {
        StopOutcome {
            termination_recorded: false,
            settlement: self.target.settlement(false),
        }
    }
}

fn unobserved(channel: ChannelId, error: String) -> StopUnobserved {
    let channel_id = channel.get();
    tracing::warn!(channel_id, %error, "stop keeps a turn it could not judge");
    StopUnobserved {
        closed_receiver: false,
        reason: "stop_unobserved",
    }
}

pub enum CommandStop {
    NoActiveTurn,
    SubagentCardsClosed,
    ContinuationWithdrawn,
    StoppedBeforeStart,
    Observed(bool),
    HostRefused,
    ActiveTurnRefused,
    AlreadyStopping,
    Stop(ChannelStop),
    #[cfg(unix)]
    Hosted(super::codex_stop_delivery::HostedStop),
}

pub async fn begin_user_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &str,
) -> CommandStop {
    begin_local_stop(shared, provider, channel, reason).await.0
}

pub async fn begin_slash_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> (CommandStop, Option<Arc<CancelToken>>) {
    begin_local_stop(shared, provider, channel, "/stop").await
}

impl ChannelStop {
    #[cfg(unix)]
    pub async fn hosted_agent_stop(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        expected: &crate::services::agents::turn::AgentHostedStop,
    ) -> Option<CommandStop> {
        let until = command_deadline(provider);
        let nonce = expected.turn_nonce.as_deref()?;
        let mailbox = shared.mailbox_peek(channel);
        let token = match &mailbox {
            Some(mailbox) => mailbox.cancel_token().await.ok()?,
            None => None,
        };
        let (Some(mailbox), Some(token)) = (mailbox, token) else {
            return restarted_stop(shared, provider, channel, Some(expected), until).await;
        };
        let state = token.hosted_interrupt_state()?;
        if token.turn_nonce() != Some(nonce)
            || state.owner != expected.execution.owner
            || !state
                .turn_start
                .get()
                .is_some_and(|start| start.execution_nonce == expected.execution.execution_nonce)
        {
            return None;
        }
        let pool = shared.pg_pool.as_ref()?;
        if !expected.still_assigned(pool).await
            || !shared
                .mailbox_peek(channel)
                .is_some_and(|current| current.same_actor(&mailbox))
        {
            return None;
        }
        let stop = super::codex_stop_delivery::hosted_command_stop_on_row;
        let expected = Some(expected);
        let result = stop(shared, provider, channel, &token, "/stop", expected, until);
        Some(hosted_answer(result.await))
    }

    pub async fn hosted_user_stop(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        until: Option<Instant>,
    ) -> Option<CommandStop> {
        let forwarded = until.is_some();
        let until = until.filter(|_| *provider == ProviderKind::Codex);
        match command_target(shared, provider, channel, forwarded).await {
            Err(CommandStop::HostRefused) if !forwarded => None,
            Err(answer) => Some(answer),
            Ok(None) => restarted_stop(shared, provider, channel, None, until).await,
            #[cfg(unix)]
            Ok(Some(stop)) if stop.hosted() => {
                Some(deferred_stop(shared, provider, channel, &stop.token, "/stop", until).await)
            }
            Ok(Some(_)) => None,
        }
    }

    #[cfg(unix)]
    fn hosted(&self) -> bool {
        use crate::services::provider::cancel_token_claude_interrupt::hosted_stop_settlement_available;
        hosted_stop_settlement_available() && self.token.hosted_interrupt_state().is_some()
    }
}

async fn command_target(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    stop_waiting: bool,
) -> Result<Option<ChannelStop>, CommandStop> {
    let stop = if !stop_waiting || fenced_execution().is_some() {
        ChannelStop::judge(shared, provider, channel, None)
            .await
            .map_err(|_| CommandStop::HostRefused)?
    } else if let Some(mailbox) = shared.mailbox_peek(channel) {
        let (token, events) = mailbox.user_stop_target().await.map_err(|error| {
            tracing::warn!(%channel, %error, "user stop target unavailable");
            CommandStop::HostRefused
        })?;
        if !events.is_empty() {
            shared.http.claude_turns.remove(&channel);
            let mut error = None;
            let settle = settle_cancelled(shared, &mailbox, provider, channel, &events, &mut error);
            let missing = Box::pin(settle).await;
            if error.is_some() || !missing.is_empty() {
                tracing::warn!(%channel, ?error, missing = missing.len(), "stopped input settlement incomplete");
            }
            return Err(CommandStop::StoppedBeforeStart);
        }
        token.map(|token| ChannelStop::judge_token(shared, provider, channel, mailbox, token, None))
    } else {
        None
    };
    shared.http.claude_turns.remove(&channel);
    if stop
        .as_ref()
        .is_some_and(|stop| !stop.token.is_completion_cleanup())
    {
        return Ok(stop);
    }
    if let Some(pool) = shared.pg_pool.as_ref()
        && crate::db::chat_cards::withdraw_continuation(pool, channel.get())
            .await
            .inspect_err(|error| tracing::warn!(%channel, %error, "continuation not withdrawn"))
            .unwrap_or(false)
    {
        return Err(CommandStop::ContinuationWithdrawn);
    }
    Ok(stop)
}

async fn restarted_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    expected: Option<&AgentHostedStop>,
    until: Option<Instant>,
) -> Option<CommandStop> {
    #[cfg(unix)]
    let at = chrono::Utc::now();
    if expected.is_none() {
        match shared.cancel_restarted_agy(channel.get()).await {
            Ok(None) => {}
            Ok(Some(sent)) => return Some(CommandStop::Observed(sent)),
            Err(error) => {
                tracing::warn!(channel_id = channel.get(), %error, "agy recorded command stop held");
                return Some(CommandStop::HostRefused);
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = (provider, until);
        None
    }
    #[cfg(unix)]
    {
        use super::codex_stop_delivery::{HostedStop, RestartedStop, stop_restarted};
        use crate::services::session_host::host_decision::{HostDecision, host_decision};

        let pool = shared.pg_pool.as_ref();
        if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
            return None;
        }
        let token_hash = Some(shared.token_hash.as_str());
        match host_decision(pool, token_hash, Some(provider), channel.get()).await {
            HostDecision::Unconfigured => return None,
            HostDecision::Hold(reason) => {
                tracing::warn!(channel_id = channel.get(), %reason, "restarted stop host held");
                return Some(CommandStop::HostRefused);
            }
            HostDecision::Hosted { .. } => {}
        }
        let result = if crate::services::tui_o::turn_mode::transcript_turns(channel.get()) {
            stop_restarted(shared, provider, channel, expected, until).await
        } else {
            RestartedStop::Idle
        };
        let (reason, stop) = match result {
            RestartedStop::Idle => {
                use crate::services::chat::watch::activity::choice_window::admitted_execution;
                use adk_runtime::services::agent_protocol::choice::stop_pending;
                if expected.is_none()
                    && *provider == ProviderKind::Claude
                    && let Some(run) = admitted_execution(shared, provider, channel, None).await
                    && run.external().is_none()
                    && stop_pending(&run.execution_nonce, at, None)
                {
                    return Some(CommandStop::SubagentCardsClosed);
                }
                return Some(CommandStop::NoActiveTurn);
            }
            RestartedStop::Refused(reason) => (reason, CommandStop::HostRefused),
            RestartedStop::Stop(stop @ HostedStop::Refused(why)) => {
                (why.reason(), CommandStop::Hosted(stop))
            }
            RestartedStop::Stop(stop) => return Some(CommandStop::Hosted(stop)),
        };
        let channel_id = channel.get();
        let provider = provider.as_str();
        tracing::warn!(channel_id, provider, reason, "restarted stop refused");
        Some(stop)
    }
}

async fn begin_local_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: &str,
) -> (CommandStop, Option<Arc<CancelToken>>) {
    let until = command_deadline(provider).filter(|_| user_command(reason));
    let stop_waiting = matches!(reason, "!stop" | "/stop");
    let stop = match command_target(shared, provider, channel, stop_waiting).await {
        Err(answer) => return (answer, None),
        Ok(Some(stop)) if stop.token.is_completion_cleanup() => {
            return (CommandStop::NoActiveTurn, None);
        }
        Ok(Some(stop)) => stop,
        Ok(None) => {
            let answer = restarted_stop(shared, provider, channel, None, until).await;
            return (answer.unwrap_or(CommandStop::NoActiveTurn), None);
        }
    };
    #[cfg(unix)]
    if stop.hosted() {
        let cancelled = stop
            .token
            .cancelled
            .load(Ordering::Acquire)
            .then(|| stop.token.clone());
        let answer = deferred_stop(shared, provider, channel, &stop.token, reason, until).await;
        return (answer, cancelled);
    }
    let answer = if stop.refused() {
        if stop.turn_in_progress() {
            CommandStop::ActiveTurnRefused
        } else {
            CommandStop::HostRefused
        }
    } else {
        match stop.cancel_user().await {
            StopCancel::NotCurrent => CommandStop::NoActiveTurn,
            StopCancel::AlreadyStopping(_) => CommandStop::AlreadyStopping,
            StopCancel::Published(_) => CommandStop::Stop(stop),
            StopCancel::Hosted(token) => {
                deferred_stop(shared, provider, channel, &token, reason, until).await
            }
        }
    };
    (answer, None)
}

async fn deferred_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    reason: &str,
    until: Option<Instant>,
) -> CommandStop {
    #[cfg(unix)]
    {
        let stop = super::codex_stop_delivery::hosted_command_stop_on_row;
        hosted_answer(stop(shared, provider, channel, token, reason, None, until).await)
    }
    #[cfg(not(unix))]
    {
        let _ = (shared, provider, channel, token, reason, until);
        CommandStop::HostRefused
    }
}

#[cfg(unix)]
fn hosted_answer(stop: Option<super::codex_stop_delivery::HostedStop>) -> CommandStop {
    stop.map_or(CommandStop::NoActiveTurn, CommandStop::Hosted)
}
