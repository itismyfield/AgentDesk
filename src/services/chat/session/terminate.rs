#[path = "terminate/authority.rs"]
mod authority;
pub(super) use authority::guard_child_close;
#[path = "terminate/http_force.rs"]
pub mod http_force;
#[path = "terminate/idle_cleanup.rs"]
mod idle_cleanup;
#[path = "terminate/never_started.rs"]
mod never_started;
#[path = "terminate/restart_recovery.rs"]
pub mod restart_recovery;
#[path = "terminate/retired_recovery.rs"]
pub mod retired_recovery;
#[path = "terminate/retired_wake.rs"]
mod retired_wake;

use crate::config::session_hosts::local_node;
pub use crate::services::turn_orchestrator::RetiredExclusion;
use adk_runtime::services::session_host::operation_policy::terminate_enabled;
pub use never_started::{NeverStartedTerminate, terminate_never_started};

use super::finish::{TurnKey, settle_rowless};
use super::status::HealthRegistry;
use super::{ChannelId, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedRecord, HostedState,
};
use crate::domain::provider::ProviderKind;
use crate::services::claude::hosted_turn::{HoldRelease, release_hold};
use crate::services::provider::CancelToken;
use crate::services::termination_audit::host_terminate::CloseAuthority;
use crate::services::turn_orchestrator::native_settlement::{AttemptId, OriginalGroup};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxSnapshot, MailboxUnreachable,
};
use adk_runtime::services::session_host::EXTERNAL_OWNED;
use adk_runtime::services::session_host::TerminationFence;
use adk_runtime::services::session_host::host_action_gate::hold_bound_capture::IdleCleanupRefusal;
use adk_runtime::services::session_host::idle_cleanup::HostedIdleGuard;
use adk_runtime::services::session_host::registry::{
    CoreExecution, NotEnded, execution_ended, execution_host,
};
use futures::FutureExt;
use sqlx::PgPool;
use std::sync::Arc;

pub struct OperatorTerminate {
    pub session_key: String,
    pub execution_nonce: String,
}

type Postlude = Box<
    dyn FnOnce(RetiredExclusion) -> futures::future::BoxFuture<'static, TerminationResult> + Send,
>;
pub struct ExplicitTerminate {
    request: OperatorTerminate,
    after: Option<Postlude>,
    proof: ExplicitProof,
}
#[derive(PartialEq, Eq)]
enum ExplicitProof {
    Recorded,
    Postlude,
    Clear,
    ConfirmClear,
    Idle(HostedIdleGuard),
}
impl From<OperatorTerminate> for ExplicitTerminate {
    fn from(request: OperatorTerminate) -> Self {
        Self {
            request,
            after: None,
            proof: ExplicitProof::Recorded,
        }
    }
}
impl OperatorTerminate {
    pub fn for_idle_cleanup(self, guard: HostedIdleGuard, pool: PgPool) -> ExplicitTerminate {
        let check = guard.clone();
        let mut request = self.after_retire(move |held| async move {
            let disconnected = check.disconnected(&pool).await;
            drop(held);
            if disconnected {
                TerminationResult::Retired
            } else {
                TerminationResult::Indeterminate("retired idle session changed".into())
            }
        });
        request.proof = ExplicitProof::Idle(guard);
        request
    }

    pub fn after_retire<F, Fut>(self, after: F) -> ExplicitTerminate
    where
        F: FnOnce(RetiredExclusion) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = TerminationResult> + Send + 'static,
    {
        ExplicitTerminate {
            request: self,
            after: Some(Box::new(move |held| after(held).boxed())),
            proof: ExplicitProof::Postlude,
        }
    }
}
impl ExplicitTerminate {
    pub fn confirm_clear(mut self) -> Self {
        self.proof = ExplicitProof::ConfirmClear;
        self
    }

    pub fn for_clear(mut self) -> Self {
        self.proof = ExplicitProof::Clear;
        self
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum TerminationResult {
    Disabled,
    Refused(String),
    ProviderSurvivedClose,
    Indeterminate(String),
    Retired,
}

impl TerminationResult {
    pub fn outcome(&self) -> (&'static str, String) {
        match self {
            Self::Disabled => ("disabled", "terminate disabled".into()),
            Self::Refused(why) => ("refused", why.clone()),
            Self::Indeterminate(why) => ("indeterminate", why.clone()),
            Self::ProviderSurvivedClose => (
                "provider_survived_close",
                "the provider outlived the close".into(),
            ),
            Self::Retired => ("retired", "retired".into()),
        }
    }
}

struct UnsentClose(Option<Arc<TerminationFence>>);
impl UnsentClose {
    fn disarm(mut self) {
        self.0 = None;
    }
}
impl Drop for UnsentClose {
    fn drop(&mut self) {
        if let Some(fence) = self.0.take() {
            fence.reopen();
        }
    }
}
pub struct CapturedTurn {
    key: TurnKey,
    pub(super) token: Arc<CancelToken>,
    mailbox: ChannelMailboxHandle,
}
impl CapturedTurn {
    pub fn nonce(&self) -> Option<&str> {
        self.token.turn_nonce()
    }

    fn matches(&self, snapshot: &ChannelMailboxSnapshot) -> bool {
        snapshot
            .cancel_token
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &self.token))
            && snapshot.active_turn_nonce.as_deref() == self.nonce()
            && snapshot.active_user_message_id.map(|id| id.get()) == Some(self.key.user_msg_id)
    }
}

async fn same_turn(turn: Option<&CapturedTurn>, actor: Option<&ChannelMailboxHandle>) -> bool {
    match (turn, actor) {
        (None, None) => true,
        (None, Some(now)) => matches!(now.cancel_token().await, Ok(None)),
        (Some(turn), Some(now)) => {
            now.same_actor(&turn.mailbox)
                && now
                    .try_snapshot()
                    .await
                    .is_ok_and(|state| turn.matches(&state))
        }
        (Some(_), None) => false,
    }
}
fn recorded_turn_open(channel: ChannelId, id: u64, nonce: &str) -> bool {
    let (Some(root), Ok(nonce)) = (crate::config::runtime_root(), uuid::Uuid::parse_str(nonce))
    else {
        return false;
    };
    crate::services::chat::agy_delivery::unfinished(&root, channel.get()).is_ok_and(|turns| {
        turns
            .iter()
            .any(|turn| turn.lease.key.id.get() == id && turn.lease.key.nonce == nonce)
    })
}

