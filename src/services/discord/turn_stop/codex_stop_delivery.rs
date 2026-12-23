use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(test, feature = "test-support"))]
use super::codex_stop_delivery_hook_test_support as test_hooks;

use super::claude_stop_delivery::{
    ClaudeStopDeliveryReservation, ClaudeStopTurnIdentity, ClaudeTuiInterruptPhase,
};

use super::claude_stop_foreground::ForegroundEvidence;
use super::codex_stop_verdict::CodexStopTurnIdentity;
pub use super::codex_stop_verdict::HerdrNotSent;

use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedRecord, HostedState,
};
use crate::services::agents::turn::AgentHerdrStop;
use crate::services::provider::cancel_token_claude_interrupt::{
    ClaudeInterruptDeliveryGuard, HerdrSubmission, LateStop, herdr_cancel_enabled,
    herdr_stop_settlement_available,
};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::registry::CoreExecution;
use crate::services::session_host::{
    self, HerdrMutation, HerdrTarget, HostLiveness, HostMutation, InterruptOutcome,
};

fn source_matches(
    channel: u64,
    logical: &str,
    nonce: &str,
    provider: &ProviderKind,
    path: &str,
) -> bool {
    use crate::services::tui_prompt_dedupe::binding_events::{self, BindingTarget};
    let Ok(events) = binding_events::binding_events_since(channel, 0) else {
        return false;
    };
    let Some(event) = events.iter().rev().find(|event| {
        event.tmux_session == logical && !matches!(event.new, BindingTarget::Rejected { .. })
    }) else {
        return false;
    };
    if event.execution_nonce.as_deref() != Some(nonce) || event.provider != provider.as_str() {
        return false;
    }
    let source = match &event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
        _ => return false,
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    source.path == Path::new(path)
        && crate::services::tui_o::shadow::capture::file_identity(&meta) == (source.dev, source.ino)
}

enum TurnIdentity {
    Claude(Box<ClaudeStopTurnIdentity>),
    Codex(CodexStopTurnIdentity),
}

impl TurnIdentity {
    fn capture(provider: &ProviderKind, path: &str) -> Result<Option<Self>, ()> {
        match provider {
            ProviderKind::Claude => ClaudeStopTurnIdentity::capture(path)
                .map(|identity| Some(Self::Claude(Box::new(identity))))
                .ok_or(()),
            ProviderKind::Codex => {
                CodexStopTurnIdentity::observe(Path::new(path)).map(|turn| turn.map(Self::Codex))
            }
            _ => Ok(None),
        }
    }

    fn current(&self) -> bool {
        match self {
            Self::Claude(identity) => identity.still_current(),
            Self::Codex(identity) => identity.current().is_ok(),
        }
    }
}

/// The program a stop interrupts, on the host that runs it.
enum StopTarget {
    Pane(HerdrTarget),
    Core(CoreExecution),
}

const CORE_INTERRUPT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

impl StopTarget {
    fn of(record: &HostedExecution) -> Option<Self> {
        match CoreExecution::of(record) {
            Some(core) => Some(Self::Core(core)),
            None => session_host::herdr_endpoints()
                .target(record)
                .map(Self::Pane),
        }
    }

    /// Whether the stop key would answer a dialog instead; a session core sorts that out itself.
    fn covered(&self) -> bool {
        match self {
            Self::Pane(pane) => pane
                .capture_ansi(-160)
                .is_some_and(|screen| crate::services::codex_tui::input::herdr_stop_modal(&screen)),
            Self::Core(_) => false,
        }
    }

    fn ended(&self) -> bool {
        match self {
            Self::Pane(pane) => matches!(pane.provider_absent(), Ok(true)),
            Self::Core(core) => core.gone(),
        }
    }

    fn pin(&self) -> bool {
        match self {
            Self::Pane(pane) => pane.pin(HerdrMutation::Cancel).is_ok(),
            Self::Core(core) => core.liveness() == HostLiveness::Live,
        }
    }

    fn discard_pin(&self) {
        if let Self::Pane(pane) = self {
            pane.discard_pin();
        }
    }

