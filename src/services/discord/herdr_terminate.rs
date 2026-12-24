//! Explicit termination of one Herdr execution, by the operator route, a user clear or an HTTP
//! force cancel, and the close of an execution no row records.
mod authority;
pub(super) use authority::guard_child_close;
pub mod http_force;
mod idle_cleanup;
mod never_started;
pub mod restart_recovery;
mod retired_wake;
pub mod root_replaced;

use crate::config::session_hosts::local_node;
pub use crate::services::turn_orchestrator::RetiredExclusion;
use adk_runtime::services::session_host::operation_policy::terminate_enabled;
pub use never_started::{NeverStartedTerminate, terminate_never_started};

use super::shared_state::health_ports::ChannelRuntimeLookup;
use super::turn_finalizer::cleanup::SyntheticClaimSnapshot;
use super::turn_finalizer::{FinalizeContext, FinalizeOutcome, TerminalEvent, TurnKey};
use super::{ChannelId, SharedData};
use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedRecord, HostedState,
};
use crate::services::claude::herdr_turn::{HoldRelease, release_hold};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::termination_audit::host_terminate::CloseAuthority;
use crate::services::termination_audit::host_terminate::herdr_terminate::{
    HerdrTerminateResult, OperatorTerminateWarrant, TerminateRefusal, terminate_fenced,
    terminate_herdr_once,
};
use crate::services::turn_orchestrator::native_settlement::{AttemptId, OriginalGroup};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxSnapshot, MailboxUnreachable,
};
use adk_runtime::services::session_host::EXTERNAL_OWNED;
use adk_runtime::services::session_host::TerminationFence;
use adk_runtime::services::session_host::herdr_gate::placed_pending::PlacedPendingTarget;
use adk_runtime::services::session_host::herdr_host::HostedIdleGuard;
use adk_runtime::services::session_host::registry::{
    CoreExecution, Execution, NotEnded, execution_host,
};
use adk_runtime::services::session_host::{HerdrTarget, herdr_endpoints};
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
    ByPane,
    Clear,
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
        let mut request = self.after_retire(move |held| async move {
            let marked = super::session_idle_cleanup::mark_session_disconnected_for_idle_cleanup(
                Some(&pool),
                super::session_idle_cleanup::IdleCleanupRow::Retired(&held),
            )
            .await;
            if marked {
                TerminationResult::Retired
            } else {
                TerminationResult::Indeterminate("retired idle session changed".into())
            }
        });
        request.proof = ExplicitProof::Idle(guard);
        request
    }

    /// An operator's terminate that, with the `.host_kind` marker absent, rests on the exact pane
    /// proof alone: the pane's root shell, provider and binding nonce must be the recorded ones.
    pub fn verified_by_pane(self) -> ExplicitTerminate {
        ExplicitTerminate {
            proof: ExplicitProof::ByPane,
            ..ExplicitTerminate::from(self)
        }
    }

    pub fn after_retire<F, Fut>(self, after: F) -> ExplicitTerminate
    where
        F: FnOnce(RetiredExclusion) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = TerminationResult> + Send + 'static,
    {
        ExplicitTerminate {
            request: self,
            after: Some(Box::new(move |held| after(held).boxed())),
            proof: ExplicitProof::Recorded,
        }
    }
}
impl ExplicitTerminate {
    /// A user clear can also prove the end of a placed Claude Pending.
    pub fn for_clear(mut self) -> Self {
        self.proof = ExplicitProof::Clear;
        self
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum TerminationResult {
    /// The live switch is off; nothing was read or written.
    Disabled,
    Refused(String),
    Close(HerdrTerminateResult),
    ProviderSurvivedClose,
    Indeterminate(String),
    Retired,
}

impl TerminationResult {
    /// The result's name and detail, shared by the operator route's reply and the result log.
    pub fn outcome(&self) -> (&'static str, String) {
        use HerdrTerminateResult as Close;
        match self {
            Self::Disabled | Self::Close(Close::Refused(TerminateRefusal::Disabled)) => {
                ("disabled", "terminate disabled".into())
            }
            Self::Refused(why) => ("refused", why.clone()),
            Self::Close(Close::Refused(TerminateRefusal::Gate(gate))) => {
                ("gate_refused", format!("{gate:?}"))
            }
            Self::Close(Close::NotSent(why)) => ("not_sent", why.clone()),
            Self::Close(Close::ConfirmationRequired) => (
                "confirmation_required",
                "herdr asks for a confirmation the service never gives".into(),
            ),
            Self::Close(Close::Acknowledged) => {
                ("indeterminate", "close acknowledged, run unfinished".into())
            }
            Self::Close(Close::Indeterminate(why)) | Self::Indeterminate(why) => {
                ("indeterminate", why.clone())
            }
            Self::ProviderSurvivedClose => (
                "provider_survived_close",
                "the provider outlived the close".into(),
            ),
            Self::Retired => ("retired", "retired".into()),
        }
    }
}

/// Reopens the fence when the run ends before it could have sent its close, a panic included;
/// once disarmed, the fence stays shut as the close may have reached Herdr.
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
    /// The actor seen holding `token`; settlement is confirmed on it, never on a re-resolved one.
    mailbox: ChannelMailboxHandle,
    snapshot: SyntheticClaimSnapshot,
    pub(super) dispatch_id: Option<String>,
}
impl CapturedTurn {
    /// The captured turn's nonce, which names its episode.
    pub fn nonce(&self) -> Option<&str> {
        self.snapshot.turn_nonce.as_deref()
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
    crate::services::tui_o::writer::agy_delivery::unfinished(&root, channel.get()).is_ok_and(
        |turns| {
            turns
                .iter()
                .any(|turn| turn.lease.key.id.get() == id && turn.lease.key.nonce == nonce)
        },
    )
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
    let row = super::inflight::load_inflight_state_read_only_result(provider, channel.get())?;
    let mut snapshot = match &row {
        Some(row)
            if row.effective_finalizer_turn_id() == id
                && row.turn_nonce.as_deref() == Some(&nonce) =>
        {
            SyntheticClaimSnapshot::from_row(row)
        }
        Some(_) => return Err("active turn differs from captured row".into()),
        None => {
            if state.active_turn_kind.is_background()
                || matches!(provider, ProviderKind::Unsupported(_))
            {
                return Err("unsupported active turn without a row".into());
            }
            if *provider == ProviderKind::Antigravity && !recorded_turn_open(channel, id, &nonce) {
                return Err("active turn differs from delivery record".into());
            }
            SyntheticClaimSnapshot::for_recorded(id, &nonce)
        }
    };
    snapshot.recovery_actor = Some(Arc::downgrade(&token));
    let dispatch_id = row.and_then(|row| row.dispatch_id);
    Ok(Some(CapturedTurn {
        key: TurnKey::new(channel, id, shared.restart.current_generation)
            .with_episode_nonce(Some(&nonce)),
        token,
        mailbox,
        snapshot,
        dispatch_id,
    }))
}
const PROVIDER_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const PROVIDER_EXIT_POLL: std::time::Duration = std::time::Duration::from_millis(50);

async fn read_end(
    target: HerdrTarget,
    record: HostedExecution,
) -> Result<&'static str, TerminationResult> {
    read_end_within(target, record, std::time::Duration::ZERO).await
}

async fn read_end_after_close(
    target: HerdrTarget,
    record: HostedExecution,
) -> Result<&'static str, TerminationResult> {
    read_end_within(target, record, PROVIDER_EXIT_WAIT).await
}

