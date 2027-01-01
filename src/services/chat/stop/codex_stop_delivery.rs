use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[cfg(any(test, feature = "test-support"))]
use super::codex_stop_delivery_hook_test_support as test_hooks;

use super::claude_stop_delivery::{
    ClaudeStopDeliveryReservation, ClaudeStopTurnIdentity, ClaudeTuiInterruptPhase,
};

use super::claude_stop_foreground::ForegroundEvidence;
use super::codex_stop_verdict::{CodexStopTurnIdentity, source_matches, status_readable};
pub use super::codex_stop_verdict::{HostedDelivery, HostedNotSent, HostedStop};

use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord, HostedState};
use crate::domain::provider::ProviderKind;
use crate::services::agents::turn::AgentHostedStop;
use crate::services::chat::native_owners::control::{self, Authority, ControlTurn};
use crate::services::codex_tui::input::wait_with_composer_mutation_lock;
use crate::services::provider::CancelToken;
use crate::services::provider::cancel_token_claude_interrupt::{
    ClaudeInterruptDeliveryGuard, HostedSubmission, LateStop, ReleaseUnanswered,
    hosted_stop_settlement_available, session_cancel_enabled,
};
use crate::services::session_host::hosted_run::{self, HostedRun};
use crate::services::session_host::{self, HostMutation, Osc7501State};
use crate::services::tui_o::writer::progress;
use crate::services::turn_orchestrator::native_settlement::{
    AttemptId, NativeControlKind, NativeControlResult,
};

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

fn interrupt(
    target: &dyn HostedRun,
    channel: u64,
    turn: Option<&CodexStopTurnIdentity>,
    until: Option<Instant>,
    current: impl Fn() -> bool,
) -> HostedDelivery {
    let until = until.filter(|_| target.supports_command_stop());
    let watch = until.zip(turn).and_then(|(end, turn)| {
        use crate::services::codex_tui::rollout_index::read_rollout_session_meta;
        let meta = read_rollout_session_meta(&turn.path)?;
        if !meta.is_tui_compatible() || meta.cli_version.as_deref() != Some("0.180.0") {
            return None;
        }
        target.admit(&turn.path).ok()?;
        (Instant::now() < end).then_some((turn, end))
    });
    let aborted = || {
        let (turn, _) = watch?;
        if !current() || !session_cancel_enabled() || target.admit(&turn.path).is_err() {
            return None;
        }
        turn.aborted_since_observation()
    };
    let count = progress::StopCount::default();
    let mut stopped = count.lock();
    if let Some((turn, _)) = watch {
        progress::track_stop(channel, &turn.turn_id, count.clone());
    }
    match target.interrupt(watch.map(|(_, end)| end), &aborted, &mut stopped) {
        Ok(HostMutation::Confirmed) if *stopped > 0 => HostedDelivery::CommandsStopped(*stopped),
        Ok(HostMutation::Confirmed) => HostedDelivery::Sent,
        Ok(HostMutation::Indeterminate(_)) => HostedDelivery::Indeterminate,
        _ => HostedDelivery::NotSent(HostedNotSent::Gate),
    }
}

fn release_unanswered(
    shared: &Arc<crate::services::chat::SharedData>,
    channel: crate::domain::ids::ChannelId,
    id: AttemptId,
) -> ReleaseUnanswered {
    let (shared, handle) = (Arc::downgrade(shared), tokio::runtime::Handle::current());
    Box::new(move || {
        if let Some(shared) = shared.upgrade() {
            let ports = shared.native_effects();
            handle.block_on(ports.settle_unanswered_stop(channel, &id));
        }
    })
}