    fn interrupt(&self) -> HerdrDelivery {
        let refused = HerdrDelivery::NotSent(HerdrNotSent::Gate);
        match self {
            Self::Pane(pane) => match pane.interrupt() {
                Ok(HostMutation::Confirmed) => HerdrDelivery::Sent,
                Ok(HostMutation::Indeterminate(_)) => HerdrDelivery::Indeterminate,
                _ => refused,
            },
            Self::Core(core) => match core.host().interrupt(core.session(), CORE_INTERRUPT_WAIT) {
                Ok(InterruptOutcome::Refused(_)) | Err(_) => refused,
                Ok(InterruptOutcome::Indeterminate(_)) => HerdrDelivery::Indeterminate,
                Ok(_) => HerdrDelivery::Sent,
            },
        }
    }
}

pub(super) enum RestartedStop {
    Refused,
    Idle,
    Observed(bool),
}

pub(super) async fn stop_restarted(
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
) -> RestartedStop {
    use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
    use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog, bound_source};
    let Some(pool) = shared.pg_pool.as_ref() else {
        return RestartedStop::Refused;
    };
    let Ok(_lock) = shared.session_transition_locks.acquire(channel).await else {
        return RestartedStop::Refused;
    };
    let id = channel.get();
    let kind = match provider {
        ProviderKind::Claude => ShadowProvider::Claude,
        ProviderKind::Codex => ShadowProvider::Codex,
        _ => return RestartedStop::Refused,
    };
    let reader = provider.clone();
    let read = super::claude_stop_foreground::spawn_blocking(move || {
        let events = ChannelBindingLog::new(id, kind)
            .binding_events_since(id, 0)
            .map_err(|_| ())?;
        let Some(event) = events.last() else {
            return Ok(None);
        };
        let source = bound_source(event).ok_or(())?.clone();
        let path = source.path.to_str().ok_or(())?;
        let Some(identity) = TurnIdentity::capture(&reader, path)? else {
            return Ok(None);
        };
        let binding = SourceBinding {
            channel_id: id,
            provider: kind,
            source,
        };
        Ok::<_, ()>(Some((
            event.tmux_session.clone(),
            event.execution_nonce.clone(),
            binding,
            identity,
        )))
    })
    .await;
    let (logical, nonce, binding, identity) = match read {
        Ok(Ok(Some(turn))) => turn,
        Ok(Ok(None)) => return RestartedStop::Idle,
        _ => return RestartedStop::Refused,
    };
    let lookup = crate::db::dispatched_sessions::hosted_execution::derive::derive_hosted_lookup;
    let HostedLookup::Found(found) = lookup(
        pool,
        std::slice::from_ref(&shared.token_hash),
        provider,
        id,
        &logical,
    )
    .await
    else {
        return RestartedStop::Refused;
    };
    let HostedRecord::Known(record) = found.record else {
        return RestartedStop::Refused;
    };
    if record.state != HostedState::Bound
        || record.execution_nonce != nonce
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != id.to_string()
        || record.owner.logical_key != logical
        || record.owner.provider != provider.as_str()
        || shared.mailbox(channel).has_active_turn().await != Ok(false)
    {
        return RestartedStop::Refused;
    }
    let Some(target) = StopTarget::of(&record) else {
        return RestartedStop::Refused;
    };
    let provider = provider.clone();
    let sent = super::claude_stop_foreground::spawn_blocking(move || {
        let Some(path) = binding.source.path.to_str() else {
            return RestartedStop::Refused;
        };
        let current =
            || source_matches(id, &logical, &nonce, &provider, path) && identity.current();
        if !current() {
            return RestartedStop::Refused;
        }
        let codex_verdict = || -> Result<(), RestartedStop> {
            let TurnIdentity::Codex(turn) = &identity else {
                return Err(RestartedStop::Refused);
            };
            let ctx = crate::services::tui_prompt_dedupe::binding_context::execution_context(
                "codex", &nonce,
            )
            .map_err(|_| RestartedStop::Refused)?;
            if ctx.tmux_session != logical
                || ctx.channel_id != Some(id)
                || ctx.owner_runtime_root != record.owner.runtime_root
                || turn.started_time.is_none_or(|at| at < ctx.created_at)
            {
                return Err(RestartedStop::Refused);
            }
            if target.covered() {
                return Err(RestartedStop::Refused);
            }
            if target.ended() {
                return Err(RestartedStop::Idle);
            }
            let now = turn.current().map_err(|reason| match reason {
                HerdrNotSent::Idle => RestartedStop::Idle,
                _ => RestartedStop::Refused,
            })?;
            if now.stopped(&nonce) {
                return Err(RestartedStop::Idle);
            }
            Ok(())
        };
        let foreground = (provider == ProviderKind::Claude)
            .then(|| ForegroundEvidence::observe(&logical, path, Some(&nonce), Some(&binding)));
        let active = match provider {
            ProviderKind::Claude => {
                let Some(evidence) = foreground.as_ref() else {
                    return RestartedStop::Refused;
                };
                match evidence.phase() {
                    ClaudeTuiInterruptPhase::PromptReady if current() => {
                        return RestartedStop::Idle;
                    }
                    ClaudeTuiInterruptPhase::ActiveGeneration => true,
                    _ => false,
                }
            }
            ProviderKind::Codex => match codex_verdict() {
                Ok(()) => true,
                Err(verdict) => return verdict,
            },
            _ => false,
        };
        if !active || !herdr_cancel_enabled() || !herdr_stop_settlement_available() || !target.pin()
        {
            return RestartedStop::Refused;
        }
        if !source_matches(id, &logical, &nonce, &provider, path)
            || (provider != ProviderKind::Codex && !identity.current())
            || !herdr_cancel_enabled()
            || foreground
                .as_ref()
                .is_some_and(|evidence| !evidence.still_active(&logical, path, Some(&nonce)))
        {
            target.discard_pin();
            return RestartedStop::Refused;
        }
        if provider == ProviderKind::Codex {
            #[cfg(all(any(test, feature = "test-support"), unix))]
            if let Some(action) = test_hooks::AFTER_CODEX_PIN.lock().unwrap().take() {
                action();
            }
            if let Err(verdict) = codex_verdict() {
                target.discard_pin();
                return verdict;
            }
            if !source_matches(id, &logical, &nonce, &provider, path) {
                target.discard_pin();
                return RestartedStop::Refused;
            }
        }
        RestartedStop::Observed(target.interrupt() == HerdrDelivery::Sent)
    })
    .await;
    sent.unwrap_or(RestartedStop::Refused)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrDelivery {
    Sent,
    NotSent(HerdrNotSent),
    Indeterminate,
}