pub async fn capture_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<CapturedTurn>, String> {
    let Some(mailbox) = shared.mailbox_peek(channel) else {
        return Ok(None);
    };
    let state = mailbox
        .try_snapshot()
        .await
        .map_err(|MailboxUnreachable| "mailbox unreadable")?;
    let Some(token) = state.cancel_token else {
        return Ok(None);
    };
    let id = state
        .active_user_message_id
        .ok_or("active turn has no message identity")?
        .get();
    let nonce = state
        .active_turn_nonce
        .filter(|n| !n.is_empty())
        .ok_or("active turn has no nonce")?;
    if token.turn_nonce() != Some(nonce.as_str()) {
        return Err("active turn token differs".into());
    }
    if state.active_turn_kind.is_background() || matches!(provider, ProviderKind::Unsupported(_)) {
        return Err("unsupported active turn without a row".into());
    }
    let relayed = crate::services::session_host::surface_policy::uses_relay;
    if relayed(provider, channel.get()) && !recorded_turn_open(channel, id, &nonce) {
        return Err("active turn differs from delivery record".into());
    }
    Ok(Some(CapturedTurn {
        key: TurnKey::new(channel, id, shared.restart.current_generation)
            .with_episode_nonce(Some(&nonce)),
        token,
        mailbox,
    }))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionEnd {
    Ended,
    ProviderAlive,
    Unconfirmed,
}

pub(super) async fn ended_as(record: &HostedExecution) -> Result<&'static str, TerminationResult> {
    use TerminationResult::Indeterminate;
    match execution_ended(record).await {
        Ok(Some(true)) => Ok("session_ended"),
        Ok(Some(false)) => Err(TerminationResult::ProviderSurvivedClose),
        Ok(None) => Err(Indeterminate("no local endpoint".into())),
        _ => Err(Indeterminate("the session core reports no end".into())),
    }
}

pub async fn execution_end(record: HostedExecution) -> ExecutionEnd {
    match ended_as(&record).await {
        Ok(_) => ExecutionEnd::Ended,
        Err(TerminationResult::ProviderSurvivedClose) => ExecutionEnd::ProviderAlive,
        Err(_) => ExecutionEnd::Unconfirmed,
    }
}

async fn relay_ended(record: &HostedExecution) -> bool {
    use crate::services::chat::agy_delivery::autonomous;
    if let Ok(channel) = record.owner.channel_id.parse() {
        autonomous::stop_for(channel, &record.owner.provider).await;
    }
    let ended = crate::services::agy_acp::close_relay(record).await;
    ended.unwrap_or_else(|error| {
        tracing::warn!(nonce = %record.execution_nonce, %error, "recorded relay end unconfirmed");
        false
    })
}

async fn read_end(record: &HostedExecution) -> Result<bool, TerminationResult> {
    match execution_ended(record).await {
        Ok(Some(ended)) => Ok(ended),
        Ok(None) => Err(TerminationResult::Refused(
            "session host did not answer".into(),
        )),
        Err(_) => Err(TerminationResult::Indeterminate(
            "execution unavailable".into(),
        )),
    }
}

async fn end_target(
    (record, target): (&HostedExecution, Option<Box<CoreExecution>>),
    unsent: UnsentClose,
    ended: bool,
    observe_only: bool,
    idle: bool,
) -> Result<(), TerminationResult> {
    use TerminationResult::{Indeterminate, ProviderSurvivedClose, Refused};
    if record.is_recorded() {
        let closed = if observe_only {
            ended
        } else {
            relay_ended(record).await
        };
        if !closed {
            unsent.disarm();
            return Err(Indeterminate("the recorded relay still ends".into()));
        }
    }
    let Some(core) = target else {
        unsent.disarm();
        if !ended {
            let wait = adk_runtime::services::session_host::registry::wait_ended(record);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(6), wait).await;
        }
        return ended_as(record).await.map(|_| ());
    };
    let end: fn(&CoreExecution) -> Result<(), NotEnded> = match idle {
        _ if observe_only || ended => CoreExecution::end_left,
        true => |core| core.end_scoped(true),
        false => CoreExecution::end,
    };
    let ended = match tokio::task::spawn_blocking(move || end(&core)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(NotEnded::Refused(why))) => return Err(Refused(why)),
        Ok(Err(NotEnded::StillRuns)) => Err(ProviderSurvivedClose),
        Ok(Err(NotEnded::Unanswered)) => Err(Indeterminate("session host did not answer".into())),
        Err(error) => Err(Indeterminate(error.to_string())),
    };
    unsent.disarm();
    ended?;
    ended_as(record).await.map(|_| ())
}

const RETIRE_CAS_RETRIES: usize = 3;

pub async fn retire_confirmed(
    pool: &PgPool,
    row: &HostedObservation,
    record: &HostedExecution,
) -> Result<(), TerminationResult> {
    retire_observed(pool, row, record, false).await
}

async fn retire_observed(
    pool: &PgPool,
    row: &HostedObservation,
    record: &HostedExecution,
    defer_disconnect: bool,
) -> Result<(), TerminationResult> {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    let child_end = adk_runtime::services::tui_o::cutover::with_boot_channels(|boot| {
        boot?.pending_child_end(owner.channel_id.parse().ok()?)
    });
    let mut seen = row.clone();
    let mut retries = 0..RETIRE_CAS_RETRIES;
    let outcome = loop {
        let outcome = if defer_disconnect {
            hosted_execution::retire_before_disconnect_pg(pool, &seen, owner, nonce).await
        } else {
            hosted_execution::retire_pg(pool, &seen, owner, nonce).await
        };
        if outcome != Ok(HostedCasOutcome::Stale) || retries.next().is_none() {
            break outcome;
        }
        let Some(fresh) = seen.reread_live_pg(pool, owner, nonce).await else {
            break outcome;
        };
        seen = fresh;
    };
    match outcome {
        Ok(HostedCasOutcome::Written) => {
            if let Some(confirm) = child_end {
                confirm();
            }
            crate::services::hosted_launch::note_ended(owner);
            crate::services::tui_prompt_dedupe::withhold_hosted_execution(
                &record.owner.logical_key,
                Some(&record.execution_nonce),
            );
            Ok(())
        }
        Ok(HostedCasOutcome::Stale) => {
            Err(TerminationResult::Indeterminate("retire CAS stale".into()))
        }
        Err(e) => Err(TerminationResult::Indeterminate(format!(
            "retire CAS: {e:?}"
        ))),
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "terminate/terminate_hook_test_support.rs"]
mod terminate_hook_tests;
#[cfg(any(test, feature = "test-support"))]
use terminate_hook_tests::{
    AFTER_CAPTURE, AFTER_CLOSE, AFTER_FENCE, AFTER_SETTLEMENT, BEFORE_POSTLUDE, SETTLEMENT_WINDOW,
    run_probe,
};
#[cfg(any(test, feature = "test-support"))]
pub use terminate_hook_tests::{
    probe_after_capture, probe_after_close, probe_after_fence, probe_after_settlement,
    probe_before_postlude, probe_settlement_window,
};

async fn settle_and_release<E>(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    nonce: &str,
    turn: Option<CapturedTurn>,
    exclusion: E,
) -> Result<E, TerminationResult> {
    if release_hold(nonce) != HoldRelease::Released {
        return Err(TerminationResult::Indeterminate(
            "retired but hold release incomplete".into(),
        ));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&SETTLEMENT_WINDOW).await;
    let result = settle_captured(shared, provider, turn).await;
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_SETTLEMENT).await;
    match result {
        TerminationResult::Retired => Ok(exclusion),
        other => Err(other),
    }
}