async fn read_end_within(
    target: HerdrTarget,
    record: HostedExecution,
    exit_wait: std::time::Duration,
) -> Result<&'static str, TerminationResult> {
    use crate::services::session_host::PaneReading;
    // The close may have been applied, so a lost endpoint leaves the outcome open.
    let view = herdr_endpoints().view(&record).ok_or_else(|| {
        TerminationResult::Indeterminate("no local endpoint after the close".into())
    })?;
    tokio::task::spawn_blocking(move || {
        let pane = view.read_execution();
        if !target.ended_reading(&record, &pane) {
            return Err(TerminationResult::Indeterminate(format!("pane: {pane:?}")));
        }
        let waited = std::time::Instant::now();
        let mut absent = target.provider_absent();
        while matches!(absent, Ok(false)) && waited.elapsed() < exit_wait {
            std::thread::sleep(PROVIDER_EXIT_POLL);
            absent = target.provider_absent();
        }
        match absent {
            Ok(true) => Ok(match &pane {
                PaneReading::Missing => "pane_missing",
                PaneReading::Present { root, .. }
                    if record
                        .expected
                        .as_ref()
                        .is_some_and(|expected| expected.root != *root) =>
                {
                    "root_replaced"
                }
                PaneReading::Present { .. } => "provider_exited",
                PaneReading::Unreadable(_) => {
                    return Err(TerminationResult::Indeterminate("unreadable pane".into()));
                }
            }),
            Ok(false) => Err(TerminationResult::ProviderSurvivedClose),
            Err(e) => Err(TerminationResult::Indeterminate(e)),
        }
    })
    .await
    .map_err(|e| TerminationResult::Indeterminate(e.to_string()))?
}
/// What a fresh read of a stored execution shows; nothing is closed or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionEnd {
    /// The pane is gone or left to a lone shell the execution ended under; its provider is gone.
    Ended,
    /// The pane no longer runs it, but the provider process lives.
    ProviderAlive,
    /// The pane still runs it, or a read failed.
    Unconfirmed,
}

pub(super) async fn ended_as(record: HostedExecution) -> Result<&'static str, TerminationResult> {
    use TerminationResult::Indeterminate;
    match execution_host(&record) {
        Some(Execution::Core(core)) => {
            match tokio::task::spawn_blocking(move || core.gone()).await {
                Ok(true) => Ok("session_ended"),
                _ => Err(Indeterminate("the session core reports no end".into())),
            }
        }
        Some(Execution::Herdr(target)) => read_end(target, record).await,
        None => Err(Indeterminate("no local endpoint".into())),
    }
}

