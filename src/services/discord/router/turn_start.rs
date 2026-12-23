use super::super::*;
use crate::services::discord::session_runtime::load_session_runtime_state;
use crate::services::observability::turn_lifecycle::{
    SessionStrategyDetails, TurnEvent, TurnLifecycleEmit, emit_turn_lifecycle,
    provider_session_fingerprint,
};
use crate::services::turn_orchestrator::TurnAdmissionOrder;
use poise::serenity_prelude::{ChannelId, MessageId};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(crate) use crate::services::turn_orchestrator::{
    HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeadlessTurnReservation {
    pub(super) user_msg_id: MessageId,
    /// How the start claims the mailbox: at once, or behind input queued or reserved before it.
    admission: TurnAdmissionOrder,
    pub(super) http_input: bool,
    pub(super) preserve_prompt_whitespace: bool,
}

impl HeadlessTurnReservation {
    pub(in crate::services::discord) fn http_start(self) -> Self {
        Self {
            http_input: true,
            ..self.behind_queue()
        }
    }

    pub(in crate::services::discord) fn preserving_prompt_whitespace(self) -> Self {
        Self {
            preserve_prompt_whitespace: true,
            ..self
        }
    }

    pub(in crate::services::discord) fn for_input(
        self,
        channel: ChannelId,
        source: Option<&str>,
        metadata: Option<&serde_json::Value>,
    ) -> Self {
        use crate::services::discord::queue_io::input_owner::origin::InputOrigin;
        match InputOrigin::stable_identity(channel.get(), source, metadata) {
            Some((message, _)) => Self {
                user_msg_id: MessageId::new(message),
                ..self
            },
            None => self,
        }
    }

    /// The start waits behind queued input, a dequeued head and an injection reservation.
    pub(in crate::services::discord) fn behind_queue(self) -> Self {
        let admission = TurnAdmissionOrder::BehindQueue;
        Self { admission, ..self }
    }

    pub(in crate::services::discord) fn turn_id(&self, channel_id: ChannelId) -> String {
        discord_turn_id(channel_id, self.user_msg_id)
    }

    pub(in crate::services::discord) fn user_msg_id(&self) -> MessageId {
        self.user_msg_id
    }
}

pub(super) fn discord_turn_id(channel_id: ChannelId, user_msg_id: MessageId) -> String {
    crate::db::turns::discord_turn_id(channel_id.get(), user_msg_id.get())
}

#[cfg(test)]
pub(super) const HEADLESS_TURN_MESSAGE_ID_BASE: u64 = 9_100_000_000_000_000_000;
#[cfg(not(test))]
const HEADLESS_TURN_MESSAGE_ID_BASE: u64 = 9_100_000_000_000_000_000;
const HEADLESS_TURN_MESSAGE_ID_EPOCH_MILLIS: u64 = 1_700_000_000_000;
const HEADLESS_TURN_MESSAGE_IDS_PER_MILLI: u64 = 1_024;

fn next_headless_turn_message_id() -> MessageId {
    static HEADLESS_TURN_MESSAGE_ID_SEQ: AtomicU64 = AtomicU64::new(0);
    ensure_headless_turn_message_id_seeded(&HEADLESS_TURN_MESSAGE_ID_SEQ);
    MessageId::new(HEADLESS_TURN_MESSAGE_ID_SEQ.fetch_add(1, Ordering::Relaxed))
}

fn ensure_headless_turn_message_id_seeded(sequence: &AtomicU64) {
    if sequence.load(Ordering::Acquire) != 0 {
        return;
    }
    let _ = sequence.compare_exchange(
        0,
        headless_turn_message_id_seed(current_unix_millis(), std::process::id()),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().try_into().unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
pub(super) fn headless_turn_message_id_seed(now_millis: u64, process_id: u32) -> u64 {
    headless_turn_message_id_seed_impl(now_millis, process_id)
}

#[cfg(not(test))]
fn headless_turn_message_id_seed(now_millis: u64, process_id: u32) -> u64 {
    headless_turn_message_id_seed_impl(now_millis, process_id)
}

fn headless_turn_message_id_seed_impl(now_millis: u64, process_id: u32) -> u64 {
    let max_elapsed_millis =
        (u64::MAX - HEADLESS_TURN_MESSAGE_ID_BASE - (HEADLESS_TURN_MESSAGE_IDS_PER_MILLI - 1))
            / HEADLESS_TURN_MESSAGE_IDS_PER_MILLI;
    let elapsed_millis = now_millis
        .saturating_sub(HEADLESS_TURN_MESSAGE_ID_EPOCH_MILLIS)
        .min(max_elapsed_millis);
    HEADLESS_TURN_MESSAGE_ID_BASE
        + (elapsed_millis * HEADLESS_TURN_MESSAGE_IDS_PER_MILLI)
        + (u64::from(process_id) % HEADLESS_TURN_MESSAGE_IDS_PER_MILLI)
}

/// The reservation of an owner front's start: its turn is the one its original was admitted as.
pub(in crate::services::discord) fn owner_headless_turn(
    message: MessageId,
) -> HeadlessTurnReservation {
    let admission = TurnAdmissionOrder::BehindQueue;
    HeadlessTurnReservation {
        user_msg_id: message,
        admission,
        http_input: false,
        preserve_prompt_whitespace: false,
    }
}

pub(in crate::services::discord) fn reserve_headless_turn() -> HeadlessTurnReservation {
    HeadlessTurnReservation {
        user_msg_id: next_headless_turn_message_id(),
        admission: TurnAdmissionOrder::Immediate,
        http_input: false,
        preserve_prompt_whitespace: false,
    }
}

#[derive(Debug)]
pub(in crate::services::discord) enum ClaimBusy {
    Transition(u64),
    Mailbox(u64),
}

impl From<ClaimBusy> for HeadlessTurnStartError {
    fn from(busy: ClaimBusy) -> Self {
        Self::Conflict(match busy {
            ClaimBusy::Transition(channel) => {
                let wait = super::super::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT
                    .as_secs();
                format!("session transition stayed busy for {wait} seconds on channel {channel}")
            }
            ClaimBusy::Mailbox(channel) => format!("agent mailbox is busy for channel {channel}"),
        })
    }
}

/// Waits out the channel's session transition, then claims the mailbox slot for a reserved
/// headless turn in the reservation's admission order, or as the owner's granted `front`; the
/// guard is held until the start ends.
pub(in crate::services::discord) async fn claim_reserved_headless_turn(
    shared: &SharedData,
    channel_id: ChannelId,
    request_owner: UserId,
    reservation: &HeadlessTurnReservation,
    front: Option<crate::services::turn_orchestrator::OwnerFront>,
) -> Result<(tokio::sync::OwnedMutexGuard<()>, Arc<CancelToken>), ClaimBusy> {
    let channel = channel_id.get();
    let transition = shared
        .session_transition_locks
        .acquire(channel_id)
        .await
        .map_err(|_| ClaimBusy::Transition(channel))?;
    let cancel_token = Arc::new(CancelToken::new());
    cancel_token.native_stop.first_key().arm();
    let (token, message) = (cancel_token.clone(), reservation.user_msg_id);
    let started = match reservation.admission {
        TurnAdmissionOrder::Immediate if front.is_none() => {
            let start = super::super::mailbox_try_start_turn;
            start(shared, channel_id, token, request_owner, message).await
        }
        _ => {
            let start = super::super::queue_io::mailbox_try_start_turn_behind_queue;
            start(shared, channel_id, token, request_owner, message, front).await
        }
    };
    if !started {
        return Err(ClaimBusy::Mailbox(channel));
    }
    Ok((transition, cancel_token))
}

// idle/턴수와 무관하게 resume id를 보존한다. 명시적 초기화는 !clear 또는 /clear로 한다.

type PlannedSessionSelection = (Option<String>, &'static str, Option<usize>);

#[allow(clippy::too_many_arguments)]
pub(super) async fn emit_planned_session_strategy(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    turn_id: &str,
    session_key: Option<&str>,
    dispatch_id: Option<&str>,
    ((selection, token), host, provider, logical): (
        (
            &PlannedSessionSelection,
            &crate::services::provider::CancelToken,
        ),
        &crate::services::turn_host::TurnHost,
        &ProviderKind,
        Option<&str>,
    ),
) {
    use crate::services::turn_host::{ExecutionMode, TurnHost, session_start_is_cold};
    let mode = ExecutionMode::for_request(provider, channel_id.get(), logical);
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    let awaits_proof = matches!(host, TurnHost::Herdr(_) | TurnHost::Refused(_));
    let planned_fresh = (selection.0.is_none() && selection.2.is_some())
        .then(|| session_strategy_lifecycle_event(None, selection.1, selection.2));
    if awaits_proof && (planned_fresh.is_some() || *provider == ProviderKind::Antigravity) {
        let pool = pool.clone();
        let turn = turn_id.to_owned();
        let key = session_key.map(str::to_owned);
        let dispatch = dispatch_id.map(str::to_owned);
        let runtime = tokio::runtime::Handle::current();
        crate::services::provider::session_prompt::on_fresh_launch_with_recovery(
            token,
            move |_, recovery_pairs| {
                let Some(event) = recovery_pairs
                    .map(|pairs| {
                        session_strategy_lifecycle_event(None, "resume_failed", Some(pairs))
                    })
                    .or(planned_fresh)
                else {
                    return;
                };
                runtime.spawn(async move {
                    emit_session_strategy_lifecycle(
                        &pool,
                        channel_id,
                        &turn,
                        key.as_deref(),
                        dispatch.as_deref(),
                        event,
                    )
                    .await;
                });
            },
        );
    }
    let Some(event) = planned_session_strategy_event(
        awaits_proof,
        selection.0.as_deref(),
        selection.1,
        selection.2,
    ) else {
        return;
    };
    if let TurnEvent::SessionResumed(details) = &event
        && details.reason != "db_provider_session_restored"
        && !session_start_is_cold(pool, provider, channel_id.get(), session_key, mode).await
    {
        return;
    }
    emit_session_strategy_lifecycle(pool, channel_id, turn_id, session_key, dispatch_id, event)
        .await;
}

async fn emit_session_strategy_lifecycle(
    pool: &sqlx::PgPool,
    channel_id: ChannelId,
    turn_id: &str,
    session_key: Option<&str>,
    dispatch_id: Option<&str>,
    event: TurnEvent,
) {
    let summary = match &event {
        TurnEvent::SessionResumed(details) => format!(
            "selected resumed provider session strategy: {}",
            details.reason
        ),
        TurnEvent::SessionFresh(details) => format!(
            "selected fresh provider session strategy: {}",
            details.reason
        ),
        _ => return,
    };
    let mut emit = TurnLifecycleEmit::new(
        turn_id.to_string(),
        channel_id.get().to_string(),
        event,
        summary,
    );
    if let Some(session_key) = session_key.map(str::trim).filter(|value| !value.is_empty()) {
        emit = emit.session_key(session_key.to_string());
    }
    if let Some(dispatch_id) = dispatch_id.map(str::trim).filter(|value| !value.is_empty()) {
        emit = emit.dispatch_id(dispatch_id.to_string());
    }
    if let Err(error) = emit_turn_lifecycle(pool, emit).await {
        tracing::warn!(
            "failed to emit session strategy lifecycle event for turn {}: {error}",
            turn_id
        );
    }
}

pub(super) fn planned_session_strategy_event(
    awaits_proof: bool,
    provider_session_id: Option<&str>,
    reason: &'static str,
    recovery_message_count: Option<usize>,
) -> Option<TurnEvent> {
    if awaits_proof {
        return None;
    }
    let provider_session_id = provider_session_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let reason = match reason {
        "selector_loaded" => "db_provider_session_restored",
        _ => reason,
    };
    Some(session_strategy_lifecycle_event(
        provider_session_id,
        reason,
        recovery_message_count,
    ))
}

pub(super) fn session_strategy_lifecycle_event(
    provider_session_id: Option<&str>,
    reason: &'static str,
    recovery_message_count: Option<usize>,
) -> TurnEvent {
    if let Some(provider_session_id) = provider_session_id {
        TurnEvent::SessionResumed(SessionStrategyDetails::resumed(reason, provider_session_id))
    } else {
        let details = match recovery_message_count.filter(|&count| count > 0) {
            Some(count) => SessionStrategyDetails::fresh_with_recovery(reason, count),
            None => SessionStrategyDetails::fresh(reason),
        };
        TurnEvent::SessionFresh(details)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn log_session_strategy_diagnostic(
    channel_id: ChannelId,
    provider: &ProviderKind,
    dispatch_profile: DispatchProfile,
    session_strategy_reason: &str,
    provider_session_id: Option<&str>,
    adk_session_key: Option<&str>,
    tmux_session_name: Option<&str>,
    memento_context_loaded: bool,
) {
    let provider_session = provider_session_id
        .map(provider_session_fingerprint)
        .unwrap_or_else(|| "none".to_string());
    let tmux_label = tmux_session_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("-");
    crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Strategy);
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] [session-strategy] channel={} provider={} dispatch={} reason={} provider_session_fp={} adk_key_present={} logical={} memento_context_loaded={}",
        channel_id.get(),
        provider.as_str(),
        super::response_format::dispatch_profile_label(dispatch_profile),
        session_strategy_reason,
        provider_session,
        adk_session_key.is_some(),
        tmux_label,
        memento_context_loaded
    );
}

pub(super) async fn refresh_session_strategy_after_pending_reset(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    session_id: &mut Option<String>,
    memento_context_loaded: &mut bool,
    session_strategy_reason: &mut &'static str,
) {
    let refreshed = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .map(|session| (session.session_id.clone(), session.memento_context_loaded))
    };
    if let Some((refreshed_session_id, refreshed_memento_context_loaded)) = refreshed {
        if session_id.is_some() && refreshed_session_id.is_none() {
            *session_strategy_reason = "explicit_provider_reset";
        }
        *session_id = refreshed_session_id;
        *memento_context_loaded = refreshed_memento_context_loaded;
    }
}

pub(crate) struct IntakeRuntimeTransition {
    pub(crate) state: (Option<String>, bool, String),
    pub(crate) recovered_fresh: bool,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl IntakeRuntimeTransition {
    pub(in crate::services::discord) fn session_was_cleared(&self, taken_cleared: bool) -> bool {
        taken_cleared || self.recovered_fresh
    }

    /// The held channel lock, lent to a recovery that must not block its own intake.
    pub(in crate::services::discord) fn guard(&self) -> &tokio::sync::OwnedMutexGuard<()> {
        &self._guard
    }

    pub(crate) async fn complete_mailbox_claim<T>(self, claim: impl Future<Output = T>) -> T {
        let output = claim.await;
        drop(self);
        output
    }
}

async fn intake_runtime_transition_with_guard(
    shared: &Arc<SharedData>,
    effective_channel_id: ChannelId,
    fallback_state: (Option<String>, bool, String),
    guard: tokio::sync::OwnedMutexGuard<()>,
) -> IntakeRuntimeTransition {
    let mut data = shared.core.lock().await;
    let state = load_session_runtime_state(&mut data.sessions, effective_channel_id)
        .unwrap_or(fallback_state);
    IntakeRuntimeTransition {
        state,
        recovered_fresh: false,
        _guard: guard,
    }
}

pub(crate) async fn try_intake_runtime_transition_after_redirect(
    shared: &Arc<SharedData>,
    effective_channel_id: ChannelId,
    fallback_state: (Option<String>, bool, String),
) -> Result<IntakeRuntimeTransition, super::super::session_transition::SessionTransitionBusy> {
    let guard = shared
        .session_transition_locks
        .lock(effective_channel_id)
        .try_lock_owned()
        .map_err(|_| super::super::session_transition::SessionTransitionBusy)?;
    Ok(
        intake_runtime_transition_with_guard(shared, effective_channel_id, fallback_state, guard)
            .await,
    )
}