pub async fn settle_captured(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    turn: Option<CapturedTurn>,
) -> TerminationResult {
    let Some(CapturedTurn {
        key,
        token,
        mailbox,
    }) = turn
    else {
        return TerminationResult::Retired;
    };
    #[cfg(unix)]
    if !matches!(shared.native_episode(key).await, Ok(None)) {
        return TerminationResult::Indeterminate(
            "retired native turn still owes owner settlement".into(),
        );
    }
    let outcome = tokio::spawn({
        let shared = shared.clone();
        let provider = provider.clone();
        let token = token.clone();
        async move { settle_rowless(&shared, &provider, key, token).await }
    })
    .await;
    if outcome.is_err() {
        tracing::error!(
            channel_id = key.channel_id.get(),
            user_msg_id = key.user_msg_id,
            "captured turn settlement task did not complete"
        );
    }
    if outcome.as_ref().is_ok_and(|(removed, _)| {
        removed
            .as_ref()
            .is_some_and(|removed| Arc::ptr_eq(removed, &token))
    }) {
        return TerminationResult::Retired;
    }
    match confirm_captured_released(shared, key.channel_id, &mailbox, &token).await {
        Ok(()) => TerminationResult::Retired,
        Err(why) => {
            let detail = outcome.ok().and_then(|(_, error)| error);
            TerminationResult::Indeterminate(match detail {
                Some(error) => format!("retired, hold released; {why}; {error}"),
                None => format!("retired, hold released; {why}"),
            })
        }
    }
}

async fn confirm_captured_released(
    shared: &SharedData,
    channel: ChannelId,
    mailbox: &ChannelMailboxHandle,
    token: &Arc<CancelToken>,
) -> Result<(), &'static str> {
    match mailbox.cancel_token().await {
        Err(MailboxUnreachable) => return Err("captured mailbox unreadable"),
        Ok(Some(active)) if Arc::ptr_eq(&active, token) => {
            return Err("captured turn still active");
        }
        Ok(_) => {}
    }
    match shared.mailbox_peek(channel) {
        Some(current) if current.same_actor(mailbox) => Ok(()),
        _ => Err("captured mailbox replaced"),
    }
}
pub async fn terminate_explicit_session(
    request: impl Into<ExplicitTerminate> + Send,
    shared: Arc<SharedData>,
    pool: &PgPool,
) -> TerminationResult {
    let ExplicitTerminate {
        request,
        after,
        proof,
    } = request.into();
    let resume_retired = !matches!(&proof, ExplicitProof::Idle(_));
    match terminate_scoped(request, shared, pool, None, resume_retired, proof, None).await {
        Ok((exclusion, wake)) => {
            let result = match after {
                Some(after) => after(exclusion).await,
                None => {
                    let result = if resume_retired {
                        match exclusion.disconnect_session_keeping_provider(pool).await {
                            Ok(true) => TerminationResult::Retired,
                            Ok(false) => {
                                TerminationResult::Indeterminate("retired session changed".into())
                            }
                            Err(why) => TerminationResult::Indeterminate(why),
                        }
                    } else {
                        TerminationResult::Retired
                    };
                    drop(exclusion);
                    result
                }
            };
            wake.after_release().await;
            result
        }
        Err(result) => result,
    }
}

#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
pub async fn terminate_explicit_session_for_test(
    request: impl Into<ExplicitTerminate> + Send,
    shared: Arc<SharedData>,
    pool: &PgPool,
) -> TerminationResult {
    terminate_explicit_session(request, shared, pool).await
}

async fn terminate_scoped(
    request: OperatorTerminate,
    shared: Arc<SharedData>,
    pool: &PgPool,
    expected: Option<http_force::Expected>,
    resume_retired: bool,
    proof: ExplicitProof,
    never_started: Option<&NeverStartedTerminate>,
) -> Result<(RetiredExclusion, retired_wake::RetiredWake), TerminationResult> {
    terminate_with_scope(
        request,
        shared,
        pool,
        TerminateScope {
            expected,
            resume_retired,
            proof,
            never_started,
            transition: None,
        },
    )
    .await
}

struct TerminateScope<'a> {
    expected: Option<http_force::Expected>,
    resume_retired: bool,
    proof: ExplicitProof,
    never_started: Option<&'a NeverStartedTerminate>,
    transition: Option<tokio::sync::OwnedMutexGuard<()>>,
}

async fn lock_transition(
    shared: &SharedData,
    channel: ChannelId,
    record: &HostedExecution,
    turn_active: bool,
    transition: Option<tokio::sync::OwnedMutexGuard<()>>,
) -> Result<tokio::sync::OwnedMutexGuard<()>, TerminationResult> {
    use TerminationResult::Refused;
    match transition {
        Some(guard) => {
            if turn_active {
                return Err(Refused("resume channel is busy or unverified".into()));
            }
            require_resume_idle(shared, channel, &record.execution_nonce).await?;
            Ok(guard)
        }
        None => shared
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| Refused("transition busy".into())),
    }
}

