use std::sync::atomic::Ordering;

use super::{Arc, CancelToken, ChannelId, ProviderKind, SharedData, TmuxCleanupPolicy, inflight};
use super::{LegacyTmuxName, StopOutcome, StopTarget, bind_judged_legacy, stop_active_turn_on};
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
    incarnation: Option<super::native_stop::SourceIncarnation>,
    target: StopTarget,
    bind_name: Option<LegacyTmuxName>,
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
        if unbound {
            stop.bind_name = stop.target.legacy_name().cloned();
        }
        let watcher = shared.tmux_watchers.channel_binding(&channel);
        stop.tombstone_name = watcher
            .map(|binding| binding.tmux_session_name)
            .or_else(|| {
                let providers = [ProviderKind::Claude, ProviderKind::Codex];
                providers
                    .iter()
                    .find_map(|p| inflight_name(p, channel).ok().flatten())
            });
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
            incarnation: if *provider == ProviderKind::Claude {
                name.as_deref()
                    .map(super::native_stop::SourceIncarnation::capture)
            } else {
                None
            },
            target: StopTarget::judge(name, approved),
            bind_name: None,
            tombstone_name: None,
        }
    }

    pub fn refused(&self) -> bool {
        matches!(self.target, StopTarget::Refused { .. })
    }

    pub fn session(&self) -> Option<&str> {
        match &self.target {
            StopTarget::Refused { name, .. } => Some(name),
            target => target.legacy_name().map(LegacyTmuxName::as_str),
        }
    }

    pub fn legacy_name(&self) -> Option<&str> {
        self.target.legacy_name().map(LegacyTmuxName::as_str)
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
        let cancelled_now = match decision {
            StopCancel::Published(_) => true,
            StopCancel::AlreadyStopping(_) => false,
            StopCancel::NotCurrent | StopCancel::Herdr(_) => return,
        };
        let name = self.tombstone_name.as_deref();
        let record = crate::services::discord::record_turn_stop_tombstone;
        record(self.channel, name, CANCEL_REASON).await;
        if let (true, Some(name)) = (cancelled_now, self.bind_name.as_ref()) {
            let reason = "text command stop mailbox lookup";
            bind_judged_legacy(&self.provider, &self.token, name, reason);
        }
    }

    pub async fn native(&self, reason: &str) -> Option<super::NativeStop> {
        super::NativeStop::begin(
            &self.shared,
            &self.provider,
            self.channel,
            &self.mailbox,
            &self.token,
            self.legacy_name()?,
            reason,
        )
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

    async fn rejudge_native(&self, reason: &str) -> Option<super::NativeStop> {
        if !self.turn_in_progress()
            || self.token.tmux_session_name().as_deref() != self.legacy_name()
            || !self
                .legacy_name()
                .zip(self.incarnation.as_ref())
                .is_some_and(|(name, incarnation)| incarnation.matches(name))
            || !self
                .mailbox
                .cancel_token()
                .await
                .ok()
                .flatten()
                .is_some_and(|token| Arc::ptr_eq(&token, &self.token))
        {
            return None;
        }
        self.native(reason).await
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
    Native(super::NativeStop),
    Observed(bool),
    HostRefused,
    ActiveTurnRefused,
    AlreadyStopping,
    Stop(ChannelStop),
    Session(super::SessionStop),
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

    pub(in crate::services::discord) async fn stop_execution(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        message: poise::serenity_prelude::MessageId,
        nonce: &str,
    ) -> Result<CommandStop, &'static str> {
        let reason = "delegation_stop";
        let provider = &shared.provider;
        let mailbox = shared.mailbox_peek(channel).ok_or("execution_mismatch")?;
        let snapshot = mailbox
            .try_snapshot()
            .await
            .map_err(|_| "stop_unconfirmed")?;
        let token = snapshot.cancel_token.ok_or("execution_mismatch")?;
        if snapshot.active_user_message_id != Some(message)
            || snapshot.active_turn_nonce.as_deref() != Some(nonce)
            || token.turn_nonce() != Some(nonce)
            || !shared
                .mailbox_peek(channel)
                .is_some_and(|current| current.same_actor(&mailbox))
        {
            return Err("execution_mismatch");
        }
        #[cfg(unix)]
        if token.herdr_interrupt_state().is_some() {
            let stop = super::codex_stop_delivery::herdr_command_stop;
            return Ok(CommandStop::Herdr(
                stop(shared, provider, channel, &token, reason).await,
            ));
        }
        let name = token.tmux_session_name();
        let stop = Self::judge_token(shared, provider, channel, mailbox, token, None, name);
        if stop.refused() {
            return Err("stop_unconfirmed");
        }
        if let Some(native) = stop.rejudge_native(reason).await {
            return Ok(CommandStop::Native(native));
        }
        match stop.cancel_user().await {
            StopCancel::AlreadyStopping(_) => Ok(CommandStop::AlreadyStopping),
            StopCancel::Published(_) => Ok(CommandStop::Observed(true)),
            StopCancel::NotCurrent | StopCancel::Herdr(_) => Err("execution_mismatch"),
        }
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
        && let Some(shadow) = super::session_stop::stop_provider(provider)
        && !crate::services::tui_o::turn_mode::transcript_turns(channel.get())
        && let Some(reason) = reason
    {
        return super::owned_input_stop::interrupt(shared, channel, reason, provider, shadow).await;
    }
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
        let session = super::SessionStop::judge(shared, provider, channel).await;
        return match (reason, session) {
            (Some(reason), CommandStop::Session(stop)) if *provider == ProviderKind::Claude => {
                CommandStop::Observed(stop.interrupt(reason).await.sent_keys)
            }
            (_, other) => other,
        };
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
    if let Some(reason) = reason
        && let Some(native) = stop.native(reason).await
    {
        return CommandStop::Native(native);
    }
    #[cfg(all(any(test, feature = "test-support"), unix))]
    {
        super::judged_stop_test_support::after_native().await;
        super::judged_stop_test_support::before_stop_cancel();
    }
    let decision = stop.cancel_user().await;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    let decision = super::judged_stop_test_support::after_stop_decision(decision);
    if matches!(decision, StopCancel::NotCurrent)
        && let Some(reason) = reason
        && let Some(native) = stop.rejudge_native(reason).await
    {
        return CommandStop::Native(native);
    }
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