fn holder(channel: u64) -> bool {
    channel != 0
}

fn herdr_command_eligible(
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    channel: u64,
    token_hash: &str,
    reason: &str,
) -> Result<(), HerdrNotSent> {
    if !herdr_stop_settlement_available() {
        return Err(HerdrNotSent::SettlementUnavailable);
    }
    if !herdr_cancel_enabled() {
        return Err(HerdrNotSent::SwitchOff);
    }
    if !holder(channel) {
        return Err(HerdrNotSent::Holder);
    }
    if !matches!(
        reason,
        "/stop" | "!stop" | "!cc stop" | "!skill stop" | "/skill stop" | "/cc stop"
    ) {
        return Err(HerdrNotSent::NotAdmitted);
    }
    let state = token.herdr_interrupt_state().ok_or(HerdrNotSent::Pending)?;
    let owner = &state.owner;
    if owner.provider != provider.as_str()
        || owner.channel_id != channel.to_string()
        || owner.discord_token_hash != token_hash
        || token.tmux_session_name().as_deref() != Some(&owner.logical_key)
    {
        return Err(HerdrNotSent::Identity);
    }
    Ok(())
}

pub fn herdr_marked(name: &str) -> bool {
    use crate::services::session_host::{HostKindMarker, read_host_kind_marker};
    matches!(read_host_kind_marker(name), HostKindMarker::Known(host) if host.is_hosted())
}