pub async fn require_resume_idle(
    shared: &SharedData,
    channel: ChannelId,
    nonce: &str,
) -> Result<(), TerminationResult> {
    let refused = || TerminationResult::Refused("resume channel is busy or unverified".into());
    if super::mailbox_probe::mailbox_has_active_turn_or_unreachable(shared, channel).await {
        return Err(refused());
    }
    let nonce = nonce.to_owned();
    match tokio::task::spawn_blocking(move || {
        crate::services::claude::hosted_turn::not_held(&nonce).is_ok()
    })
    .await
    {
        Ok(true) => Ok(()),
        _ => Err(refused()),
    }
}

fn local_execution(record: &HostedExecution) -> bool {
    local_node().as_deref() == Some(record.owner.owner_node.as_str())
        && match &record.location {
            Some(at) => at.execution_node == record.owner.owner_node,
            None => record.direct,
        }
}

fn close_host(record: &HostedExecution) -> Result<Option<Box<CoreExecution>>, TerminationResult> {
    if record.direct && record.external().is_none() && local_execution(record) {
        return Ok(None);
    }
    execution_host(record)
        .map(Some)
        .ok_or_else(|| TerminationResult::Refused("missing launch evidence".into()))
}

fn close_fence(
    record: &HostedExecution,
    target: Option<&CoreExecution>,
) -> Result<TerminationFence, adk_runtime::services::session_host::HostedGateRefusal> {
    match target {
        Some(core) => core.fence(),
        None => adk_runtime::services::session_host::host_action_gate::close_direct(record),
    }
}

async fn terminate_with_scope(
    request: OperatorTerminate,
    shared: Arc<SharedData>,
    pool: &PgPool,
    scope: TerminateScope<'_>,
) -> Result<(RetiredExclusion, retired_wake::RetiredWake), TerminationResult> {
    use TerminationResult::{Indeterminate, Refused};
    let TerminateScope {
        expected,
        resume_retired,
        proof,
        never_started,
        transition,
    } = scope;
    let idle_only = transition.is_some();
    if !terminate_enabled() {
        return Err(TerminationResult::Disabled);
    }
    let row = load(pool, &request.session_key).await?;
    let HostedRecord::Known(record) = &row.record else {
        return Err(Refused("unknown execution".into()));
    };
    if record.external().is_some() {
        return Err(Refused(EXTERNAL_OWNED.into()));
    }
    if record.execution_nonce != request.execution_nonce
        || expected.as_ref().is_some_and(|e| e.owner != record.owner)
        || (record.state == HostedState::Retired && !resume_retired)
        || record.owner.discord_token_hash != shared.token_hash
        || !local_execution(record)
    {
        return Err(Refused("execution identity differs".into()));
    }
    if never_started.is_some_and(|asked| !asked.admits(record)) {
        return Err(Refused("execution is not a never-started pending".into()));
    }
    let (provider, channel) = row_runtime(&row)?;
    let turn = capture_turn(&shared, &provider, channel)
        .await
        .map_err(Refused)?;
    if matches!(&proof, ExplicitProof::Idle(_)) && record.state != HostedState::Bound {
        return Err(Refused("idle cleanup requires a bound execution".into()));
    }
    if turn.is_some()
        && (never_started.is_some()
            || matches!(&proof, ExplicitProof::Idle(guard) if guard.finished_routine()))
    {
        return Err(Refused("turn active".into()));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_CAPTURE).await;
    let transition = lock_transition(&shared, channel, record, turn.is_some(), transition).await?;
    let actor = shared.mailbox_peek(channel);
    if !same_turn(turn.as_ref(), actor.as_ref()).await {
        return Err(Refused("turn changed under transition".into()));
    }
    let idle = match &proof {
        ExplicitProof::Idle(guard) => Some((request.session_key.as_str(), guard)),
        _ => None,
    };
    let idle_group = match (idle, &turn) {
        (Some(_), Some(turn)) => idle_native_group(&shared, turn, record).await,
        _ => None,
    };
    let expired = |authorized: bool| {
        idle_channel_expired(
            &shared,
            actor.as_ref(),
            channel,
            turn.as_ref().zip(idle.map(|(_, guard)| guard.minutes())),
            idle_group
                .as_ref()
                .filter(|_| authorized)
                .map(|(_, group)| group),
        )
    };
    if idle.is_some() && !expired(true).await {
        return Err(Refused("idle channel is occupied or recent".into()));
    }
    if expected
        .as_ref()
        .is_some_and(|e| e.captured_dispatch && e.dispatch.is_some())
    {
        return Err(Refused("captured turn runs another dispatch".into()));
    }
    let mut row = row;
    let clear = matches!(proof, ExplicitProof::Clear | ExplicitProof::ConfirmClear);
    let mut retry_clear = clear;
    let (target, fence, unsent) = loop {
        let fenced = CloseTarget::fenced(pool, &row, (&shared, channel), never_started).await?;
        if !clear {
            break fenced;
        }
        let current = load(pool, &request.session_key).await?;
        if current == row && current.session_key() == row.session_key() {
            break fenced;
        }
        if !retry_clear || !same_clear_advance(&row, &current, resume_retired) {
            return Err(Refused("row changed under fence".into()));
        }
        retry_clear = false;
        row = current;
    };
    let HostedRecord::Known(record) = &row.record else {
        return Err(Refused("unknown execution".into()));
    };
    let retired = record.state == HostedState::Retired;
    #[cfg(unix)]
    let native_provider =
        crate::services::agy_acp::dialect::Dialect::named(provider.as_str()).is_some();
    #[cfg(unix)]
    let clearing = native_provider
        && pending_native_clear(&shared, channel, &row, record, turn.as_ref()).await?;
    #[cfg(unix)]
    let mut settled = false;
    #[cfg(unix)]
    let native_claim = if native_provider && !clear && !clearing {
        use super::native_owners::control::{self, Authority};
        let owners = shared.restart.native_channel_owners.get();
        match turn.as_ref() {
            Some(live) => match control::begin_end(owners, channel.get(), &live.token, || {
                shared.mailbox_peek(channel)
            })
            .await
            {
                Ok(Authority::Claimed(claim)) => {
                    if claim.fence().execution_nonce() != record.execution_nonce {
                        claim
                            .record_failed_end(false)
                            .await
                            .map_err(Indeterminate)?;
                        return Err(Refused("native terminate authority differs".into()));
                    }
                    Some(claim)
                }
                Ok(Authority::Ordinary) => None,
                Ok(Authority::Settled(owner, id)) => {
                    owners.ok_or(Refused("native owners missing".into()))?;
                    if shared.native_effects().drive(&owner, &id).await != Ok(true) {
                        return Err(Refused("native turn is still settling".into()));
                    }
                    settled = true;
                    None
                }
                Ok(Authority::AlreadyRequested) => {
                    return Err(Refused("native terminate already requested".into()));
                }
                Err(detail) => return Err(Refused(detail)),
            },
            None => None,
        }
    } else {
        None
    };
    let closed = async {
        if (!clear && load(pool, &request.session_key).await.as_ref() != Ok(&row))
            || !http_force::dispatch_holds(pool, &row, expected.as_ref()).await
        {
            if !retired {
                fence.reopen();
            }
            return Err(Refused("row changed under fence".into()));
        }
        match target {
            CloseTarget::Retired => {
                if proof != ExplicitProof::Postlude && !read_end(record).await? {
                    return Err(Refused("execution identity differs".into()));
                }
            }
            CloseTarget::Recorded(target) => {
                end_recorded(
                    target,
                    (pool, record),
                    unsent,
                    proof == ExplicitProof::ConfirmClear,
                    idle,
                    idle_only.then_some((shared.as_ref(), channel)),
                    || {
                        #[cfg(unix)]
                        let authorized = idle_group.as_ref().is_some_and(|(id, _)| {
                            native_claim
                                .as_ref()
                                .is_some_and(|claim| claim.attempt() == id)
                        });
                        #[cfg(not(unix))]
                        let authorized = false;
                        expired(authorized)
                    },
                )
                .await?;
                let disconnect = expected.as_ref().is_some_and(|e| e.captured_dispatch);
                retire_observed(pool, &row, record, disconnect).await?;
            }
        }
        Ok::<(), TerminationResult>(())
    }
    .await;
    if let Err(error) = closed {
        #[cfg(unix)]
        if let Some(claim) = native_claim {
            let alive = error == TerminationResult::ProviderSurvivedClose;
            if let Err(detail) = claim.record_failed_end(alive).await {
                tracing::warn!(channel_id = channel.get(), %detail, "native terminate result unconfirmed");
            }
        }
        return Err(error);
    }
    #[cfg(unix)]
    let turn = turn.filter(|_| !settled);
    #[cfg(unix)]
    let native_result = if native_provider {
        settle_owned_termination(&shared, channel, &row, record, turn.as_ref(), native_claim)
            .await?
    } else {
        false
    };
    #[cfg(not(unix))]
    let native_result = false;
    let token = turn.as_ref().map(|turn| turn.token.clone());
    let nonce = record.execution_nonce.clone();
    let exclusion = (transition, fence);
    let (transition, fence) = if native_result {
        if release_hold(&nonce) != HoldRelease::Released {
            return Err(Indeterminate(
                "retired but native hold release incomplete".into(),
            ));
        }
        exclusion
    } else {
        settle_and_release(&shared, &provider, &nonce, turn, exclusion).await?
    };
    let parts = (transition, fence, actor, token);
    let held = RetiredExclusion::new(
        parts,
        row,
        expected
            .filter(|e| e.captured_dispatch)
            .and_then(|e| e.dispatch),
        provider,
        channel,
    );
    let wake = retired_wake::RetiredWake::clear_under(&shared, &held, !retired).await;
    let wake = if native_result {
        wake.without_wake()
    } else {
        wake
    };
    Ok((held, wake))
}
#[cfg(unix)]
enum CloseTarget {
    Retired,
    Recorded(Option<Box<CoreExecution>>),
}