pub async fn execution_end(record: HostedExecution) -> ExecutionEnd {
    match ended_as(record).await {
        Ok(_) => ExecutionEnd::Ended,
        Err(TerminationResult::ProviderSurvivedClose) => ExecutionEnd::ProviderAlive,
        Err(_) => ExecutionEnd::Unconfirmed,
    }
}

async fn end_core(core: CoreExecution, unsent: UnsentClose) -> Result<(), TerminationResult> {
    use TerminationResult::{Indeterminate, ProviderSurvivedClose, Refused};
    let ended = match tokio::task::spawn_blocking(move || core.end()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(NotEnded::Refused(why))) => return Err(Refused(why)),
        Ok(Err(NotEnded::StillRuns)) => Err(ProviderSurvivedClose),
        Ok(Err(NotEnded::Unanswered)) => Err(Indeterminate("session host did not answer".into())),
        Err(error) => Err(Indeterminate(error.to_string())),
    };
    unsent.disarm();
    ended
}

const RETIRE_CAS_RETRIES: usize = 3;

pub async fn retire_confirmed(
    pool: &PgPool,
    row: &HostedObservation,
    record: &HostedExecution,
) -> Result<(), TerminationResult> {
    let (owner, nonce) = (&record.owner, &record.execution_nonce);
    let mut seen = row.clone();
    let mut retries = 0..RETIRE_CAS_RETRIES;
    let outcome = loop {
        let outcome = hosted_execution::retire_pg(pool, &seen, owner, nonce).await;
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
            // A retired execution stays listed but no longer admitted (Claude's move back to tmux
            // releases its listing); a newer listing is kept.
            crate::services::tui_prompt_dedupe::withhold_herdr_execution(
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
#[path = "herdr_terminate/terminate_hook_test_support.rs"]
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

/// `exclusion` (transition guard and fence) comes back only once the turn settled and is dropped
/// on any other answer, so input arriving once the hold is gone waits in the queue.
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
        snapshot,
        ..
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
    let outcome = shared
        .turn_finalizer
        .submit_terminal_with_claim_snapshot(
            key,
            provider.clone(),
            TerminalEvent::HostTerminated,
            FinalizeContext::host_terminated(),
            Some(snapshot),
            shared.clone(),
        )
        .await;
    let confirmed = match outcome {
        FinalizeOutcome::Finalized {
            removed_token: Some(removed),
            ..
        } if Arc::ptr_eq(&removed, &token) => Ok(()),
        FinalizeOutcome::AlreadyFinalized => {
            confirm_captured_released(shared, key.channel_id, &mailbox, &token).await
        }
        _ => Err("captured turn settlement unconfirmed"),
    };
    match confirmed {
        Ok(()) => TerminationResult::Retired,
        // The CAS and hold release already happened; this reports that, it does not undo them.
        Err(why) => TerminationResult::Indeterminate(format!("retired, hold released; {why}")),
    }
}

/// `AlreadyFinalized` also covers a finalizer that failed before releasing `token`, so success
/// needs the captured actor to answer without it and still be the channel's actor.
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
/// Production callers: [`terminate_registered_herdr`] and a user clear of a Herdr channel.
pub async fn terminate_explicit_herdr(
    request: impl Into<ExplicitTerminate> + Send,
    shared: Arc<SharedData>,
    pool: &PgPool,
) -> TerminationResult {
    let ExplicitTerminate {
        request,
        after,
        proof,
    } = request.into();
    let resume_retired = after.is_some() && !matches!(&proof, ExplicitProof::Idle(_));
    match terminate_scoped(request, shared, pool, None, resume_retired, proof, None).await {
        Ok((exclusion, wake)) => {
            let result = match after {
                Some(after) => after(exclusion).await,
                None => {
                    drop(exclusion);
                    TerminationResult::Retired
                }
            };
            wake.after_release().await;
            result
        }
        Err(result) => result,
    }
}

/// Lets Unix integration tests drive the Discord-scoped service.
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
pub async fn terminate_explicit_herdr_for_test(
    request: impl Into<ExplicitTerminate> + Send,
    shared: Arc<SharedData>,
    pool: &PgPool,
) -> TerminationResult {
    terminate_explicit_herdr(request, shared, pool).await
}

/// The service up to settlement: `expected` fixes the owner and row dispatch. Its captured flag
/// also requires the captured turn to own that dispatch; restart can leave a different one on the row.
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

pub async fn require_resume_idle(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    nonce: &str,
) -> Result<(), TerminationResult> {
    let refused = || TerminationResult::Refused("resume channel is busy or unverified".into());
    if super::mailbox_probe::mailbox_has_active_turn_or_unreachable(shared, channel).await {
        return Err(refused());
    }
    let (provider, nonce) = (provider.clone(), nonce.to_owned());
    match tokio::task::spawn_blocking(move || {
        crate::services::claude::herdr_turn::not_held(&nonce).is_ok()
            && matches!(
                super::inflight::legacy_channel_state_result(&provider, channel.get()),
                Ok(None)
            )
    })
    .await
    {
        Ok(true) => Ok(()),
        _ => Err(refused()),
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
        || Some(record.owner.owner_node.clone()) != crate::config::session_hosts::local_node()
        || record
            .location
            .as_ref()
            .is_none_or(|l| l.execution_node != record.owner.owner_node)
    {
        return Err(Refused("execution identity differs".into()));
    }
    if never_started.is_some_and(|asked| !asked.admits(record)) {
        return Err(Refused("execution is not a never-started pending".into()));
    }
    let Some(provider) = ProviderKind::from_str(&record.owner.provider) else {
        return Err(Refused("unknown provider".into()));
    };
    let channel = record
        .owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|c| *c != 0);
    let Some(channel) = channel.map(ChannelId::new) else {
        return Err(Refused("unknown channel".into()));
    };
    let turn = capture_turn(&shared, &provider, channel)
        .await
        .map_err(Refused)?;
    if matches!(&proof, ExplicitProof::Idle(_)) && record.state != HostedState::Bound {
        return Err(Refused("idle cleanup requires a bound execution".into()));
    }
    let placed_pending = record.state == HostedState::Pending
        && record.expected.is_none()
        && crate::services::tui_o::cutover::intake_route::provider_kind(provider.as_str())
            .is_some()
        && (never_started.is_some() || proof == ExplicitProof::Clear);
    // A never-started proof is unavailable while any turn holds the channel.
    if (never_started.is_some() || placed_pending) && turn.is_some() {
        return Err(Refused("turn active".into()));
    }
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_CAPTURE).await;
    let transition = match transition {
        Some(guard) => {
            if turn.is_some() {
                return Err(Refused("resume channel is busy or unverified".into()));
            }
            require_resume_idle(&shared, &provider, channel, &record.execution_nonce).await?;
            guard
        }
        None => shared
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| Refused("transition busy".into()))?,
    };
    // An unreadable or replaced actor is a changed turn, never an idle channel.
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
            &provider,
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
    let captured = turn.as_ref().and_then(|turn| turn.dispatch_id.as_ref());
    if expected
        .as_ref()
        .is_some_and(|e| e.captured_dispatch && captured != e.dispatch.as_ref())
    {
        return Err(Refused("captured turn runs another dispatch".into()));
    }
    let mut row = row;
    let mut retry_clear = proof == ExplicitProof::Clear;
    let (target, fence, unsent) = loop {
        let fenced = CloseTarget::fenced(
            pool,
            &row,
            (&shared, channel),
            &proof,
            never_started,
            placed_pending,
        )
        .await?;
        if proof != ExplicitProof::Clear {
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
    let native_provider = matches!(provider, ProviderKind::Claude | ProviderKind::Codex);
    #[cfg(unix)]
    let clearing = native_provider
        && pending_native_clear(&shared, channel, &row, record, turn.as_ref()).await?;
    #[cfg(unix)]
    let native_claim = if native_provider && proof != ExplicitProof::Clear && !clearing {
        use super::native_owners::control::{self, Authority};
        match turn.as_ref() {
            Some(turn) => match control::begin_end(
                shared.restart.native_channel_owners.get(),
                channel.get(),
                &turn.token,
                || shared.mailbox_peek(channel),
            )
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
                Ok(Authority::AlreadyRequested) => {
                    return Err(Refused("native terminate already settled".into()));
                }
                Err(detail) => return Err(Refused(detail)),
            },
            None => None,
        }
    } else {
        None
    };
    let closed = async {
        if (proof != ExplicitProof::Clear
            && load(pool, &request.session_key).await.as_ref() != Ok(&row))
            || !http_force::dispatch_holds(pool, &row, expected.as_ref()).await
        {
            if !retired {
                fence.reopen();
            }
            return Err(Refused("row changed under fence".into()));
        }
        match target {
            CloseTarget::Placed(target, created) => {
                let current = async {
                    if load(pool, &request.session_key).await.as_ref() != Ok(&row) {
                        return Err(Refused("placed Pending changed under fence".into()));
                    }
                    if let Some(asked) = never_started {
                        asked.qualify(&shared, channel, true).await?;
                    }
                    Ok(())
                };
                never_started::end_placed(*target, created, &fence, unsent, current).await?;
                retire_confirmed(pool, &row, record).await?;
            }
            CloseTarget::Retired => {}
            CloseTarget::Core(core) => {
                if idle_only {
                    let nonce = &record.execution_nonce;
                    require_resume_idle(&shared, &provider, channel, nonce).await?;
                }
                end_core(core, unsent).await?;
                retire_confirmed(pool, &row, record).await?;
            }
            CloseTarget::Recorded(target) => {
                end_recorded(
                    target,
                    (pool, &row, record),
                    (&fence, unsent),
                    idle,
                    idle_only.then_some((shared.as_ref(), &provider, channel)),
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
    Core(CoreExecution),
    Recorded(HerdrTarget),
    Placed(Box<PlacedPendingTarget>, std::time::SystemTime),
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
        proof: &ExplicitProof,
        never_started: Option<&NeverStartedTerminate>,
        placed_pending: bool,
    ) -> Result<(Self, Arc<TerminationFence>, UnsentClose), TerminationResult> {
        use TerminationResult::{Indeterminate, Refused};
        guard_child_close(pool, row).await.map_err(Refused)?;
        let HostedRecord::Known(record) = &row.record else {
            return Err(Refused("unknown execution".into()));
        };
        let retired = record.state == HostedState::Retired;
        let (target, fence) = if let Some(core) = CoreExecution::of(record) {
            if matches!(proof, ExplicitProof::Idle(_)) {
                return Err(Refused("idle cleanup is unavailable on this host".into()));
            }
            let fence = match never_started {
                Some(asked) => {
                    asked
                        .fence(shared, channel, record, || core.fence())
                        .await?
                }
                None => core
                    .fence()
                    .map_err(|error| Refused(format!("{error:?}")))?,
            };
            let target = if retired {
                CloseTarget::Retired
            } else {
                CloseTarget::Core(core)
            };
            (target, Arc::new(fence))
        } else if placed_pending && !retired {
            if let Some(asked) = never_started {
                asked.qualify(shared, channel, true).await?;
            }
            let target = herdr_endpoints()
                .placed_pending_target(record)
                .ok_or_else(|| Refused("missing placed Pending endpoint".into()))?;
            let (fence, created) = never_started::placed_fence(channel, record, &target)?;
            (
                CloseTarget::Placed(Box::new(target), created),
                Arc::new(fence),
            )
        } else if retired {
            let probe = herdr_endpoints()
                .retired_probe(record)
                .ok_or_else(|| Refused("missing retired endpoint".into()))?;
            let (fence, proof) = tokio::task::spawn_blocking(move || probe.confirm())
                .await
                .map_err(|error| Indeterminate(error.to_string()))?
                .map_err(|error| {
                    if error.retryable() {
                        Indeterminate(format!("{error:?}"))
                    } else {
                        Refused(format!("{error:?}"))
                    }
                })?;
            if !proof.matches(record) {
                return Err(Refused("retired execution changed".into()));
            }
            (CloseTarget::Retired, Arc::new(fence))
        } else {
            let target = herdr_endpoints()
                .target(record)
                .ok_or_else(|| Refused("missing launch evidence".into()))?;
            let target = if *proof == ExplicitProof::ByPane {
                target.verified_by_pane()
            } else {
                target
            };
            let shut = match never_started {
                Some(asked) => {
                    let shut = || target.termination_fence();
                    asked.fence(shared, channel, record, shut).await
                }
                None => target
                    .termination_fence()
                    .map_err(|error| Refused(format!("{error:?}"))),
            };
            (CloseTarget::Recorded(target), Arc::new(shut?))
        };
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
            (owners.effects().drive)(shared, &owner, &id)
                .await
                .map_err(failure)?;
        }
        return Ok(true);
    }
    if let Some(claim) = claim {
        let id = claim.attempt().clone();
        claim.record_ended().await.map_err(failure)?;
        let turn = turn.ok_or_else(|| failure("native terminated turn is unconfirmed".into()))?;
        let row =
            super::inflight::load_inflight_state_read_only_result(&shared.provider, channel.get())
                .map_err(failure)?;
        if row.as_ref().is_some_and(|row| {
            row.effective_finalizer_turn_id() != turn.key.user_msg_id
                || row.turn_nonce.as_deref() != turn.nonce()
                || row.hosted_execution_nonce.as_deref() != Some(execution.execution_nonce.as_str())
        }) {
            return Err(failure("native terminated row changed".into()));
        }
        (owners.effects().cancel)(&owner, &id, row.as_ref())
            .await
            .map_err(failure)?;
        (owners.effects().drive)(shared, &owner, &id)
            .await
            .map_err(failure)?;
        return Ok(true);
    }
    Ok(false)
}

async fn end_recorded<C, F>(
    target: HerdrTarget,
    (pool, row, record): (&PgPool, &HostedObservation, &HostedExecution),
    (fence, unsent): (&Arc<TerminationFence>, UnsentClose),
    idle: Option<(&str, &HostedIdleGuard)>,
    resume: Option<(&SharedData, &ProviderKind, ChannelId)>,
    unoccupied: C,
) -> Result<(), TerminationResult>
where
    C: Fn() -> F,
    F: std::future::Future<Output = bool>,
{
    use TerminationResult::{Indeterminate, Refused};
    let read_target = target.clone();
    match tokio::task::spawn_blocking(move || read_target.revalidate_termination_reads()).await {
        Ok(Ok(_)) => {}
        other => return Err(Refused(format!("termination provenance: {other:?}"))),
    }
    let view = herdr_endpoints()
        .view(record)
        .ok_or_else(|| Refused("no local endpoint".into()))?;
    let read = record.clone();
    let ended = tokio::task::spawn_blocking(move || view.ended(&read, &view.read_execution()))
        .await
        .map_err(|error| Indeterminate(error.to_string()))?;
    if let Some((shared, provider, channel)) = resume {
        require_resume_idle(shared, provider, channel, &record.execution_nonce).await?;
    }
    if let Some(idle) = idle {
        idle_cleanup::before_close(pool, record, idle, &target, ended, &unoccupied)
            .await
            .map_err(Refused)?;
    }
    let unsent = if !ended || idle.is_none() {
        unsent.disarm();
        None
    } else {
        Some(unsent)
    };
    if !ended {
        close_fenced(&target, CloseAuthority::Operator, fence).await?;
    }
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_CLOSE).await;
    if let Some(unsent) = unsent {
        read_end(target, record.clone()).await?;
        if let Some(idle) = idle {
            idle_cleanup::current(pool, record, idle, "before_retirement", unoccupied)
                .await
                .map_err(Refused)?;
        }
        unsent.disarm();
    } else {
        read_end_after_close(target, record.clone()).await?;
    }
    retire_confirmed(pool, row, record).await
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
        let episode = fence.episode();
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
    provider: &ProviderKind,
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
            || snapshot.pending_user_dispatch.is_some()
            || snapshot.clear_takes_injection_reservation
            || snapshot.v2_queue.is_some_and(|(depth, _)| depth != 0)
            || !snapshot.intervention_queue.is_empty()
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
    matches!(
        super::inflight::legacy_channel_state_result(provider, channel.get()),
        Ok(None)
    )
}

/// The service's one close. A close that cannot have reached Herdr reopens the fence; the socket
/// work stays off the async executor.
async fn close_fenced(
    target: &HerdrTarget,
    authority: CloseAuthority,
    fence: &Arc<TerminationFence>,
) -> Result<(), TerminationResult> {
    let (close_target, close_fence) = (target.clone(), fence.clone());
    let result = tokio::task::spawn_blocking(move || {
        terminate_fenced(close_target, &close_fence, authority)
    })
    .await
    .map_err(|e| TerminationResult::Indeterminate(e.to_string()))?;
    sent_close(result, fence)
}

fn sent_close(
    result: HerdrTerminateResult,
    fence: &TerminationFence,
) -> Result<(), TerminationResult> {
    if !matches!(
        result,
        HerdrTerminateResult::Acknowledged | HerdrTerminateResult::Indeterminate(_)
    ) {
        fence.reopen();
        return Err(TerminationResult::Close(result));
    }
    Ok(())
}

pub(crate) async fn close_execution(
    record: &HostedExecution,
    holds: impl std::future::Future<Output = bool>,
    authority: CloseAuthority,
) -> Result<Arc<TerminationFence>, TerminationResult> {
    use TerminationResult::Refused;
    if !authority.enabled() {
        return Err(TerminationResult::Disabled);
    }
    if let Some(core) = CoreExecution::of(record) {
        let fence = Arc::new(core.fence().map_err(|e| Refused(format!("{e:?}")))?);
        let unsent = UnsentClose(Some(fence.clone()));
        if !holds.await {
            return Err(Refused("row changed under fence".into()));
        }
        end_core(core, unsent).await?;
        return Ok(fence);
    }
    let target = match &authority {
        CloseAuthority::Operator => herdr_endpoints()
            .target(record)
            .ok_or_else(|| Refused("missing launch evidence".into()))?,
        CloseAuthority::Replacement(proof) => {
            (proof.pane().cloned()).ok_or_else(|| Refused("missing launch evidence".into()))?
        }
        CloseAuthority::Expired(_) => return Err(Refused("missing expiry target".into())),
    };
    close_target_execution(record, target, holds, authority).await
}

async fn close_target_execution(
    record: &HostedExecution,
    target: HerdrTarget,
    holds: impl std::future::Future<Output = bool>,
    authority: CloseAuthority,
) -> Result<Arc<TerminationFence>, TerminationResult> {
    use TerminationResult::Refused;
    let fence = match target.termination_fence() {
        Ok(fence) => Arc::new(fence),
        Err(e) => return Err(Refused(format!("{e:?}"))),
    };
    let unsent = UnsentClose(Some(fence.clone()));
    if !holds.await {
        return Err(Refused("row changed under fence".into()));
    }
    let read_target = target.clone();
    match tokio::task::spawn_blocking(move || read_target.revalidate_termination_reads()).await {
        Ok(Ok(_)) => {}
        other => return Err(Refused(format!("termination provenance: {other:?}"))),
    }
    unsent.disarm();
    close_fenced(&target, authority, &fence).await?;
    read_end_after_close(target, record.clone()).await?;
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

/// The operator route's entry. The switch is read before any IO; the service then runs on a
/// detached task so a dropped request cannot stop it between its close and its settlement.
pub async fn terminate_registered_herdr(
    registry: &(impl ChannelRuntimeLookup + ?Sized),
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
        verify_by_pane: request.proof == ExplicitProof::ByPane,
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
        terminate_explicit_herdr(request, shared, &pool).await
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

pub trait UnownedIdleRuntime: Send + Sync {
    fn transitions(&self) -> Result<Vec<tokio::sync::OwnedMutexGuard<()>>, &'static str>;
    fn unoccupied(&self) -> impl std::future::Future<Output = bool> + Send;
}

pub enum IdleRuntime<U> {
    Owned(Arc<SharedData>),
    Unowned(U),
}

pub async fn terminate_idle_herdr<U, F>(
    pool: PgPool,
    key: String,
    guard: HostedIdleGuard,
    resolve: impl FnOnce(ProviderKind, ChannelId) -> F + Send,
) -> TerminationResult
where
    U: UnownedIdleRuntime + 'static,
    F: std::future::Future<Output = Result<IdleRuntime<U>, String>> + Send,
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
        verify_by_pane: false,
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
                terminate_explicit_herdr(request, shared, &pool).await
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
    scope: &impl UnownedIdleRuntime,
) -> Result<(), TerminationResult> {
    use TerminationResult::{Indeterminate, Refused};
    let HostedRecord::Known(record) = &row.record else {
        return Err(Refused("unknown execution".into()));
    };
    if record.state != HostedState::Bound
        || record.execution_nonce != request.execution_nonce
        || local_node().as_deref() != Some(record.owner.owner_node.as_str())
        || record
            .location
            .as_ref()
            .is_none_or(|l| l.execution_node != record.owner.owner_node)
    {
        return Err(Refused("execution identity differs".into()));
    }
    let transitions = scope.transitions().map_err(|why| Refused(why.into()))?;
    guard_child_close(pool, &row).await.map_err(Refused)?;
    let target = herdr_endpoints()
        .target(record)
        .ok_or_else(|| Refused("missing launch evidence".into()))?;
    let fence = Arc::new(
        target
            .termination_fence()
            .map_err(|error| Refused(format!("{error:?}")))?,
    );
    let unsent = UnsentClose(Some(fence.clone()));
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_FENCE).await;
    if load(pool, &request.session_key).await.as_ref() != Ok(&row) {
        return Err(Refused("row changed under fence".into()));
    }
    end_recorded(
        target,
        (pool, &row, record),
        (&fence, unsent),
        Some((&request.session_key, guard)),
        None,
        || scope.unoccupied(),
    )
    .await?;
    if release_hold(&record.execution_nonce) != HoldRelease::Released {
        return Err(Indeterminate("retired but hold release incomplete".into()));
    }
    let marked = hosted_execution::http_force::disconnect_retired_pg(
        pool,
        row.session_id(),
        record,
        None,
        true,
    )
    .await
    .map_err(Indeterminate)?;
    if !marked {
        return Err(Indeterminate("retired idle session changed".into()));
    }
    let mut retired = record.clone();
    retired.state = HostedState::Retired;
    if let Err(why) = crate::services::herdr_launch::runtime_marker::clear_retired(&retired).await {
        tracing::warn!(nonce = %retired.execution_nonce, %why, "herdr terminate: retired runtime hint kept");
    }
    drop(transitions);
    Ok(())
}

/// The runtime owning the row's channel; a refusal here took and wrote nothing.
async fn runtime_of(
    registry: &(impl ChannelRuntimeLookup + ?Sized),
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

/// One result record per run, written where the run ends so a dropped request still leaves it.
struct Logged {
    key: String,
    nonce: String,
    reason: String,
    idle: bool,
    /// The operator asked for the pane proof to stand in for an absent marker.
    verify_by_pane: bool,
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
        let verify_by_pane = self.verify_by_pane;
        if self.idle && *result == TerminationResult::Retired {
            tracing::info!(target: "agentdesk::herdr_terminate", %session_key, %execution_nonce,
                %reason, verify_by_pane, result = %"terminated", %detail, elapsed_ms,
                "herdr terminate finished");
        } else if *result == TerminationResult::Retired {
            tracing::info!(target: "agentdesk::herdr_terminate", %session_key, %execution_nonce,
                %reason, verify_by_pane, result = name, %detail, elapsed_ms,
                "herdr terminate finished");
        } else {
            tracing::warn!(target: "agentdesk::herdr_terminate", %session_key, %execution_nonce,
                %reason, verify_by_pane, result = name, %detail, elapsed_ms,
                "herdr terminate finished");
        }
    }
}

/// Queue access for settlement-window tests that live outside the discord module.
#[cfg(any(test, feature = "test-support"))]
pub mod test_queue {
    use super::{Arc, ChannelId, ProviderKind, SharedData};
    use serenity::model::id::{MessageId, UserId};

    pub const ORIGINAL: &str = "original input preserved";

    pub async fn queue_original(shared: &Arc<SharedData>, channel: ChannelId) {
        let provider = ProviderKind::Claude;
        let prompt = super::super::Intervention {
            author_id: UserId::new(7),
            author_is_bot: false,
            message_id: MessageId::new(61),
            queued_generation: super::super::runtime_store::process_generation(),
            source_message_ids: vec![MessageId::new(61)],
            source_message_queued_generations: Vec::new(),
            source_text_segments: Vec::new(),
            text: ORIGINAL.into(),
            mode: super::super::InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        };
        shared
            .mailbox(channel)
            .replace_queue(
                vec![prompt],
                super::super::queue_persistence_context(shared, &provider, channel),
            )
            .await;
    }

    /// The idle-queue dequeue a kickoff performs; `None` means nothing may start yet.
    pub async fn take_queued(shared: &Arc<SharedData>, channel: ChannelId) -> Option<String> {
        super::super::idle_queue_take_next_soft_if_ready(shared, &ProviderKind::Claude, channel)
            .await
            .intervention
            .map(|intervention| intervention.text)
    }

    pub async fn queued_texts(shared: &Arc<SharedData>, channel: ChannelId) -> Vec<String> {
        let state = shared.mailbox(channel).snapshot().await;
        state
            .intervention_queue
            .iter()
            .map(|i| i.text.clone())
            .collect()
    }
}

/// An active turn for settlement tests that live outside the discord module.
#[cfg(any(test, feature = "test-support"))]
pub mod test_turn {
    use super::super::inflight::{InflightTurnState, RelayOwnerKind, save_inflight_state};
    use super::super::turn_finalizer::CompletionAdmissionPlan;
    use super::{
        Arc, CancelToken, ChannelId, FinalizeContext, FinalizeOutcome, ProviderKind, SharedData,
        TerminalEvent, TurnKey,
    };
    use serenity::model::id::{MessageId, UserId};
    use std::sync::atomic::Ordering;

    pub async fn start_without_inflight(
        shared: &Arc<SharedData>,
        provider: ProviderKind,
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
        shared
            .turn_finalizer
            .register_start_with_completion_admission(
                key(shared, channel, id, nonce),
                provider,
                RelayOwnerKind::Watcher,
                CompletionAdmissionPlan::AfterTerminalProjectionAndDispositionSettled,
                shared,
            );
        token
    }

    pub async fn start(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        id: u64,
        nonce: &str,
    ) -> Arc<CancelToken> {
        let token = start_without_inflight(shared, ProviderKind::Claude, channel, id, nonce).await;
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            channel.get(),
            None,
            7,
            id,
            id + 1,
            "original prompt".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some(nonce.into());
        save_inflight_state(&row).unwrap();
        token
    }

    fn key(shared: &SharedData, channel: ChannelId, id: u64, nonce: &str) -> TurnKey {
        TurnKey::new(channel, id, shared.restart.current_generation).with_episode_nonce(Some(nonce))
    }

    /// A natural terminal settles turn `nonce`, releasing exactly `token`.
    pub async fn finish_naturally(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        id: u64,
        nonce: &str,
        token: &Arc<CancelToken>,
    ) {
        let outcome = shared
            .turn_finalizer
            .submit_terminal(
                key(shared, channel, id, nonce),
                ProviderKind::Claude,
                TerminalEvent::Complete,
                FinalizeContext::watcher(),
                shared.clone(),
            )
            .await;
        assert!(
            matches!(&outcome, FinalizeOutcome::Finalized { removed_token: Some(t), .. } if Arc::ptr_eq(t, token)),
            "the natural terminal releases exactly this turn"
        );
    }

    /// The channel's active token; a mailbox that does not answer fails the test.
    pub async fn active(shared: &SharedData, channel: ChannelId) -> Option<Arc<CancelToken>> {
        let mailbox = shared.mailboxes.peek(channel)?;
        mailbox.cancel_token().await.expect("mailbox answers")
    }

    /// Whether the channel's registered mailbox actor still answers a read.
    pub async fn answers(shared: &SharedData, channel: ChannelId) -> bool {
        let Some(mailbox) = shared.mailboxes.peek(channel) else {
            return false;
        };
        mailbox.try_snapshot().await.is_ok()
    }

    /// The persisted inflight turn's message id and nonce.
    pub fn inflight(channel: ChannelId) -> Option<(u64, Option<String>)> {
        super::super::inflight::load_inflight_state_read_only(&ProviderKind::Claude, channel.get())
            .map(|row| (row.effective_finalizer_turn_id(), row.turn_nonce))
    }

    /// The next finalize on this thread fails before releasing its token.
    pub fn arm_settlement_panic() {
        super::super::turn_finalizer::arm_finalize_panic_once_for_test();
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "herdr_terminate/route_fixture_test_support.rs"]
pub mod route_tests;

#[cfg(test)]
#[path = "herdr_terminate_tests.rs"]
mod tests;