pub(super) enum RestartedStop {
    Refused(&'static str),
    Idle,
    Stop(HostedStop),
}

pub(super) async fn stop_restarted(
    shared: &Arc<crate::services::chat::SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    expected: Option<&AgentHostedStop>,
    until: Option<Instant>,
) -> RestartedStop {
    use crate::services::claude_tui::activity::{self, Foreground};
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::binding::{BindingEvents, ChannelBindingLog, bound_source};
    use RestartedStop::{Idle, Refused, Stop};
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Refused("no_pool");
    };
    let Ok(_lock) = shared.session_transition_locks.acquire(channel).await else {
        return Refused("transition");
    };
    let id = channel.get();
    let Some(kind) = ShadowProvider::parse(provider.as_str()).filter(|_| provider.is_supported())
    else {
        return Refused("provider");
    };
    let reader = provider.clone();
    let read = super::claude_stop_foreground::spawn_blocking(move || {
        let events = ChannelBindingLog::new(id, kind)
            .binding_events_since(id, 0)
            .map_err(|_| "binding_log")?;
        let Some(event) = events.into_iter().next_back() else {
            return Ok(None);
        };
        let source = bound_source(&event).ok_or("unbound")?.clone();
        let path = source.path.to_str().ok_or("path")?;
        let Some(identity) = TurnIdentity::capture(&reader, path).map_err(|_| "turn_identity")?
        else {
            return Ok(None);
        };
        Ok::<_, &str>(Some((event, source, identity)))
    })
    .await;
    let (event, source, identity) = match read {
        Ok(Ok(Some(turn))) => turn,
        Ok(Ok(None)) => return Idle,
        Ok(Err(reason)) => return Refused(reason),
        Err(_) => return Refused("read_task"),
    };
    let (logical, nonce) = (event.tmux_session, event.execution_nonce);
    let lookup = crate::services::chat::host_key_derivation::derive_hosted_lookup;
    let tokens = std::slice::from_ref(&shared.token_hash);
    let HostedLookup::Found(found) = lookup(pool, tokens, provider, id, &logical).await else {
        return Refused("execution_lookup");
    };
    let HostedRecord::Known(record) = &found.record else {
        return Refused("execution_record");
    };
    let record = record.clone();
    if record.state != HostedState::Bound
        || record.execution_nonce != nonce
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != id.to_string()
        || record.owner.logical_key != logical
        || record.owner.provider != provider.as_str()
        || shared.mailbox(channel).has_active_turn().await != Ok(false)
    {
        return Refused("execution_changed");
    }
    let Ok(turn_nonce) = found.turn_nonce(pool).await else {
        return Refused("turn_nonce");
    };
    if let Some(expected) = expected
        && (expected.execution != record
            || expected.turn_nonce != turn_nonce
            || !expected.still_assigned(pool).await)
    {
        return Refused("assignment");
    }
    let Some(target) = hosted_run::of(&record) else {
        return Refused("target");
    };
    let claim = match control::begin(
        shared.restart.native_channel_owners.get(),
        id,
        ControlTurn::Restarted {
            execution: &record,
            turn_nonce: turn_nonce.as_deref(),
            codex_opener: match &identity {
                TurnIdentity::Codex(turn) if expected.is_none() => turn.opener.as_deref(),
                _ => None,
            },
        },
        NativeControlKind::Stop,
        || shared.mailbox_peek(channel),
    )
    .await
    {
        Ok(Authority::Claimed(claim)) => Some(claim),
        Ok(Authority::Ordinary) => None,
        Ok(Authority::AlreadyRequested | Authority::Settled(..)) => {
            return Stop(HostedStop::AlreadyRequested);
        }
        Err(detail) => {
            tracing::warn!(channel_id = id, %detail, "restarted stop authority held");
            return Stop(HostedStop::Refused(detail.into()));
        }
    };
    let (recorded, receipt) = match &claim {
        Some(c) => (c.fence().episode().is_some(), c.user_receipt().await),
        None => (false, None),
    };
    let provider = provider.clone();
    let unanswered = match (&claim, &receipt, hosted_run::of(&record)) {
        (Some(claim), Some((_, receipt)), Some(target)) if provider == ProviderKind::Claude => {
            let release = release_unanswered(shared, channel, claim.attempt().clone());
            let path = source.path.to_string_lossy().into_owned();
            Some((target, logical.clone(), path, receipt.row, release))
        }
        _ => None,
    };
    let sent = super::claude_stop_foreground::spawn_blocking(move || {
        let Some(path) = source.path.to_str() else {
            return Refused("path");
        };
        let current = || source_matches(id, &logical, &nonce, &provider, path);
        let check = || {
            if !current() {
                return Err(Refused("source"));
            }
            let turn = match &identity {
                TurnIdentity::Claude(turn) => {
                    let now = activity::observe_for_stop(&logical, target.reported());
                    if !turn.still_current() {
                        return Err(Refused("identity"));
                    }
                    if now.foreground == Foreground::Idle {
                        return Err(Idle);
                    }
                    if !recorded {
                        return Err(Refused("no_claim"));
                    }
                    let (uuid, receipt) = receipt.as_ref().ok_or(Refused("no_user_receipt"))?;
                    if !turn.matches(uuid, receipt) {
                        return Err(Refused("foreign_prompt"));
                    }
                    let file = (source.dev, source.ino);
                    if !now.foreground_matches(&source.path, Some(&nonce), Some(file), Some(id)) {
                        return Err(Refused("foreground"));
                    }
                    if !now.starts_at(receipt.row) {
                        return Err(Refused("foreign_prompt"));
                    }
                    return Ok((Some(now), None));
                }
                TurnIdentity::Codex(turn) => turn,
            };
            use crate::services::tui_prompt_dedupe::binding_context::execution_context;
            let ctx = execution_context("codex", &nonce).map_err(|_| Refused("codex_context"))?;
            if ctx.tmux_session != logical
                || ctx.channel_id != Some(id)
                || ctx.owner_runtime_root != record.owner.runtime_root
                || turn.started_time.is_none_or(|at| at < ctx.created_at)
            {
                return Err(Refused("codex_execution"));
            }
            if target.ended() {
                return Err(Idle);
            }
            let now = turn.current().map_err(|reason| match reason {
                HostedNotSent::Idle => Idle,
                _ => Refused("codex_turn"),
            })?;
            if now.stopped(&nonce) {
                return Err(Idle);
            }
            status_readable(&*target).map_err(|why| Stop(HostedStop::Refused(why)))?;
            if !recorded {
                let (row, input) = receipt.as_ref().ok_or(Refused("no_claim"))?;
                if now.opener.as_ref() != Some(row)
                    || input.source.path != path
                    || input.source.ino != source.ino
                    || !matches!(
                        target.reported(),
                        Some(Osc7501State::Working | Osc7501State::Blocked)
                    )
                {
                    return Err(Refused("foreign_prompt"));
                }
            }
            Ok((None, Some(now)))
        };
        let write = || {
            let (first, _) = match check() {
                Ok(snapshot) => snapshot,
                Err(verdict) => return verdict,
            };
            if !session_cancel_enabled() || !hosted_stop_settlement_available() {
                return Refused("disabled");
            }
            if !target.pin_cancel(target.cancel_wait()) {
                return Refused("pin");
            }
            #[cfg(any(test, feature = "test-support"))]
            if provider == ProviderKind::Codex
                && let Some(action) = test_hooks::AFTER_CODEX_PIN.lock().unwrap().take()
            {
                action();
            }
            let recheck = check().and_then(|(now, turn)| {
                if first.zip(now).is_some_and(|(a, b)| !a.same_turn(&b)) || !current() {
                    return Err(Refused("recheck"));
                }
                session_cancel_enabled()
                    .then_some(turn)
                    .ok_or(Refused("disabled"))
            });
            let bound = || holder(id) && current();
            match recheck {
                Ok(turn) => Stop(match interrupt(&*target, id, turn.as_ref(), until, bound) {
                    HostedDelivery::NotSent(why) => HostedStop::Refused(why),
                    delivery => HostedStop::Requested(delivery),
                }),
                Err(verdict) => {
                    target.drop_pin();
                    verdict
                }
            }
        };
        if until.is_some() {
            wait_with_composer_mutation_lock(&logical, target.cancel_wait(), write)
                .unwrap_or(Refused("composer"))
        } else {
            write()
        }
    })
    .await
    .unwrap_or(Stop(HostedStop::Requested(HostedDelivery::Indeterminate)));
    let result = match &sent {
        Stop(HostedStop::Requested(HostedDelivery::Indeterminate)) => None,
        Stop(HostedStop::Requested(HostedDelivery::Sent | HostedDelivery::CommandsStopped(_))) => {
            Some(NativeControlResult::InterruptAccepted)
        }
        _ => Some(NativeControlResult::Unconfirmed),
    };
    if let Some(claim) = claim
        && let Some(result) = result
        && let Err(detail) = claim.record(result).await
    {
        tracing::warn!(channel_id = id, %detail, "restarted stop confirmation held");
    }
    if matches!(
        sent,
        Stop(HostedStop::Requested(
            HostedDelivery::Sent | HostedDelivery::CommandsStopped(_)
        ))
    ) && let Some((target, logical, path, row, release)) = unanswered
    {
        use crate::services::claude::hosted_stop_restored::{spawn, stamped_at};
        if let Some(submitted_at) = stamped_at(&path, row) {
            spawn(target, logical, path, submitted_at, release);
        }
    }
    sent
}