fn same_clear_advance(
    before: &HostedObservation,
    after: &HostedObservation,
    resume_retired: bool,
) -> bool {
    let (HostedRecord::Known(previous), HostedRecord::Known(current)) =
        (&before.record, &after.record)
    else {
        return false;
    };
    let allowed = match (previous.state, current.state) {
        (HostedState::Pending, HostedState::Bound) => true,
        (HostedState::Pending | HostedState::Bound, HostedState::Retired) => resume_retired,
        _ => false,
    };
    let mut advanced = previous.clone();
    advanced.state = current.state;
    allowed
        && before.session_id() == after.session_id()
        && before.session_key() == after.session_key()
        && advanced == *current
}

impl CloseTarget {
    async fn fenced(
        pool: &PgPool,
        row: &HostedObservation,
        (shared, channel): (&Arc<SharedData>, ChannelId),
        never_started: Option<&NeverStartedTerminate>,
    ) -> Result<(Self, Arc<TerminationFence>, UnsentClose), TerminationResult> {
        use TerminationResult::Refused;
        guard_child_close(pool, row).await.map_err(Refused)?;
        let HostedRecord::Known(record) = &row.record else {
            return Err(Refused("unknown execution".into()));
        };
        let retired = record.state == HostedState::Retired;
        let target = close_host(record)?;
        let shut = || close_fence(record, target.as_deref());
        let fence = match never_started {
            Some(asked) => asked.fence(shared, channel, record, shut).await?,
            None => shut().map_err(|error| Refused(format!("{error:?}")))?,
        };
        let target = if retired {
            Self::Retired
        } else {
            Self::Recorded(target)
        };
        let fence = Arc::new(fence);
        let unsent = UnsentClose((!retired).then(|| fence.clone()));
        #[cfg(any(test, feature = "test-support"))]
        run_probe(&AFTER_FENCE).await;
        Ok((target, fence, unsent))
    }
}

async fn pending_native_clear(
    shared: &SharedData,
    channel: ChannelId,
    row: &HostedObservation,
    execution: &HostedExecution,
    turn: Option<&CapturedTurn>,
) -> Result<bool, TerminationResult> {
    use crate::services::turn_orchestrator::native_settlement::SelectorResult;
    use TerminationResult::Refused;

    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(false);
    };
    let Some(owner) = owners.existing(channel.get()).await.map_err(Refused)? else {
        return Ok(false);
    };
    let state = owner.lock().await;
    let Some(clear) = state.settlement().clear_fence().filter(|c| !c.confirmed()) else {
        return Ok(false);
    };
    let fence = clear.fence();
    if clear.selector_result() != Some(SelectorResult::Reset)
        || clear.discarded().is_none()
        || !fence.host.as_ref().is_some_and(|host| {
            let mut expected = host.execution.clone();
            expected.state = execution.state;
            host.row == row.session_id()
                && Some(host.locator.as_str()) == row.session_key()
                && expected == *execution
        })
        || turn.is_some_and(|turn| {
            !fence.episode.as_ref().is_some_and(|owner| {
                owner.episode.user_message_id == turn.key.user_msg_id
                    && Some(owner.episode.turn_nonce.as_str()) == turn.nonce()
            })
        })
    {
        return Err(Refused("native clear target changed or not ready".into()));
    }
    Ok(true)
}

