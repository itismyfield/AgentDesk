use std::sync::atomic::Ordering;

use super::{Arc, CancelToken, ChannelId, ProviderKind, SharedData, TmuxCleanupPolicy, inflight};
use super::{StopOutcome, StopTarget, stop_active_turn_on};
use crate::services::provider::cancel_token_claude_interrupt::StopCancel;
use crate::services::turn_orchestrator::{CancelActiveTurnResult, ChannelMailboxHandle};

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
    tombstone_name: Option<String>,
}

impl ChannelStop {
    pub async fn judge(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        approved: Option<Option<&str>>,
        bind_unbound: bool,
    ) -> ChannelJudgement {
        let Some(handle) = shared.mailbox_peek(channel) else {
            return Ok(None);
        };
        let token = match handle.cancel_token().await {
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
        let bound = token.tmux_session_name();
        let unbound = bound.is_none() && bind_unbound;
        let name = match unbound {
            true => inflight_name(provider, channel).map_err(|error| unobserved(channel, error))?,
            false => bound,
        };
        let mut stop = Self::judge_token(shared, provider, channel, handle, token, approved, name);
        #[cfg(all(any(test, feature = "test-support"), unix))]
        if let Some(target) =
            super::judged_stop_test_support::NEXT_TARGET.with_borrow_mut(Option::take)
        {
            stop.target = target;
        }
        stop.tombstone_name = [ProviderKind::Claude, ProviderKind::Codex]
            .iter()
            .find_map(|provider| inflight_name(provider, channel).ok().flatten());
        Ok(Some(stop))
    }

    pub fn offline_if_closed(judged: ChannelJudgement) -> ChannelJudgement {
        match judged {
            Err(error) if error.closed_receiver => Ok(None),
            other => other,
        }
    }

    pub(in crate::services::discord) fn judge_token(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        mailbox: ChannelMailboxHandle,
        token: Arc<CancelToken>,
        approved: Option<Option<&str>>,
        name: Option<String>,
    ) -> Self {
        Self {
            shared: shared.clone(),
            provider: provider.clone(),
            channel,
            token,
            mailbox,
            target: StopTarget::judge(name, approved),
            tombstone_name: None,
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
        let result = mailbox
            .cancel_active_turn_if_current_with_reason(expected, reason)
            .await;
        self.record(&decision_of(&result)).await;
        result
    }

    pub async fn cancel_user(&self) -> StopCancel {
        if !self.same_actor() {
            return StopCancel::NotCurrent;
        }
        let mailbox = &self.mailbox;
        let reason = CANCEL_REASON.to_string();
        let expected = self.token.clone();
        let decision = mailbox
            .cancel_active_turn_if_current_unless_herdr(expected, reason)
            .await;
        self.record(&decision).await;
        decision
    }

    async fn record(&self, decision: &StopCancel) {
        if matches!(
            decision,
            StopCancel::Published(_) | StopCancel::AlreadyStopping(_)
        ) {
            crate::services::discord::record_turn_stop_tombstone(
                self.channel,
                self.tombstone_name.as_deref(),
                CANCEL_REASON,
            )
            .await;
        }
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

fn decision_of(result: &CancelActiveTurnResult) -> StopCancel {
    match (result.token.clone(), result.already_stopping) {
        (None, _) => StopCancel::NotCurrent,
        (Some(token), true) => StopCancel::AlreadyStopping(token),
        (Some(token), false) => StopCancel::Published(token),
    }
}

fn inflight_name(provider: &ProviderKind, channel: ChannelId) -> Result<Option<String>, String> {
    let row = inflight::legacy_channel_state_result(provider, channel.get())?;
    Ok(row.and_then(|row| row.tmux_session_name))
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
    Observed(bool),
    HostRefused,
    ActiveTurnRefused,
    AlreadyStopping,
    Stop(ChannelStop),
    #[cfg(unix)]
    Herdr(super::codex_stop_delivery::HerdrStop),
}

#[cfg(any(test, feature = "test-support"))]
pub async fn begin_command_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    bind_unbound: bool,
) -> CommandStop {
    begin_stop(shared, provider, channel, bind_unbound, None).await
}

pub async fn begin_user_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    bind_unbound: bool,
    reason: &str,
) -> CommandStop {
    begin_stop(shared, provider, channel, bind_unbound, Some(reason)).await
}

pub async fn begin_slash_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> (CommandStop, Option<Arc<CancelToken>>) {
    let judgement = ChannelStop::judge(shared, provider, channel, None, false).await;
    #[cfg(unix)]
    let cancelled_herdr = herdr_turn(&judgement)
        .filter(|token| token.cancelled.load(Ordering::Acquire))
        .cloned();
    #[cfg(not(unix))]
    let cancelled_herdr = None;
    let stop = begin_judged_stop(shared, provider, channel, Some("/stop"), judgement).await;
    (stop, cancelled_herdr)
}

impl ChannelStop {
    #[cfg(unix)]
    pub async fn herdr_agent_stop(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
        expected: &crate::services::agents::turn::AgentHerdrStop,
    ) -> Option<CommandStop> {
        #[cfg(any(test, feature = "test-support"))]
        super::judged_stop_test_support::after_herdr_judge().await;

        let nonce = expected.turn_nonce.as_deref()?;
        let mailbox = shared.mailbox_peek(channel)?;
        let token = mailbox.cancel_token().await.ok()??;
        let state = token.herdr_interrupt_state()?;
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
        let stop = super::codex_stop_delivery::herdr_command_stop_on_row;
        Some(CommandStop::Herdr(
            stop(shared, provider, channel, &token, "/stop", Some(expected)).await,
        ))
    }

    pub async fn herdr_user_stop(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        channel: ChannelId,
    ) -> Option<CommandStop> {
        let judgement = Self::judge(shared, provider, channel, None, false).await;
        #[cfg(unix)]
        if let Some(token) = herdr_turn(&judgement) {
            #[cfg(any(test, feature = "test-support"))]
            super::judged_stop_test_support::after_herdr_judge().await;
            let stop = super::codex_stop_delivery::herdr_command_stop;
            return Some(CommandStop::Herdr(
                stop(shared, provider, channel, token, "/stop").await,
            ));
        }
        let _ = judgement;
        None
    }
}

async fn begin_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    bind_unbound: bool,
    reason: Option<&str>,
) -> CommandStop {
    let judgement = ChannelStop::judge(shared, provider, channel, None, bind_unbound).await;
    begin_judged_stop(shared, provider, channel, reason, judgement).await
}

async fn begin_judged_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    reason: Option<&str>,
    judgement: ChannelJudgement,
) -> CommandStop {
    #[cfg(unix)]
    if let Some(reason) = reason
        && let Some(token) = herdr_turn(&judgement)
    {
        let stop = super::codex_stop_delivery::herdr_command_stop;
        return CommandStop::Herdr(stop(shared, provider, channel, token, reason).await);
    }
    #[cfg(unix)]
    if reason.is_some() && matches!(judgement, Ok(None)) && *provider == ProviderKind::Antigravity {
        match shared.cancel_restarted_agy(channel.get()).await {
            Ok(Some(sent)) => return CommandStop::Observed(sent),
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(channel_id = channel.get(), %error, "agy recorded command stop held");
                return CommandStop::HostRefused;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = reason;
    if matches!(judgement, Ok(None))
        && crate::services::tui_o::turn_mode::transcript_turns(channel.get())
    {
        #[cfg(unix)]
        if reason.is_some()
            && matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
            && crate::services::session_host::host_decision::input_runs_herdr(
                shared.pg_pool.as_ref(),
                &shared.token_hash,
                provider,
                channel.get(),
            )
            .await
        {
            use super::codex_stop_delivery::{RestartedStop, stop_restarted};
            return match stop_restarted(shared, provider, channel).await {
                RestartedStop::Refused => CommandStop::HostRefused,
                RestartedStop::Idle => CommandStop::NoActiveTurn,
                RestartedStop::Observed(sent) => CommandStop::Observed(sent),
            };
        }
        return CommandStop::NoActiveTurn;
    }
    if keeps_turn(&judgement) {
        return match judgement {
            Ok(Some(stop)) if stop.turn_in_progress() => CommandStop::ActiveTurnRefused,
            _ => CommandStop::HostRefused,
        };
    }
    let Ok(Some(stop)) = judgement else {
        return CommandStop::NoActiveTurn;
    };
    #[cfg(all(any(test, feature = "test-support"), unix))]
    {
        super::judged_stop_test_support::after_native().await;
        super::judged_stop_test_support::before_stop_cancel();
    }
    let decision = stop.cancel_user().await;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    let decision = super::judged_stop_test_support::after_stop_decision(decision);
    match decision {
        StopCancel::NotCurrent => CommandStop::NoActiveTurn,
        StopCancel::AlreadyStopping(_) => CommandStop::AlreadyStopping,
        StopCancel::Published(_) => CommandStop::Stop(stop),
        StopCancel::Herdr(token) => deferred_stop(shared, provider, channel, &token, reason).await,
    }
}

async fn deferred_stop(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    token: &Arc<CancelToken>,
    reason: Option<&str>,
) -> CommandStop {
    #[cfg(unix)]
    if let Some(reason) = reason {
        let stop = super::codex_stop_delivery::herdr_command_stop;
        return CommandStop::Herdr(stop(shared, provider, channel, token, reason).await);
    }
    let _ = (shared, provider, channel, token, reason);
    CommandStop::HostRefused
}

#[cfg(unix)]
fn herdr_turn(judgement: &ChannelJudgement) -> Option<&Arc<CancelToken>> {
    use crate::services::provider::cancel_token_claude_interrupt::herdr_stop_settlement_available;
    if !herdr_stop_settlement_available() {
        return None;
    }
    let Ok(Some(stop)) = judgement else {
        return None;
    };
    stop.token.herdr_interrupt_state().map(|_| &stop.token)
}