#[cfg(any(test, feature = "test-support"))]
pub fn admit_herdr_command(
    token: &Arc<CancelToken>,
    current: Option<&Arc<CancelToken>>,
    provider: &ProviderKind,
    channel: u64,
    token_hash: &str,
    reason: &str,
) -> Result<(), HerdrNotSent> {
    if !current.is_some_and(|current| Arc::ptr_eq(current, token)) {
        return Err(HerdrNotSent::Generation);
    }
    herdr_command_eligible(token, provider, channel, token_hash, reason)?;
    let state = token.herdr_interrupt_state().ok_or(HerdrNotSent::Pending)?;
    if state.user_stop.swap(true, Ordering::AcqRel) {
        return Err(HerdrNotSent::Duplicate);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HerdrStop {
    Requested(HerdrDelivery),
    AlreadyRequested,
    Refused(HerdrNotSent),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopObservation {
    pub intent: &'static str,
    pub delivery: &'static str,
    pub reason: Option<&'static str>,
    pub settlement: Option<&'static str>,
}

impl HerdrStop {
    pub fn observation(self) -> StopObservation {
        let (intent, delivery, reason, settlement) = match self {
            Self::Requested(HerdrDelivery::Sent) => ("recorded", "sent", None, Some("host_owned")),
            Self::Requested(HerdrDelivery::Indeterminate) => {
                ("recorded", "indeterminate", None, Some("host_owned"))
            }
            Self::Requested(HerdrDelivery::NotSent(reason)) => (
                "recorded",
                "not_sent",
                Some(reason.reason()),
                Some("host_owned"),
            ),
            Self::AlreadyRequested => ("already_recorded", "not_sent", Some("duplicate"), None),
            Self::Refused(reason) => ("refused", "not_sent", Some(reason.reason()), None),
        };
        StopObservation {
            intent,
            delivery,
            reason,
            settlement,
        }
    }

    pub fn reply(self) -> &'static str {
        use HerdrNotSent::*;
        let reason = match self {
            Self::Requested(HerdrDelivery::Sent) => {
                return "중지 키를 보냈어요. 작업 종료 기록을 기다려요. 턴은 provider가 유지해요.";
            }
            Self::Requested(HerdrDelivery::Indeterminate) => {
                return "중지 키 전달을 확인하지 못했어요. 재전송하지 않고 종료 기록을 기다려요. 턴은 provider가 유지해요.";
            }
            Self::AlreadyRequested => {
                return "이미 중지 요청을 받았어요. 키를 추가로 보내지 않아요.";
            }
            Self::Requested(HerdrDelivery::NotSent(reason)) | Self::Refused(reason) => reason,
        };
        match reason {
            Pending => {
                if matches!(self, Self::Requested(_)) {
                    "작업 연결·시작 확인을 기다리는 중이라 아직 중지 키를 보내지 않았어요. 요청은 유지하고 종료 기록을 기다려요."
                } else {
                    "작업 연결·시작 확인을 기다리는 중이라 아직 중지 키를 보내지 않았어요."
                }
            }
            Idle => "실행 중임을 확인하지 못해 키를 보내지 않았어요. 종료 여부는 계속 확인해요.",
            Unobserved => "작업 상태를 읽지 못해 중지 키를 보내지 않았어요.",
            Generation => "요청한 턴의 세대가 바뀌어 중지 키를 보내지 않았어요.",
            Identity => "요청한 턴·출력 파일의 식별이 맞지 않아 중지 키를 보내지 않았어요.",
            Holder => "이 노드가 현재 채널 holder가 아니어서 중지 키를 보내지 않았어요.",
            Gate => "입력 gate가 요청을 거절해 중지 키를 보내지 않았어요.",
            SwitchOff => "Herdr 중지 키 설정이 꺼져 있어 키를 보내지 않았어요.",
            NotAdmitted => "이 종류의 요청으로는 Herdr 중지 키를 보낼 수 없어요.",
            SettlementUnavailable => {
                "Herdr 종료 기록 정산이 아직 활성화되지 않아 키를 보내지 않았어요."
            }
            Duplicate => "이미 중지 요청을 받았어요. 키를 추가로 보내지 않아요.",
        }
    }
}

pub async fn herdr_command_stop(
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    token: &Arc<CancelToken>,
    reason: &str,
) -> HerdrStop {
    herdr_command_stop_on_row(shared, provider, channel, token, reason, None).await
}

pub(super) async fn herdr_command_stop_on_row(
    shared: &Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    token: &Arc<CancelToken>,
    reason: &str,
    expected: Option<&AgentHerdrStop>,
) -> HerdrStop {
    let eligible =
        herdr_command_eligible(token, provider, channel.get(), &shared.token_hash, reason);
    if let Err(refusal) = eligible {
        let observed = HerdrStop::Refused(refusal).observation();
        tracing::info!(
            event = "herdr_stop_result",
            channel_id = channel.get(),
            provider = provider.as_str(),
            turn_nonce = token.turn_nonce(),
            intent = observed.intent,
            delivery = observed.delivery,
            reason = observed.reason,
            settlement = observed.settlement,
            terminal_confirmed = false,
            surface = reason,
            "herdr user stop refused"
        );
        return HerdrStop::Refused(refusal);
    }
    use crate::services::discord::native_owners::control::{self, Authority};
    use crate::services::turn_orchestrator::native_settlement::{
        NativeControlKind, NativeControlResult,
    };
    let claim = match control::begin(
        shared.restart.native_channel_owners.get(),
        channel.get(),
        token,
        NativeControlKind::Stop,
        || shared.mailbox_peek(channel),
    )
    .await
    {
        Ok(Authority::Ordinary) => None,
        Ok(Authority::AlreadyRequested) => return HerdrStop::AlreadyRequested,
        Ok(Authority::Claimed(claim)) => Some(claim),
        Err(detail) => {
            tracing::debug!(channel_id = channel.get(), %detail, "native stop authority held");
            return HerdrStop::Refused(HerdrNotSent::NotAdmitted);
        }
    };
    let mailbox = shared.mailbox(channel);
    let admitted = mailbox
        .admit_herdr_user_stop_if_current(token.clone(), reason.to_string())
        .await;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if admitted.token.is_some() && !admitted.already_stopping {
        test_hooks::reached(test_hooks::Cut::IntentRecorded, None);
        test_hooks::after_herdr_intent().await;
    }
    let stop = match admitted.token {
        None => HerdrStop::Refused(HerdrNotSent::Generation),
        Some(_) if admitted.already_stopping => HerdrStop::AlreadyRequested,
        Some(token) => HerdrStop::Requested(match shared.pg_pool.as_ref() {
            Some(pool) => match interrupt_herdr_on_row(pool, &token, provider, expected).await {
                delivery
                    if delivery == HerdrDelivery::NotSent(HerdrNotSent::Pending)
                        || (*provider == ProviderKind::Codex
                            && delivery == HerdrDelivery::NotSent(HerdrNotSent::Unobserved)) =>
                {
                    #[cfg(all(any(test, feature = "test-support"), unix))]
                    test_hooks::before_late_stop().await;
                    let retried =
                        late_stop(shared, pool, &token, provider, channel, expected).await;
                    if retried == HerdrDelivery::NotSent(HerdrNotSent::Pending) {
                        delivery
                    } else {
                        retried
                    }
                }
                delivery => delivery,
            },
            None => HerdrDelivery::NotSent(HerdrNotSent::Pending),
        }),
    };
    if let Some(claim) = claim {
        let result = if matches!(&stop, HerdrStop::Requested(HerdrDelivery::Sent)) {
            NativeControlResult::InterruptAccepted
        } else {
            NativeControlResult::Unconfirmed
        };
        if let Err(detail) = claim.record(result).await {
            tracing::debug!(channel_id = channel.get(), %detail, "native stop confirmation held");
        }
    }
    let observed = stop.observation();
    let owner = token.herdr_interrupt_state();
    tracing::info!(
        event = "herdr_stop_result",
        channel_id = channel.get(),
        provider = provider.as_str(),
        logical = owner.as_ref().map(|state| state.owner.logical_key.as_str()),
        turn_nonce = token.turn_nonce(),
        runtime_generation = token.claude_interrupt_generation(),
        intent = observed.intent,
        delivery = observed.delivery,
        reason = observed.reason,
        settlement = observed.settlement,
        terminal_confirmed = false,
        surface = reason,
        "herdr user stop"
    );
    stop
}

async fn late_stop(
    shared: &Arc<crate::services::discord::SharedData>,
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    expected: Option<&AgentHerdrStop>,
) -> HerdrDelivery {
    let Some(state) = token.herdr_interrupt_state() else {
        return HerdrDelivery::NotSent(HerdrNotSent::Pending);
    };
    let run = LateRun {
        data: Arc::downgrade(shared),
        actor: Arc::downgrade(token),
        pool: pool.clone(),
        provider: provider.clone(),
        channel,
        expected: expected.cloned(),
        handle: tokio::runtime::Handle::current(),
        #[cfg(any(test, feature = "test-support"))]
        enabled: crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE
            .with(std::cell::Cell::get),
    };
    if state.arm_late_stop(run.clone().into_stop()) {
        return HerdrDelivery::NotSent(HerdrNotSent::Pending);
    }
    let after = state.seen_progress().unwrap_or(0);
    let delivery = late_attempt(shared, pool, token, provider, channel, expected).await;
    if retries(delivery) {
        state.retry_late_stop(run.into_stop(), after);
    }
    delivery.unwrap_or(HerdrDelivery::NotSent(HerdrNotSent::Generation))
}

async fn late_attempt(
    shared: &crate::services::discord::SharedData,
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    expected: Option<&AgentHerdrStop>,
) -> Option<HerdrDelivery> {
    let current = shared.mailbox_peek(channel)?.cancel_token().await.ok()??;
    match Arc::ptr_eq(&current, token) {
        true => Some(interrupt_herdr_on_row(pool, token, provider, expected).await),
        false => None,
    }
}

fn retries(delivery: Option<HerdrDelivery>) -> bool {
    matches!(
        delivery,
        Some(HerdrDelivery::NotSent(
            HerdrNotSent::Pending | HerdrNotSent::Unobserved
        ))
    )
}

#[derive(Clone)]
struct LateRun {
    data: std::sync::Weak<crate::services::discord::SharedData>,
    actor: std::sync::Weak<CancelToken>,
    pool: sqlx::PgPool,
    provider: ProviderKind,
    channel: poise::serenity_prelude::ChannelId,
    expected: Option<AgentHerdrStop>,
    handle: tokio::runtime::Handle,
    #[cfg(any(test, feature = "test-support"))]
    enabled: Option<bool>,
}

impl LateRun {
    fn into_stop(self) -> LateStop {
        Box::new(move || {
            let (Some(shared), Some(token)) = (self.data.upgrade(), self.actor.upgrade()) else {
                return;
            };
            #[cfg(any(test, feature = "test-support"))]
            let previous =
                crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE
                    .replace(self.enabled);
            let after = token
                .herdr_interrupt_state()
                .and_then(|state| state.seen_progress())
                .unwrap_or(0);
            let attempt = late_attempt(
                &shared,
                &self.pool,
                &token,
                &self.provider,
                self.channel,
                self.expected.as_ref(),
            );
            let delivery = self.handle.block_on(attempt);
            #[cfg(any(test, feature = "test-support"))]
            crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE
                .set(previous);
            tracing::info!(
                channel_id = self.channel.get(),
                ?delivery,
                "herdr late user stop"
            );
            if retries(delivery)
                && let Some(state) = token.herdr_interrupt_state()
            {
                state.retry_late_stop(self.clone().into_stop(), after);
            }
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn interrupt_herdr(
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
) -> HerdrDelivery {
    interrupt_herdr_on_row(pool, token, provider, None).await
}

async fn interrupt_herdr_on_row(
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    expected: Option<&AgentHerdrStop>,
) -> HerdrDelivery {
    use HerdrNotSent::*;
    if !herdr_stop_settlement_available() {
        return HerdrDelivery::NotSent(SettlementUnavailable);
    }
    if !herdr_cancel_enabled() {
        return HerdrDelivery::NotSent(SwitchOff);
    }
    let Some(state) = token.herdr_interrupt_state() else {
        return HerdrDelivery::NotSent(Pending);
    };
    let Some(channel) = state.owner.channel_id.parse::<u64>().ok() else {
        return HerdrDelivery::NotSent(Identity);
    };
    if !state.user_stop.load(Ordering::Acquire) {
        return HerdrDelivery::NotSent(NotAdmitted);
    }
    if !holder(channel) {
        return HerdrDelivery::NotSent(Holder);
    }
    let owner = &state.owner;
    if owner.provider != provider.as_str()
        || token.tmux_session_name().as_deref() != Some(&owner.logical_key)
    {
        return HerdrDelivery::NotSent(Identity);
    }
    if !herdr_marked(&owner.logical_key) {
        return HerdrDelivery::NotSent(Pending);
    }
    let HostedLookup::Found(found) = crate::services::claude::herdr_turn::load(pool, owner).await
    else {
        return HerdrDelivery::NotSent(Pending);
    };
    if let Some(expected) = expected
        && (!expected.matches(&found) || !expected.still_assigned(pool).await)
    {
        return HerdrDelivery::NotSent(Identity);
    }
    let HostedRecord::Known(record) = found.record else {
        return HerdrDelivery::NotSent(Pending);
    };
    if record.state != HostedState::Bound || record.owner != *owner {
        return HerdrDelivery::NotSent(Pending);
    }
    let Some(target) = StopTarget::of(&record) else {
        return HerdrDelivery::NotSent(Pending);
    };
    if !holder(channel) {
        return HerdrDelivery::NotSent(Holder);
    }
    let (token, provider) = (token.clone(), provider.clone());
    #[cfg(any(test, feature = "test-support"))]
    let binding_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    let enabled = herdr_cancel_enabled();
    if !enabled {
        return HerdrDelivery::NotSent(SwitchOff);
    }
    let attempted = Arc::new(AtomicBool::new(false));
    let writer_attempted = attempted.clone();
    #[cfg(any(test, feature = "test-support"))]
    let dispatch = tracing::dispatcher::get_default(Clone::clone);
    tokio::task::spawn_blocking(move || {
        #[cfg(any(test, feature = "test-support"))]
        let _trace = tracing::dispatcher::set_default(&dispatch);
        #[cfg(any(test, feature = "test-support"))]
        let _root = test_hooks::TestBindingRoot::enter(binding_root.as_deref());
        #[cfg(any(test, feature = "test-support"))]
        crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE
            .set(Some(enabled));
        let result = deliver(
            &token,
            &provider,
            target,
            channel,
            &record.execution_nonce,
            &writer_attempted,
        );
        #[cfg(any(test, feature = "test-support"))]
        crate::services::provider::cancel_token_claude_interrupt::HERDR_CANCEL_OVERRIDE.set(None);
        result
    })
    .await
    .unwrap_or_else(|_| match attempted.load(Ordering::Acquire) {
        true => HerdrDelivery::Indeterminate,
        false => HerdrDelivery::NotSent(HerdrNotSent::Gate),
    })
}

fn sent_to_claude(
    state: &crate::services::provider::cancel_token_claude_interrupt::HerdrInterruptState,
    target: StopTarget,
    logical: &str,
    transcript: &str,
) {
    use crate::services::claude::herdr_stop_restored::spawn;
    let _ = state.stop_sent.set(std::time::Instant::now());
    if let Some(submitted_at) = state.turn_start.get().and_then(|start| start.submitted_at) {
        let (logical, transcript) = (logical.to_owned(), transcript.to_owned());
        match target {
            StopTarget::Pane(pane) => spawn(pane, logical, transcript, submitted_at),
            StopTarget::Core(core) => spawn(core, logical, transcript, submitted_at),
        }
    }
}

struct SpentOnUnwind<'a> {
    generation: Option<ClaudeInterruptDeliveryGuard<'a>>,
    attempted: &'a AtomicBool,
}

impl Drop for SpentOnUnwind<'_> {
    fn drop(&mut self) {
        let spend = std::thread::panicking() && self.attempted.load(Ordering::Acquire);
        if spend && let Some(generation) = self.generation.take() {
            let _ = generation.commit_success::<(), ()>(Ok(()));
        }
    }
}

fn deliver(
    token: &CancelToken,
    provider: &ProviderKind,
    target: StopTarget,
    channel: u64,
    nonce: &str,
    attempted: &AtomicBool,
) -> HerdrDelivery {
    use HerdrNotSent::*;
    let unread = std::cell::Cell::new("");
    let attempt = || -> Result<HerdrDelivery, HerdrNotSent> {
        let held = || holder(channel);
        let state = token.herdr_interrupt_state().ok_or(Pending)?;
        let _claim = ClaudeStopDeliveryReservation::claim(token).ok_or(Duplicate)?;
        let logical = &state.owner.logical_key;
        let binding = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(logical)
            .ok_or(Pending)?;
        let source_current =
            || source_matches(channel, logical, nonce, provider, &binding.output_path);
        if !source_current() {
            return Err(Identity);
        }
        let identity = match TurnIdentity::capture(provider, &binding.output_path) {
            Ok(Some(identity)) => Some(identity),
            Ok(None) if *provider == ProviderKind::Codex => {
                use crate::services::provider::cancel_token_claude_interrupt::OwnTurnRead;
                let start = state.turn_start.get().ok_or(Pending)?;
                if start.execution_nonce != nonce {
                    return Err(Identity);
                }
                return Err(match start.codex_own_turn() {
                    Ok(_) => Idle,
                    Err(OwnTurnRead::NotYet) => Pending,
                    Err(OwnTurnRead::Foreign) => Identity,
                    Err(OwnTurnRead::Unreadable) => Unobserved,
                });
            }
            Ok(None) => return Err(Idle),
            Err(()) => {
                unread.set("turn_identity");
                if !matches!(provider, ProviderKind::Claude) {
                    return Err(HerdrNotSent::Unobserved);
                }
                None
            }
        };
        if let Some(TurnIdentity::Codex(turn)) = &identity {
            let seen = state.seen_turn_id();
            let start = state.turn_start.get().ok_or(Pending)?;
            if start.execution_nonce != nonce {
                return Err(Identity);
            }
            let own = turn.is_own(start, seen.as_deref());
            own.inspect_err(|_| unread.set("own_turn"))?;
        }
        let identity_current = || identity.as_ref().is_none_or(TurnIdentity::current);
        #[cfg(all(any(test, feature = "test-support"), unix))]
        if let Some(action) = test_hooks::AFTER_IDENTITY.lock().unwrap().take() {
            action();
        }
        let write = || {
            let submission = state.submission.lock().unwrap_or_else(|e| e.into_inner());
            if submission.submission == HerdrSubmission::Unsubmitted {
                return Err(Pending);
            }
            if !held() {
                return Err(Holder);
            }
            let foreground = (*provider == ProviderKind::Claude).then(|| {
                ForegroundEvidence::observe(logical, &binding.output_path, Some(nonce), None)
            });
            let mut generation = SpentOnUnwind {
                generation: Some(
                    token
                        .lock_current_interrupt_session(provider.clone(), logical)
                        .ok_or(Generation)?,
                ),
                attempted,
            };
            let current =
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(logical)
                    .ok_or(Pending)?;
            if current.output_path != binding.output_path
                || (!matches!(provider, ProviderKind::Codex) && !identity_current())
            {
                return Err(Identity);
            }
            match provider {
                ProviderKind::Claude => {
                    let evidence = foreground.as_ref().ok_or(Unobserved)?;
                    let phase = evidence.phase();
                    if phase != ClaudeTuiInterruptPhase::ActiveGeneration {
                        return Err(if identity.is_none() { Unobserved } else { Idle });
                    }
                }
                ProviderKind::Codex => {
                    let Some(TurnIdentity::Codex(turn)) = &identity else {
                        return Err(Unobserved);
                    };
                    if target.ended() {
                        return Err(Idle);
                    }
                    turn.recheck(nonce)?;
                    if target.covered() {
                        return Err(Unobserved);
                    }
                }
                _ => return Err(NotAdmitted),
            }
            if !target.pin() {
                return Err(Gate);
            }
            if !source_current()
                || (!matches!(provider, ProviderKind::Codex) && !identity_current())
                || foreground.as_ref().is_some_and(|evidence| {
                    !evidence.still_active(logical, &binding.output_path, Some(nonce))
                })
            {
                target.discard_pin();
                return Err(Identity);
            }
            if let Some(TurnIdentity::Codex(turn)) = &identity {
                #[cfg(all(any(test, feature = "test-support"), unix))]
                if let Some(action) = test_hooks::AFTER_CODEX_PIN.lock().unwrap().take() {
                    action();
                }
                if target.covered() {
                    target.discard_pin();
                    return Err(Unobserved);
                }
                if let Err(reason) = turn.recheck(nonce) {
                    target.discard_pin();
                    return Err(reason);
                }
                if !source_current() {
                    target.discard_pin();
                    return Err(Identity);
                }
            }
            if !held() {
                target.discard_pin();
                return Err(Holder);
            }
            if !herdr_cancel_enabled() {
                target.discard_pin();
                return Err(SwitchOff);
            }
            attempted.store(true, Ordering::Release);
            let result = match target.interrupt() {
                HerdrDelivery::NotSent(why) => Err(why),
                delivery => Ok(delivery),
            };
            if result == Ok(HerdrDelivery::Sent) && *provider == ProviderKind::Claude {
                sent_to_claude(&state, target, logical, &binding.output_path);
            }
            #[cfg(all(any(test, feature = "test-support"), unix))]
            if let Some(action) = test_hooks::take_after_send() {
                action();
            }
            let delivered = match generation.generation.take() {
                Some(generation) => generation.commit_success(result),
                None => result,
            };
            #[cfg(all(any(test, feature = "test-support"), unix))]
            test_hooks::reached(test_hooks::Cut::EscapeReturned, Some(delivered));
            delivered
        };
        match provider {
            ProviderKind::Claude => {
                crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
                    logical, write,
                )
            }
            ProviderKind::Codex => {
                crate::services::codex_tui::input::try_with_composer_mutation_lock(logical, write)
                    .ok_or(Gate)?
            }
            _ => Err(NotAdmitted),
        }
    };
    let result = attempt();
    if result == Err(Unobserved) {
        tracing::info!(
            event = "herdr_stop_unobserved",
            channel_id = channel,
            provider = provider.as_str(),
            unread = unread.get(),
            "herdr user stop left unobserved"
        );
    }
    result.unwrap_or_else(HerdrDelivery::NotSent)
}