async fn settle_owned_termination(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    persisted: &HostedObservation,
    execution: &HostedExecution,
    turn: Option<&CapturedTurn>,
    claim: Option<Box<super::native_owners::control::Claim>>,
) -> Result<bool, TerminationResult> {
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return Ok(false);
    };
    let failure = TerminationResult::Indeterminate;
    let Some(owner) = owners.existing(channel.get()).await.map_err(failure)? else {
        return Ok(false);
    };
    if let Err(error) = owners
        .seal_execution(
            channel.get(),
            &execution.owner.logical_key,
            &execution.execution_nonce,
        )
        .await
    {
        tracing::warn!(channel_id = channel.get(), %error, "native source closure remains unconfirmed");
    }
    let target = {
        let state = owner.lock().await;
        state
            .settlement()
            .clear_fence()
            .filter(|clear| !clear.confirmed())
            .and_then(|clear| {
                let host = clear.fence().host.as_ref()?;
                let mut expected = host.execution.clone();
                expected.state = execution.state;
                (host.row == persisted.session_id() && expected == *execution).then(|| {
                    (
                        clear.fence().request,
                        host.clone(),
                        clear
                            .fence()
                            .episode
                            .as_ref()
                            .map(|item| item.attempt.clone()),
                    )
                })
            })
    };
    if let Some((request, host, id)) = target {
        owners
            .confirm_ended_host(shared, channel, &owner, request, host)
            .await
            .map_err(failure)?;
        if let Some(id) = id {
            shared
                .native_effects()
                .drive(&owner, &id)
                .await
                .map_err(failure)?;
        }
        return Ok(true);
    }
    if let Some(claim) = claim {
        let id = claim.attempt().clone();
        claim.record_ended().await.map_err(failure)?;
        if turn.is_none() {
            return Err(failure("native terminated turn is unconfirmed".into()));
        }
        shared
            .native_effects()
            .finish_termination(&owner, &id)
            .await
            .map_err(failure)?;
        return Ok(true);
    }
    Ok(false)
}

async fn end_recorded<C, F>(
    target: Option<Box<CoreExecution>>,
    (pool, record): (&PgPool, &HostedExecution),
    unsent: UnsentClose,
    observe_only: bool,
    idle: Option<(&str, &HostedIdleGuard)>,
    resume: Option<(&SharedData, ChannelId)>,
    unoccupied: C,
) -> Result<(), TerminationResult>
where
    C: Fn() -> F,
    F: std::future::Future<Output = bool>,
{
    use TerminationResult::Refused;
    let ended = read_end(record).await?;
    if let Some((shared, channel)) = resume {
        require_resume_idle(shared, channel, &record.execution_nonce).await?;
    }
    if let Some(idle) = idle {
        idle_cleanup::before_close(pool, record, idle, ended, &unoccupied)
            .await
            .map_err(Refused)?;
    }
    end_target(
        (record, target),
        unsent,
        ended,
        observe_only,
        idle.is_some(),
    )
    .await?;
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_CLOSE).await;
    Ok(())
}

async fn idle_native_group(
    shared: &SharedData,
    turn: &CapturedTurn,
    record: &HostedExecution,
) -> Option<(AttemptId, OriginalGroup)> {
    let owners = shared.restart.native_channel_owners.get()?;
    let owner = owners.existing(turn.key.channel_id.get()).await.ok()??;
    let state = owner.lock().await;
    let settlement = state.settlement();
    let mut matching = settlement.attempts().filter_map(|(id, attempt)| {
        let fence = settlement.control_fence(id)?;
        let episode = fence.episode()?;
        if episode.user_message_id != turn.key.user_msg_id
            || Some(episode.turn_nonce.as_str()) != turn.nonce()
            || fence.execution_nonce() != record.execution_nonce
        {
            return None;
        }
        Some((id.clone(), attempt.attribution.as_ref()?.original_group()))
    });
    let group = matching.next()?;
    matching.next().is_none().then_some(group)
}

async fn idle_channel_expired(
    shared: &SharedData,
    mailbox: Option<&ChannelMailboxHandle>,
    channel: ChannelId,
    expiring: Option<(&CapturedTurn, u64)>,
    group: Option<&OriginalGroup>,
) -> bool {
    let current = shared.mailbox_peek(channel);
    let same_actor = match (mailbox, &current) {
        (Some(old), Some(current)) => old.same_actor(current),
        (None, None) => expiring.is_none(),
        _ => false,
    };
    if !same_actor {
        return false;
    }
    if let Some(mailbox) = current {
        let Ok(snapshot) = mailbox.try_snapshot().await else {
            return false;
        };
        let expired = match expiring {
            None => {
                snapshot.cancel_token.is_none()
                    && snapshot.active_turn_nonce.is_none()
                    && snapshot.active_user_message_id.is_none()
            }
            Some((turn, minutes)) => {
                turn.matches(&snapshot)
                    && snapshot.turn_started_at.is_some_and(|start| {
                        (chrono::Utc::now() - start).num_minutes()
                            >= i64::try_from(minutes).unwrap_or(i64::MAX)
                    })
            }
        };
        if !expired
            || snapshot.v2_queue.is_some_and(|(depth, _)| depth != 0)
            || snapshot.recovery_started_at.is_some()
        {
            return false;
        }
        if snapshot.v2_queue.is_some_and(|(_, held)| held) {
            let Some(group) = group.cloned() else {
                return false;
            };
            if !mailbox
                .v2_request(move |slot| {
                    Ok(slot
                        .as_ref()
                        .is_some_and(|owner| owner.holds_only_native_group(&group)))
                })
                .await
                .unwrap_or(false)
            {
                return false;
            }
        }
    }
    true
}

pub(crate) async fn close_execution(
    record: &HostedExecution,
    holds: impl std::future::Future<Output = bool>,
    authority: CloseAuthority,
) -> Result<Arc<TerminationFence>, TerminationResult> {
    if !authority.enabled() {
        return Err(TerminationResult::Disabled);
    }
    close_target_execution((record, close_host(record)?), holds).await
}