fn holder(channel: u64) -> bool {
    channel != 0
}

fn hosted_command_eligible(
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    channel: u64,
    token_hash: &str,
    reason: &str,
) -> Result<(), HostedNotSent> {
    if !hosted_stop_settlement_available() {
        return Err(HostedNotSent::SettlementUnavailable);
    }
    if !session_cancel_enabled() {
        return Err(HostedNotSent::SwitchOff);
    }
    if !holder(channel) {
        return Err(HostedNotSent::Holder);
    }
    if !super::codex_stop_verdict::user_command(reason) {
        return Err(HostedNotSent::NotAdmitted);
    }
    let state = token
        .hosted_interrupt_state()
        .ok_or(HostedNotSent::Pending)?;
    let owner = &state.owner;
    if owner.provider != provider.as_str()
        || owner.channel_id != channel.to_string()
        || owner.discord_token_hash != token_hash
        || token.tmux_session_name().as_deref() != Some(&owner.logical_key)
    {
        return Err(HostedNotSent::Identity);
    }
    Ok(())
}

pub fn hosted_marked(name: &str) -> bool {
    session_host::read_host_kind_marker(name).names_a_session_host()
}

#[cfg(any(test, feature = "test-support"))]
pub fn admit_hosted_command(
    token: &Arc<CancelToken>,
    current: Option<&Arc<CancelToken>>,
    provider: &ProviderKind,
    channel: u64,
    token_hash: &str,
    reason: &str,
) -> Result<(), HostedNotSent> {
    if !current.is_some_and(|current| Arc::ptr_eq(current, token)) {
        return Err(HostedNotSent::Generation);
    }
    hosted_command_eligible(token, provider, channel, token_hash, reason)?;
    let state = token
        .hosted_interrupt_state()
        .ok_or(HostedNotSent::Pending)?;
    if state.user_stop.swap(true, Ordering::AcqRel) {
        return Err(HostedNotSent::Duplicate);
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub async fn hosted_command_stop(
    shared: &Arc<crate::services::chat::SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    token: &Arc<CancelToken>,
    reason: &str,
) -> Option<HostedStop> {
    let until = super::codex_stop_verdict::command_deadline(provider);
    hosted_command_stop_on_row(shared, provider, channel, token, reason, None, until).await
}

pub(super) async fn hosted_command_stop_on_row(
    shared: &Arc<crate::services::chat::SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    token: &Arc<CancelToken>,
    reason: &str,
    expected: Option<&AgentHostedStop>,
    until: Option<Instant>,
) -> Option<HostedStop> {
    if let Err(refusal) =
        hosted_command_eligible(token, provider, channel.get(), &shared.token_hash, reason)
    {
        let stop = HostedStop::Refused(refusal);
        log_stop(channel, provider, token, reason, stop);
        return Some(stop);
    }
    let settle = async |pending| {
        if shared
            .native_effects()
            .settle_idle_stop(channel, token)
            .await
        {
            HostedStop::Settled
        } else {
            pending
        }
    };
    let claim = match control::begin(
        shared.restart.native_channel_owners.get(),
        channel.get(),
        ControlTurn::Live(token),
        NativeControlKind::Stop,
        || shared.mailbox_peek(channel),
    )
    .await
    {
        Ok(Authority::Ordinary) => None,
        Ok(Authority::Settled(..)) if !token.cancelled.load(Ordering::Acquire) => {
            return None;
        }
        Ok(Authority::AlreadyRequested | Authority::Settled(..)) => {
            return Some(settle(HostedStop::AlreadyRequested).await);
        }
        Ok(Authority::Claimed(claim)) => Some(claim),
        Err(detail) => {
            tracing::debug!(channel_id = channel.get(), %detail, "native stop authority held");
            return Some(HostedStop::Refused(detail.into()));
        }
    };
    if let (Some(claim), Some(state)) = (&claim, token.hosted_interrupt_state()) {
        let release = release_unanswered(shared, channel, claim.attempt().clone());
        let _ = state.release_unanswered.set(release);
    }
    let mailbox = shared.mailbox(channel);
    let admitted = mailbox
        .admit_hosted_user_stop_if_current(token.clone(), reason.to_string())
        .await;
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if admitted.token.is_some() && !admitted.already_stopping {
        test_hooks::reached(test_hooks::Cut::IntentRecorded, None);
        test_hooks::after_hosted_intent().await;
    }
    let stop = match admitted.token {
        None => HostedStop::Refused(HostedNotSent::Generation),
        Some(_) if admitted.already_stopping => HostedStop::AlreadyRequested,
        Some(token) => HostedStop::Requested(match shared.pg_pool.as_ref() {
            Some(pool) => match interrupt_hosted_on_row(pool, &token, provider, expected, until)
                .await
            {
                delivery if retries(provider, delivery) => {
                    #[cfg(all(any(test, feature = "test-support"), unix))]
                    test_hooks::before_late_stop().await;
                    let retried =
                        late_stop(shared, pool, &token, provider, channel, expected, until).await;
                    if retried == HostedDelivery::NotSent(HostedNotSent::Pending) {
                        delivery
                    } else {
                        retried
                    }
                }
                delivery => delivery,
            },
            None => HostedDelivery::NotSent(HostedNotSent::Pending),
        }),
    };
    if let Some(claim) = claim {
        let result = if matches!(
            &stop,
            HostedStop::Requested(HostedDelivery::Sent | HostedDelivery::CommandsStopped(_))
        ) {
            NativeControlResult::InterruptAccepted
        } else {
            NativeControlResult::Unconfirmed
        };
        if let Err(detail) = claim.record(result).await {
            tracing::debug!(channel_id = channel.get(), %detail, "native stop confirmation held");
        }
    }
    let stop = match stop {
        HostedStop::AlreadyRequested
        | HostedStop::Requested(HostedDelivery::NotSent(HostedNotSent::Idle)) => settle(stop).await,
        other => other,
    };
    log_stop(channel, provider, token, reason, stop);
    Some(stop)
}

fn log_stop(
    channel: crate::domain::ids::ChannelId,
    provider: &ProviderKind,
    token: &CancelToken,
    reason: &str,
    stop: HostedStop,
) {
    let observed = stop.observation();
    let owner = token.hosted_interrupt_state();
    tracing::info!(
        event = "hosted_stop_result",
        channel_id = channel.get(),
        provider = provider.as_str(),
        logical = owner.as_ref().map(|state| state.owner.logical_key.as_str()),
        turn_nonce = token.turn_nonce(),
        runtime_generation = token.claude_interrupt_generation(),
        intent = observed.intent,
        delivery = observed.delivery,
        reason = observed.reason,
        settlement = observed.settlement,
        terminal_confirmed = stop == HostedStop::Settled,
        surface = reason,
        "hosted user stop"
    );
}

async fn late_stop(
    shared: &Arc<crate::services::chat::SharedData>,
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    expected: Option<&AgentHostedStop>,
    until: Option<Instant>,
) -> HostedDelivery {
    let Some(state) = token.hosted_interrupt_state() else {
        return HostedDelivery::NotSent(HostedNotSent::Pending);
    };
    let run = LateRun {
        data: Arc::downgrade(shared),
        actor: Arc::downgrade(token),
        pool: pool.clone(),
        provider: provider.clone(),
        channel,
        expected: expected.cloned(),
        until,
        handle: tokio::runtime::Handle::current(),
        #[cfg(any(test, feature = "test-support"))]
        enabled: crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE
            .with(std::cell::Cell::get),
    };
    if state.arm_late_stop(run.clone().into_stop()) {
        return HostedDelivery::NotSent(HostedNotSent::Pending);
    }
    run.attempt(shared, token)
        .await
        .unwrap_or(HostedDelivery::NotSent(HostedNotSent::Generation))
}

fn retries(provider: &ProviderKind, delivery: HostedDelivery) -> bool {
    use HostedNotSent::*;
    match delivery {
        HostedDelivery::NotSent(Pending | Unobserved) => true,
        HostedDelivery::NotSent(Idle) => *provider == ProviderKind::Claude,
        _ => false,
    }
}

#[derive(Clone)]
struct LateRun {
    data: std::sync::Weak<crate::services::chat::SharedData>,
    actor: std::sync::Weak<CancelToken>,
    pool: sqlx::PgPool,
    provider: ProviderKind,
    channel: crate::domain::ids::ChannelId,
    expected: Option<AgentHostedStop>,
    until: Option<Instant>,
    handle: tokio::runtime::Handle,
    #[cfg(any(test, feature = "test-support"))]
    enabled: Option<bool>,
}

impl LateRun {
    async fn attempt(
        &self,
        shared: &crate::services::chat::SharedData,
        token: &Arc<CancelToken>,
    ) -> Option<HostedDelivery> {
        let mailbox = shared.mailbox_peek(self.channel)?;
        let state = token.hosted_interrupt_state()?;
        loop {
            let after = state.seen_progress()?;
            let current = mailbox.cancel_token().await.ok()??;
            if !Arc::ptr_eq(&current, token) || token.is_completion_cleanup() {
                return None;
            }
            let expected = self.expected.as_ref();
            let delivery =
                interrupt_hosted_on_row(&self.pool, token, &self.provider, expected, self.until)
                    .await;
            if !retries(&self.provider, delivery)
                || state.retry_late_stop(self.clone().into_stop(), after)
            {
                return Some(delivery);
            }
        }
    }

    fn into_stop(self) -> LateStop {
        Box::new(move || {
            let (Some(shared), Some(token)) = (self.data.upgrade(), self.actor.upgrade()) else {
                return;
            };
            #[cfg(any(test, feature = "test-support"))]
            let previous =
                crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE
                    .replace(self.enabled);
            let attempt = self.attempt(&shared, &token);
            let delivery = self.handle.block_on(attempt);
            if delivery == Some(HostedDelivery::NotSent(HostedNotSent::Idle)) {
                let ports = shared.native_effects();
                self.handle
                    .block_on(ports.settle_idle_stop(self.channel, &token));
            }
            #[cfg(any(test, feature = "test-support"))]
            crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE
                .set(previous);
            tracing::info!(
                channel_id = self.channel.get(),
                ?delivery,
                "hosted late user stop"
            );
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn interrupt_hosted(
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
) -> HostedDelivery {
    interrupt_hosted_on_row(pool, token, provider, None, None).await
}

async fn interrupt_hosted_on_row(
    pool: &sqlx::PgPool,
    token: &Arc<CancelToken>,
    provider: &ProviderKind,
    expected: Option<&AgentHostedStop>,
    until: Option<Instant>,
) -> HostedDelivery {
    use HostedNotSent::*;
    if !hosted_stop_settlement_available() {
        return HostedDelivery::NotSent(SettlementUnavailable);
    }
    if !session_cancel_enabled() {
        return HostedDelivery::NotSent(SwitchOff);
    }
    let Some(state) = token.hosted_interrupt_state() else {
        return HostedDelivery::NotSent(Pending);
    };
    let Some(channel) = state.owner.channel_id.parse::<u64>().ok() else {
        return HostedDelivery::NotSent(Identity);
    };
    if !state.user_stop.load(Ordering::Acquire) {
        return HostedDelivery::NotSent(NotAdmitted);
    }
    if !holder(channel) {
        return HostedDelivery::NotSent(Holder);
    }
    let owner = &state.owner;
    if owner.provider != provider.as_str()
        || token.tmux_session_name().as_deref() != Some(&owner.logical_key)
    {
        return HostedDelivery::NotSent(Identity);
    }
    if !hosted_marked(&owner.logical_key) {
        return HostedDelivery::NotSent(Pending);
    }
    let HostedLookup::Found(found) = crate::services::claude::hosted_turn::load(pool, owner).await
    else {
        return HostedDelivery::NotSent(Pending);
    };
    if let Some(expected) = expected
        && (!expected.matches(&found) || !expected.still_assigned(pool).await)
    {
        return HostedDelivery::NotSent(Identity);
    }
    let HostedRecord::Known(record) = found.record else {
        return HostedDelivery::NotSent(Pending);
    };
    if record.state != HostedState::Bound || record.owner != *owner {
        return HostedDelivery::NotSent(Pending);
    }
    let Some(target) = hosted_run::of(&record) else {
        return HostedDelivery::NotSent(Pending);
    };
    if !holder(channel) {
        return HostedDelivery::NotSent(Holder);
    }
    let (token, provider) = (token.clone(), provider.clone());
    #[cfg(any(test, feature = "test-support"))]
    let binding_root = crate::services::tui_prompt_dedupe::binding_events::test_root();
    let enabled = session_cancel_enabled();
    if !enabled {
        return HostedDelivery::NotSent(SwitchOff);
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
        crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE
            .set(Some(enabled));
        let result = deliver(
            &token,
            &provider,
            target,
            channel,
            &record.execution_nonce,
            &writer_attempted,
            until,
        );
        #[cfg(any(test, feature = "test-support"))]
        crate::services::provider::cancel_token_claude_interrupt::HOSTED_CANCEL_OVERRIDE.set(None);
        result
    })
    .await
    .unwrap_or_else(|_| match attempted.load(Ordering::Acquire) {
        true => HostedDelivery::Indeterminate,
        false => HostedDelivery::NotSent(HostedNotSent::Gate),
    })
}

fn sent_to_claude(
    state: &Arc<crate::services::provider::cancel_token_claude_interrupt::HostedInterruptState>,
    target: Box<dyn HostedRun>,
    logical: &str,
    transcript: &str,
) {
    use crate::services::claude::hosted_stop_restored::spawn;
    let _ = state.stop_sent.set(std::time::Instant::now());
    if let Some(submitted_at) = state.turn_start.get().and_then(|start| start.submitted_at) {
        let (logical, transcript) = (logical.to_owned(), transcript.to_owned());
        let state = state.clone();
        spawn(target, logical, transcript, submitted_at, move || {
            if let Some(release) = state.release_unanswered.get() {
                release();
            }
        });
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
    target: Box<dyn HostedRun>,
    channel: u64,
    nonce: &str,
    attempted: &AtomicBool,
    until: Option<Instant>,
) -> HostedDelivery {
    use HostedNotSent::*;
    let unread = std::cell::Cell::new("");
    let attempt = || -> Result<HostedDelivery, HostedNotSent> {
        let held = || holder(channel);
        let state = token.hosted_interrupt_state().ok_or(Pending)?;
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
                    return Err(HostedNotSent::Unobserved);
                }
                None
            }
        };
        if *provider == ProviderKind::Claude
            && let Some(id) = state.seen_turn_id()
        {
            match &identity {
                Some(TurnIdentity::Claude(turn)) if turn.is_prompt(&id) => {}
                None => return Err(Unobserved),
                _ => return Err(Identity),
            }
        }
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
        let wait = target.cancel_wait();
        let started = Instant::now();
        let remaining = || wait.saturating_sub(started.elapsed());
        let write = || {
            let submission = state.submission.lock().unwrap_or_else(|e| e.into_inner());
            if submission.submission == HostedSubmission::Unsubmitted {
                return Err(Pending);
            }
            if !held() {
                return Err(Holder);
            }
            let observe = || {
                let reported = target.reported();
                ForegroundEvidence::observe(logical, &binding.output_path, Some(nonce), reported)
            };
            let foreground = (*provider == ProviderKind::Claude).then(observe);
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
                    turn.recheck(nonce, &*target)?;
                }
                _ => return Err(NotAdmitted),
            }
            if !target.pin_cancel(remaining()) {
                return Err(Gate);
            }
            if !source_current()
                || (!matches!(provider, ProviderKind::Codex) && !identity_current())
                || foreground
                    .as_ref()
                    .is_some_and(|evidence| !evidence.still_active(&observe()))
            {
                target.drop_pin();
                return Err(Identity);
            }
            let turn = if let Some(TurnIdentity::Codex(turn)) = &identity {
                #[cfg(all(any(test, feature = "test-support"), unix))]
                if let Some(action) = test_hooks::AFTER_CODEX_PIN.lock().unwrap().take() {
                    action();
                }
                let now = turn
                    .recheck(nonce, &*target)
                    .inspect_err(|_| target.drop_pin())?;
                if !source_current() {
                    target.drop_pin();
                    return Err(Identity);
                }
                Some(now)
            } else {
                None
            };
            if !held() {
                target.drop_pin();
                return Err(Holder);
            }
            if !session_cancel_enabled() {
                target.drop_pin();
                return Err(SwitchOff);
            }
            attempted.store(true, Ordering::Release);
            let current = || held() && source_current();
            let result = match interrupt(&*target, channel, turn.as_ref(), until, current) {
                HostedDelivery::NotSent(why) => Err(why),
                delivery => Ok(delivery),
            };
            if result == Ok(HostedDelivery::Sent) && *provider == ProviderKind::Claude {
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
                wait_with_composer_mutation_lock(logical, remaining(), write).ok_or(Gate)?
            }
            _ => Err(NotAdmitted),
        }
    };
    let result = attempt();
    if result == Err(Unobserved) {
        tracing::info!(
            event = "hosted_stop_unobserved",
            channel_id = channel,
            provider = provider.as_str(),
            unread = unread.get(),
            "hosted user stop left unobserved"
        );
    }
    result.unwrap_or_else(HostedDelivery::NotSent)
}
