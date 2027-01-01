use std::sync::atomic::Ordering;
use std::time::Instant;

use super::codex_stop_verdict::{command_deadline, user_command};
use super::{Arc, CancelToken, ChannelId, ProviderKind, SharedData, TmuxCleanupPolicy};
use super::{StopOutcome, StopTarget, stop_active_turn_on};
use crate::domain::ids::MessageId;
#[cfg(unix)]
use crate::services::agents::turn::AgentHostedStop;
use crate::services::chat::queue::record_cancelled;
use crate::services::provider::{CancelSource, cancel_token_claude_interrupt::StopCancel};
use crate::services::turn_orchestrator::{
    CancelActiveTurnResult, ChannelMailboxHandle, ChannelMailboxSnapshot, fenced_execution,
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
        let Some((handle, view)) = Self::observe(shared.mailbox_peek(channel), channel).await?
        else {
            return Ok(None);
        };
        Ok(view
            .cancel_token
            .map(|token| Self::judge_token(shared, provider, channel, handle, token, approved)))
    }

    async fn observe(
        handle: Option<ChannelMailboxHandle>,
        channel: ChannelId,
    ) -> Result<Option<(ChannelMailboxHandle, ChannelMailboxSnapshot)>, StopUnobserved> {
        let fenced = fenced_execution();
        let changed = || unobserved(channel, "execution_changed", false);
        let Some(handle) = handle else {
            return fenced.map_or(Ok(None), |_| Err(changed()));
        };
        let view = match handle.try_snapshot().await {
            Ok(view) => view,
            Err(_) if fenced.is_some() => return Err(changed()),
            Err(_) => return Err(unobserved(channel, "actor_unreachable", handle.is_closed())),
        };
        if fenced.is_some()
            && (view.active_user_message_id != fenced || view.cancel_token.is_none())
        {
            return Err(changed());
        }
        Ok(Some((handle, view)))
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

fn unobserved(channel: ChannelId, reason: &'static str, closed_receiver: bool) -> StopUnobserved {
    let channel_id = channel.get();
    tracing::warn!(channel_id, reason, "stop keeps a turn it could not judge");
    StopUnobserved {
        closed_receiver,
        reason,
    }
}

pub enum CommandStop {
    NoActiveTurn,
    SubagentCardsClosed,
    ContinuationWithdrawn,
    StoppedBeforeStart(Vec<crate::services::turn_orchestrator::QueueExitEvent>),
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
    actor: u64,
) -> CommandStop {
    begin_local_stop(shared, provider, channel, reason, actor)
        .await
        .0
}

pub async fn begin_slash_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    actor: u64,
) -> (CommandStop, Option<Arc<CancelToken>>) {
    begin_local_stop(shared, provider, channel, "/stop", actor).await
}

impl ChannelStop {
    #[cfg(unix)]
    pub async fn hosted_agent_stop(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        expected: &AgentHostedStop,
    ) -> Option<CommandStop> {
        let until = command_deadline(provider);
        let nonce = expected.turn_nonce.as_deref()?;
        let Some(stop) = Self::judge(shared, provider, channel, None).await.ok()? else {
            return restarted_stop(shared, provider, channel, Some(expected), until).await;
        };
        let token = &stop.token;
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
        if !expected.still_assigned(pool).await || !stop.same_actor() {
            return None;
        }
        Some(stop.deferred_stop("/stop", Some(expected), until).await)
    }

    pub async fn hosted_user_stop(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        until: Option<Instant>,
    ) -> Option<CommandStop> {
        let command = until.map(|_| "/stop");
        let until = until.filter(|_| *provider == ProviderKind::Codex);
        match command_target(shared, provider, channel, command, until).await {
            Err(answer) => answer,
            Ok((stop, owns_front, _)) if owns_front || stop.hosted() => {
                Some(stop_current(stop, "/stop", until).await.0)
            }
            Ok(_) => None,
        }
    }

    fn hosted(&self) -> bool {
        use crate::services::provider::cancel_token_claude_interrupt::hosted_stop_settlement_available;
        hosted_stop_settlement_available() && self.token.hosted_interrupt_state().is_some()
    }