async fn close_target_execution(
    (record, target): (&HostedExecution, Option<Box<CoreExecution>>),
    holds: impl std::future::Future<Output = bool>,
) -> Result<Arc<TerminationFence>, TerminationResult> {
    use TerminationResult::Refused;
    let fence =
        Arc::new(close_fence(record, target.as_deref()).map_err(|e| Refused(format!("{e:?}")))?);
    let unsent = UnsentClose(Some(fence.clone()));
    if !holds.await {
        return Err(Refused("row changed under fence".into()));
    }
    let ended = read_end(record).await?;
    end_target((record, target), unsent, ended, false, false).await?;
    Ok(fence)
}

pub async fn load(pool: &PgPool, key: &str) -> Result<HostedObservation, TerminationResult> {
    match hosted_execution::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(row) => Ok(row),
        HostedLookup::Missing => Err(TerminationResult::Refused("missing row".into())),
        HostedLookup::Conflict(e) => Err(TerminationResult::Refused(format!("conflict: {e:?}"))),
        HostedLookup::Unknown(e) => Err(TerminationResult::Refused(format!("unknown: {e}"))),
    }
}

pub async fn terminate_registered_session(
    registry: &HealthRegistry,
    pool: PgPool,
    request: impl Into<ExplicitTerminate>,
    reason: String,
) -> TerminationResult {
    if !terminate_enabled() {
        return TerminationResult::Disabled;
    }
    let request = request.into();
    let logged = Logged {
        key: request.request.session_key.clone(),
        nonce: request.request.execution_nonce.clone(),
        reason,
        idle: false,

        started: std::time::Instant::now(),
    };
    let shared = match runtime_of(registry, &pool, &request.request.session_key).await {
        Ok(shared) => shared,
        Err(result) => {
            logged.write(&result);
            return result;
        }
    };
    logged_run(logged, async move {
        terminate_explicit_session(request, shared, &pool).await
    })
    .await
}

async fn logged_run(
    logged: Logged,
    service: impl std::future::Future<Output = TerminationResult> + Send + 'static,
) -> TerminationResult {
    tokio::spawn(async move {
        let result = std::panic::AssertUnwindSafe(service)
            .catch_unwind()
            .await
            .unwrap_or_else(|_| TerminationResult::Indeterminate("terminate task panicked".into()));
        logged.write(&result);
        result
    })
    .await
    .unwrap_or_else(|_| TerminationResult::Indeterminate("terminate task cancelled".into()))
}

pub(in crate::services::chat) struct UnownedIdle {
    pub(super) entries: Arc<tokio::sync::Mutex<Vec<super::status::ProviderEntry>>>,
    pub(super) runtimes: Vec<Arc<SharedData>>,
    pub(super) provider: ProviderKind,
    pub(super) channel: ChannelId,
}

pub(in crate::services::chat) enum IdleRuntime {
    Owned(Arc<SharedData>),
    Unowned(UnownedIdle),
}

pub(in crate::services::chat) async fn terminate_idle_session<F>(
    pool: PgPool,
    key: String,
    guard: HostedIdleGuard,
    resolve: impl FnOnce(ProviderKind, ChannelId) -> F + Send,
) -> TerminationResult
where
    F: std::future::Future<Output = Result<IdleRuntime, String>> + Send,
{
    if !terminate_enabled() {
        return TerminationResult::Disabled;
    }
    let request = OperatorTerminate {
        session_key: key,
        execution_nonce: guard.execution_nonce().to_owned(),
    };
    let logged = Logged {
        key: request.session_key.clone(),
        nonce: request.execution_nonce.clone(),
        reason: "idle session expiry".into(),
        idle: true,

        started: std::time::Instant::now(),
    };
    let scope = async {
        let row = load(&pool, &request.session_key).await?;
        let (provider, channel) = row_runtime(&row)?;
        let runtime = resolve(provider, channel)
            .await
            .map_err(TerminationResult::Refused)?;
        Ok((row, runtime))
    };
    let (row, runtime) = match scope.await {
        Ok(scoped) => scoped,
        Err(result) => {
            logged.write(&result);
            return result;
        }
    };
    logged_run(logged, async move {
        match runtime {
            IdleRuntime::Owned(shared) => {
                let request = request.for_idle_cleanup(guard, pool.clone());
                terminate_explicit_session(request, shared, &pool).await
            }
            IdleRuntime::Unowned(scope) => {
                match terminate_unowned_idle(&pool, &request, row, &guard, &scope).await {
                    Ok(()) => TerminationResult::Retired,
                    Err(result) => result,
                }
            }
        }
    })
    .await
}

async fn terminate_unowned_idle(
    pool: &PgPool,
    request: &OperatorTerminate,
    row: HostedObservation,
    guard: &HostedIdleGuard,
    scope: &UnownedIdle,
) -> Result<(), TerminationResult> {
    use TerminationResult::{Indeterminate, Refused};
    let HostedRecord::Known(record) = &row.record else {
        return Err(Refused("unknown execution".into()));
    };
    if record.state != HostedState::Bound
        || record.execution_nonce != request.execution_nonce
        || !local_execution(record)
    {
        return Err(Refused("execution identity differs".into()));
    }
    let transitions = scope.transitions().map_err(|why| Refused(why.into()))?;
    guard_child_close(pool, &row).await.map_err(Refused)?;
    let target = close_host(record)?;
    let fence = Arc::new(
        close_fence(record, target.as_deref()).map_err(|error| Refused(format!("{error:?}")))?,
    );
    let unsent = UnsentClose(Some(fence.clone()));
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_FENCE).await;
    if load(pool, &request.session_key).await.as_ref() != Ok(&row) {
        return Err(Refused("row changed under fence".into()));
    }
    end_recorded(
        target,
        (pool, record),
        unsent,
        false,
        Some((&request.session_key, guard)),
        None,
        || scope.unoccupied(),
    )
    .await?;
    retire_confirmed(pool, &row, record).await?;
    if release_hold(&record.execution_nonce) != HoldRelease::Released {
        return Err(Indeterminate("retired but hold release incomplete".into()));
    }
    if !guard.disconnected(pool).await {
        return Err(Indeterminate("retired idle session changed".into()));
    }
    let mut retired = record.clone();
    retired.state = HostedState::Retired;
    if let Err(why) = crate::services::hosted_launch::runtime_marker::clear_retired(&retired).await
    {
        tracing::warn!(nonce = %retired.execution_nonce, %why, "hosted terminate: retired runtime hint kept");
    }
    drop(transitions);
    Ok(())
}

async fn runtime_of(
    registry: &HealthRegistry,
    pool: &PgPool,
    session_key: &str,
) -> Result<Arc<SharedData>, TerminationResult> {
    let row = load(pool, session_key).await?;
    let (provider, channel) = row_runtime(&row)?;
    registry
        .shared_for_provider_on_channel(&provider, channel)
        .await
        .ok_or_else(|| TerminationResult::Refused("no runtime owns the channel".into()))
}

fn row_runtime(row: &HostedObservation) -> Result<(ProviderKind, ChannelId), TerminationResult> {
    let HostedRecord::Known(record) = &row.record else {
        return Err(TerminationResult::Refused("unknown execution".into()));
    };
    owner_runtime(record)
}

fn owner_runtime(record: &HostedExecution) -> Result<(ProviderKind, ChannelId), TerminationResult> {
    let provider = ProviderKind::from_str(&record.owner.provider)
        .ok_or_else(|| TerminationResult::Refused("unknown provider".into()))?;
    let channel = record
        .owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|c| *c != 0)
        .map(ChannelId::new)
        .ok_or_else(|| TerminationResult::Refused("unknown channel".into()))?;
    Ok((provider, channel))
}

struct Logged {
    key: String,
    nonce: String,
    reason: String,
    idle: bool,

    started: std::time::Instant,
}
impl Logged {
    fn write(&self, result: &TerminationResult) {
        if *result == TerminationResult::Disabled {
            return;
        }
        let (name, detail) = result.outcome();
        let elapsed_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (session_key, execution_nonce, reason) = (&self.key, &self.nonce, &self.reason);

        if self.idle
            && matches!(result, TerminationResult::Refused(_))
            && detail == IdleCleanupRefusal::TooRecent.as_str()
        {
            tracing::debug!(target: "agentdesk::session_termination", %session_key, %execution_nonce,
                %reason, result = name, %detail, elapsed_ms,
                "hosted terminate finished");
        } else if *result == TerminationResult::Retired {
            let name = if self.idle { "terminated" } else { name };
            tracing::info!(target: "agentdesk::session_termination", %session_key, %execution_nonce,
                %reason, result = name, %detail, elapsed_ms,
                "hosted terminate finished");
        } else {
            tracing::warn!(target: "agentdesk::session_termination", %session_key, %execution_nonce,
                %reason, result = name, %detail, elapsed_ms,
                "hosted terminate finished");
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "terminate/test_queue"]
pub mod test_queue {
    use super::{Arc, ChannelId, ProviderKind, SharedData};

    pub const ORIGINAL: &str = "original input preserved";

    pub async fn queue_original(shared: &Arc<SharedData>, channel: ChannelId) {
        use crate::services::turn_orchestrator::test_support::queue_item;
        let provider = ProviderKind::Claude;
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel)
            .await
            .unwrap();
        let generation = super::super::runtime_store::process_generation();
        let original = queue_item(channel.get(), 61, 7, generation, ORIGINAL);
        mailbox
            .v2_admit_ticket(original, "test-original".into())
            .await
            .unwrap();
    }

    pub async fn take_queued(shared: &Arc<SharedData>, channel: ChannelId) -> Option<String> {
        let provider = ProviderKind::Claude;
        let transition = Arc::new(
            shared
                .session_transition_locks
                .lock(channel)
                .try_lock_owned()
                .ok()?,
        );
        let mailbox = shared.mailbox(channel);
        if mailbox.has_blocking_active_turn().await.ok()? {
            return None;
        }
        if super::super::recovery::session_reader::first_input_waits_with_transition(
            shared,
            &provider,
            channel,
            Some(&transition),
        )
        .await
        {
            return None;
        }
        if crate::services::tui_o::turn_mode::transcript_turns(channel.get()) {
            use super::super::watch::activity::{Activity, activity_now};
            if activity_now(shared, &provider, channel).await.activity != Activity::Idle {
                return None;
            }
        }
        mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let Some(front) = owner.front().filter(|_| !owner.front_outstanding()) else {
                    return Ok(None);
                };
                if !owner.grant_front(&front)?
                    || owner.claim_turn(front.1.message_id, &front).is_none()
                {
                    return Ok(None);
                }
                owner
                    .hand_off_claimed((&front, owner.claim_number()), owner.followers().len())
                    .map_err(String::from)?;
                Ok(Some(front.1.text))
            })
            .await
            .unwrap()
    }

    pub async fn queued_texts(shared: &Arc<SharedData>, channel: ChannelId) -> Vec<String> {
        shared
            .mailbox(channel)
            .v2_request(|slot| {
                Ok(slot.as_ref().map_or_else(Vec::new, |owner| {
                    owner
                        .snapshot
                        .items
                        .iter()
                        .map(|item| item.text.clone())
                        .collect()
                }))
            })
            .await
            .unwrap_or_default()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "terminate/test_turn"]
pub mod test_turn {
    use super::{Arc, CancelToken, ChannelId, ProviderKind, SharedData};
    use crate::domain::ids::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    pub async fn start(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        id: u64,
        nonce: &str,
    ) -> Arc<CancelToken> {
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(nonce.into())));
        shared
            .mailbox(channel)
            .restore_active_turn(token.clone(), UserId::new(7), MessageId::new(id))
            .await;
        shared.restart.global_active.fetch_add(1, Ordering::Relaxed);
        token
    }

    pub async fn finish_naturally(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        id: u64,
        nonce: &str,
        token: &Arc<CancelToken>,
    ) {
        let finish = super::super::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
            shared,
            &ProviderKind::Claude,
            channel,
            MessageId::new(id),
            Some(nonce.into()),
            std::time::Instant::now(),
            Some(token.clone()),
        )
        .await;
        assert!(
            finish
                .removed_token
                .is_some_and(|removed| Arc::ptr_eq(&removed, token)),
            "the natural terminal releases exactly this turn"
        );
        super::super::saturating_decrement_global_active(shared);
    }

    pub async fn active(shared: &SharedData, channel: ChannelId) -> Option<Arc<CancelToken>> {
        let mailbox = shared.mailboxes.peek(channel)?;
        mailbox.cancel_token().await.expect("mailbox answers")
    }

    pub async fn answers(shared: &SharedData, channel: ChannelId) -> bool {
        let Some(mailbox) = shared.mailboxes.peek(channel) else {
            return false;
        };
        mailbox.try_snapshot().await.is_ok()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "terminate/route_fixture_test_support.rs"]
pub mod route_tests;

#[cfg(test)]
#[path = "terminate_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "terminate/relay_state_contract_refs"]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::settle_captured;
        let _ = super::confirm_captured_released;
    }
}