    async fn deferred_stop(
        &self,
        reason: &str,
        expected: Option<&AgentHostedStop>,
        until: Option<Instant>,
    ) -> CommandStop {
        #[cfg(unix)]
        {
            let stop = super::codex_stop_delivery::hosted_command_stop_on_row;
            let (shared, provider) = (&self.shared, &self.provider);
            let (channel, token) = (self.channel, &self.token);
            stop(shared, provider, channel, token, reason, expected, until)
                .await
                .map_or(CommandStop::NoActiveTurn, CommandStop::Hosted)
        }
        #[cfg(not(unix))]
        {
            let _ = (reason, expected, until);
            CommandStop::HostRefused
        }
    }
}

#[cfg(unix)]
async fn holds_no_turn(mailbox: Option<ChannelMailboxHandle>) -> bool {
    let Some(mailbox) = mailbox else {
        return true;
    };
    let view = mailbox.try_snapshot().await;
    view.is_ok_and(|view| view.active_user_message_id.is_none() && view.cancel_token.is_none())
}

async fn command_target(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    command: Option<&str>,
    until: Option<Instant>,
) -> Result<(ChannelStop, bool, Option<MessageId>), Option<CommandStop>> {
    #[cfg(unix)]
    let restarted = if let Some(fenced) = fenced_execution()
        && holds_no_turn(shared.mailbox_peek(channel)).await
    {
        use crate::services::chat::finish::live_turn::{RunningTurn, running};
        let turns = running(shared, channel.get()).await;
        turns.last().and_then(RunningTurn::message) == Some(fenced)
    } else {
        false
    };
    #[cfg(not(unix))]
    let restarted = false;
    let observe = async || {
        if restarted {
            return Ok(None);
        }
        ChannelStop::observe(shared.mailbox_peek(channel), channel).await
    };
    let unobserved = |_| command.map(|_| CommandStop::HostRefused);
    let mut view = observe().await.map_err(unobserved)?;
    let (mut withdrawn, admitted) = match &shared.pg_pool {
        Some(pool) => {
            if let Err(error) =
                crate::db::chat_cards::advance_answer(pool, channel.get(), chrono::Utc::now()).await
            {
                tracing::warn!(%error, %channel,"answer buttons not withdrawn");
            }
            let _handoff =
                crate::services::chat::session_transition::continuation_handoff(channel).await;
            shared.http.claude_turns.remove(&channel);
            if view
                .as_ref()
                .is_none_or(|(_, v)| v.cancel_token.is_none() && v.v2_front.is_none())
            {
                view = observe().await.map_err(unobserved)?;
            }
            crate::db::chat_cards::withdraw_continuation(pool, channel.get())
                .await
                .inspect_err(|error| tracing::warn!(%channel, %error, "continuation not withdrawn"))
                .unwrap_or_default()
        }
        None => {
            shared.http.claude_turns.remove(&channel);
            (false, Vec::new())
        }
    };
    let active =
        |mailbox, token| ChannelStop::judge_token(shared, provider, channel, mailbox, token, None);
    let mut waiting = None;
    let mut cleanup = None;
    if let Some((mailbox, view)) = view {
        if !admitted.is_empty() && matches!(command, Some("!stop" | "/stop")) {
            let target = view
                .active_user_message_id
                .map(MessageId::get)
                .or_else(|| view.v2_front.as_ref().map(|front| front.source.0));
            let queued = mailbox
                .v2_request(move |slot| {
                    let Some(owner) = slot.as_ref() else {
                        return Ok(Vec::new());
                    };
                    Ok(admitted
                        .into_iter()
                        .filter(|origin| {
                            owner
                                .message_of(origin, 0)
                                .is_some_and(|id| Some(id) != target)
                        })
                        .collect::<Vec<_>>())
                })
                .await;
            for origin in queued.unwrap_or_default() {
                use crate::services::turn_orchestrator::QueuedCancelTarget;
                let (result, _) = crate::services::chat::queue::cancel_queued_with_audit(
                    shared,
                    provider,
                    channel,
                    QueuedCancelTarget::Origin(origin),
                )
                .await;
                withdrawn |= result.removed.is_some();
            }
        }
        if let Some(token) = view.cancel_token {
            if !token.is_completion_cleanup() {
                let owns_front = view.v2_front.is_some_and(|front| {
                    view.active_user_message_id.map(MessageId::get) == Some(front.source.0)
                });
                return Ok((
                    active(mailbox, token),
                    owns_front,
                    view.active_user_message_id,
                ));
            }
            cleanup = Some(active(mailbox, token));
        } else if matches!(command, Some("!stop" | "/stop")) {
            waiting = view.v2_front.map(|front| (mailbox, front.source));
        }
    }
    if withdrawn && waiting.is_none() {
        return Err(Some(CommandStop::ContinuationWithdrawn));
    }
    if let Some(stop) = cleanup {
        return Ok((stop, false, None));
    }
    let answer = restarted_stop(shared, provider, channel, None, until).await;
    if let Some((mailbox, source)) = waiting {
        let (token, events) = match answer {
            None | Some(CommandStop::NoActiveTurn) => {
                mailbox.user_stop_target(source).await.map_err(|error| {
                    tracing::warn!(%channel, %error, "user stop target unavailable");
                    Some(CommandStop::HostRefused)
                })?
            }
            Some(CommandStop::HostRefused) => {
                if let Ok(now) = mailbox.try_snapshot().await
                    && now.active_user_message_id.map(MessageId::get) == Some(source.0)
                    && let Some(token) = now.cancel_token
                {
                    return Ok((active(mailbox, token), true, Some(MessageId::new(source.0))));
                }
                return Err(answer);
            }
            _ => return Err(answer),
        };
        if let Some(token) = token {
            return Ok((active(mailbox, token), true, Some(MessageId::new(source.0))));
        }
        if !events.is_empty() {
            let mut error = None;
            let settle = record_cancelled(
                shared.pg_pool.as_ref(),
                &mailbox,
                provider,
                channel,
                &events,
                &mut error,
            );
            let missing = Box::pin(settle).await;
            if error.is_some() || !missing.is_empty() {
                tracing::warn!(%channel, ?error, missing = missing.len(), "stopped input settlement incomplete");
            }
            return Err(Some(CommandStop::StoppedBeforeStart(events)));
        }
    }
    Err(withdrawn
        .then_some(CommandStop::ContinuationWithdrawn)
        .or(answer))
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
    actor: u64,
) -> (CommandStop, Option<Arc<CancelToken>>) {
    let until = command_deadline(provider).filter(|_| user_command(reason));
    let origins = shared.pg_pool.as_ref().map(|_| {
        crate::services::chat::status::waiting_inputs::input_origins(
            provider.as_str(),
            channel.get(),
        )
    });
    let (result, message) =
        match command_target(shared, provider, channel, Some(reason), until).await {
            Err(answer) => {
                let message = match &answer {
                    Some(CommandStop::StoppedBeforeStart(events)) => {
                        events.first().map(|e| e.intervention.message_id)
                    }
                    _ => origins
                        .as_ref()
                        .and_then(|items| items.as_ref().ok()?.running)
                        .map(MessageId::new),
                };
                ((answer.unwrap_or(CommandStop::NoActiveTurn), None), message)
            }
            Ok((stop, _, message)) => (stop_current(stop, reason, until).await, message),
        };
    let confirmed = match &result.0 {
        CommandStop::Stop(_) | CommandStop::Observed(true) | CommandStop::StoppedBeforeStart(_) => {
            true
        }
        #[cfg(unix)]
        CommandStop::Hosted(stop) => stop.observation().delivery == "sent",
        _ => false,
    };
    if confirmed && let (Some(pool), Some(origins)) = (shared.pg_pool.as_ref(), origins) {
        match origins {
            Ok(items) => {
                let Some(message) = message else {
                    return result;
                };
                let origins: Vec<_> = items
                    .items
                    .into_iter()
                    .filter_map(|(id, origin)| (id == message.get()).then_some(origin))
                    .collect();
                if let Err(error) =
                    crate::services::automation::stop::user_stopped(pool, actor, &origins).await
                {
                    tracing::warn!(%channel,%error,"automation stop was not saved");
                }
            }
            Err(error) => tracing::warn!(%channel,%error,"stopped input origin unavailable"),
        }
    }
    result
}

async fn stop_current(
    stop: ChannelStop,
    reason: &str,
    until: Option<Instant>,
) -> (CommandStop, Option<Arc<CancelToken>>) {
    if stop.token.is_completion_cleanup() {
        return (CommandStop::NoActiveTurn, None);
    }
    if stop.hosted() {
        let cancelled = stop
            .token
            .cancelled
            .load(Ordering::Acquire)
            .then(|| stop.token.clone());
        let answer = stop.deferred_stop(reason, None, until).await;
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
            StopCancel::Hosted(_) => stop.deferred_stop(reason, None, until).await,
        }
    };
    (answer, None)
}
