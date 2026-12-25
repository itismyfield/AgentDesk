//! The restart command consumes the existing exact termination and preserves waiting input.
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::{FutureExt, future::BoxFuture};
use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::super::super::SharedData;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    resume_plan::{self, OperatorSource, OperatorTarget},
};
use crate::services::codex::herdr_turn::restart_intent::moved_conversation;
use crate::services::discord::external_adopt::EXTERNAL_OWNED_NOTICE;
use crate::services::discord::health::health_port::{
    HostedResumeError, HostedResumeRequest, HostedResumeResult,
};
use crate::services::discord::herdr_terminate::http_force::{self, Released};
use crate::services::discord::herdr_terminate::{
    self, OperatorTerminate, RetiredExclusion, TerminationResult,
};
use crate::services::discord::queue_io::input_owner::restart_gate::{self, Gate};
use crate::services::discord::queue_io::input_owner::restart_seed::{
    self as seed, Admitted, Seed, SeedStatus,
};
use crate::services::discord::queue_io::waiting_inputs::list_waiting_inputs;
use crate::services::discord::turn_finalizer::active_supply::restart_ended;
use crate::services::herdr_launch::clear_epoch::{self, Epoch};
use crate::services::provider::ProviderKind;
use crate::services::session_host::terminal_switch::Switch;
use crate::services::session_host::thread_host::order;
use crate::services::turn_orchestrator::restart_operation::Operation;

const FAILED: &str = "기존 세션의 종료를 확인하지 못했습니다.\n인사말 turn은 시작하지 못했습니다.";
const UNMOVED: &str =
    "터미널 엔진을 바꾸지 않았습니다. 이어 갈 대화를 확인하지 못해 현재 세션을 그대로 둡니다.";
const UNSAVED: &str =
    "터미널 엔진을 바꾸지 않았습니다. 전환 기록을 저장하지 못해 현재 세션을 그대로 둡니다.";
const REFUSED: &str = "세션을 재시작하지 않았습니다. 현재 세션을 안전하게 확인할 수 없습니다.";

pub(super) async fn run<Warn, WarnFut, Say, SayFut>(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    (id, command, requester): (&str, &'static str, &str),
    switch: Option<Switch>,
    warn: Warn,
    say: Say,
) -> Result<(), super::Error>
where
    Warn: FnOnce() -> WarnFut,
    WarnFut: std::future::Future<Output = Result<(), super::Error>>,
    Say: FnOnce(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), super::Error>>,
{
    let operation = match Operation::new(provider.as_str(), &shared.token_hash, channel.get(), id) {
        Ok(operation) => operation,
        Err(_) => return say(refused(switch.is_some(), REFUSED.into())).await,
    };
    if let Some(response) = restart_gate::completed(&operation) {
        return say(response).await;
    }
    let gate = match Gate::begin(&shared, channel) {
        Ok(gate) => gate,
        Err(_) => {
            drop(switch);
            let held = restart_gate::held(&shared, channel);
            let waited = restart_gate::wait_completed(&operation).await;
            return say(waited.unwrap_or_else(|| busy(held))).await;
        }
    };
    if let Some(response) = restart_gate::completed(&operation) {
        return say(response).await;
    }
    let epoch = clear_epoch::snapshot(provider.as_str(), &shared.token_hash, channel.get());
    let mailbox = shared.mailbox(channel);
    // The operation's own ticket is read before the current row gives it any new context, and
    // a request that ends nothing is answered without the loss warning.
    let settled = match Seed::prior(&mailbox, &operation).await {
        Ok(SeedStatus::Absent) | Err(_) => match select(&shared, &provider, channel).await {
            Selected::Refused(response) => Err(response),
            Selected::Unread => Err(REFUSED.into()),
            Selected::Vacant => Ok(None),
            Selected::Target(target) => Ok(Some(target)),
        },
        Ok(status) => Err(format!(
            "이미 처리한 재시작 요청입니다.\n{}",
            greeting(status)
        )),
    };
    let target = match settled {
        Ok(target) => target,
        Err(response) => {
            let response = refused(switch.is_some(), response);
            restart_gate::remember(&operation, response.clone());
            report(&provider, channel, (command, requester, ""), "refused");
            drop(gate);
            return say(response).await;
        }
    };
    if target.as_ref().is_some_and(|target| target.live()) {
        warn().await?;
    }
    let requester = requester.to_string();
    let at = target.as_ref().and_then(|it| it.record.location.as_ref());
    let host = at.map(|at| at.host.clone()).unwrap_or_default();
    let (answer, answered) = tokio::sync::oneshot::channel::<()>();
    let (result, finished) = tokio::sync::oneshot::channel();
    let outcome = switch.as_ref().map(|switch| switch.outcome.clone());
    let switching = outcome.is_some();
    tokio::spawn(async move {
        let request = Request {
            shared,
            channel,
            epoch,
            operation: operation.clone(),
            by: (command, requester.clone()),
            target,
            switch,
        };
        let (response, failed) = std::panic::AssertUnwindSafe(restart(request))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| (refused(switching, FAILED.into()), None));
        // The detached worker remembers the result before delivery can resume.
        restart_gate::remember(&operation, response.clone());
        let ended = if failed.is_some() {
            "failed"
        } else {
            "answered"
        };
        report(&provider, channel, (command, &requester, &host), ended);
        if let Some(outcome) = outcome {
            let _cleared = order(channel.get()).await;
            let inputs = list_waiting_inputs(&mailbox).await;
            let waiting = inputs.is_ok_and(|inputs| inputs.iter().any(|it| !it.retained()));
            outcome.waiting.store(waiting, Ordering::Release);
        }
        let _ = result.send(response);
        // A failed restart answers first and withdraws its greeting after: a crash in between
        // leaves the greeting to its permit's refusal, never to a silent end.
        if let Some(seed) = failed {
            let _ = answered.await;
            seed.withdraw(&mailbox).await;
        }
        drop(gate);
    });
    let response = finished.await;
    let said = say(response.unwrap_or_else(|_| refused(switching, FAILED.into()))).await;
    drop(answer);
    said
}

fn busy(held: Option<std::time::Duration>) -> String {
    match held {
        Some(held) => format!(
            "다른 재시작 요청을 처리하고 있습니다({}초 경과).",
            held.as_secs()
        ),
        None => "다른 재시작 요청을 처리하고 있습니다.".into(),
    }
}

fn report(provider: &ProviderKind, channel: ChannelId, by: (&str, &str, &str), outcome: &str) {
    tracing::info!(
        event = "discord_restart_triggered",
        channel_id = channel.get(),
        user_name = %by.1,
        command = %by.0,
        provider = provider.as_str(),
        host = %by.2,
        outcome,
    );
}

struct Request {
    shared: Arc<SharedData>,
    channel: ChannelId,
    epoch: Epoch,
    operation: Operation,
    by: (&'static str, String),
    target: Option<Box<Target>>,
    switch: Option<Switch>,
}

/// The canonical row a restart acts on.
pub(in crate::services::discord::commands) enum Selected {
    Unread,
    /// No execution to end: the greeting's own turn launches the session.
    Vacant,
    Refused(String),
    Target(Box<Target>),
}

pub(in crate::services::discord::commands) struct Target {
    pub(in crate::services::discord::commands) pool: PgPool,
    row: hosted_execution::HostedObservation,
    pub(in crate::services::discord::commands) record: hosted_execution::HostedExecution,
    pub(in crate::services::discord::commands) key: String,
    pub(in crate::services::discord::commands) dispatch: Option<String>,
}

impl Target {
    /// Whether an execution is still to be ended; a retired row only gets the greeting.
    fn live(&self) -> bool {
        self.record.state != HostedState::Retired
    }
}

const UNPLACED: &str = "세션을 재시작하지 않았습니다. 새 세션의 생성 응답을 아직 확인하지 못했습니다.\n메시지를 보내면 기존 경로가 이 상태를 해결합니다.";

pub(in crate::services::discord::commands) async fn select(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Selected {
    let Some(pool) = shared.pg_pool.as_ref().cloned() else {
        return Selected::Refused(REFUSED.into());
    };
    let channel_key = channel.get().to_string();
    let row = match hosted_execution::load_hosted_execution_pg(
        &pool,
        HostedLookupKey::Canonical {
            provider: provider.as_str(),
            identity: CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &channel_key,
            },
        },
    )
    .await
    {
        HostedLookup::Found(row) => row,
        HostedLookup::Missing => return Selected::Vacant,
        HostedLookup::Unknown(_) => return Selected::Unread,
        HostedLookup::Conflict(_) => return Selected::Refused(REFUSED.into()),
    };
    let record = match &row.record {
        HostedRecord::Known(record) if record.external().is_some() => {
            return Selected::Refused(EXTERNAL_OWNED_NOTICE.into());
        }
        HostedRecord::Known(record) => record,
        // A row no Herdr execution ever held: the greeting's own turn launches or migrates it.
        HostedRecord::Legacy => return Selected::Vacant,
        _ => return Selected::Refused(REFUSED.into()),
    };
    if record.owner.provider != provider.as_str()
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != channel_key
    {
        return Selected::Refused(REFUSED.into());
    }
    if record.location.is_none() && record.state != HostedState::Retired {
        return Selected::Refused(UNPLACED.into());
    }
    // Another node's execution is refused here, before any warning or greeting.
    let local = crate::config::session_hosts::local_node();
    let foreign = Some(record.owner.owner_node.as_str()) != local.as_deref()
        || (record.location.as_ref())
            .is_some_and(|at| at.execution_node != record.owner.owner_node);
    if foreign {
        return Selected::Refused(REFUSED.into());
    }
    let key =
        match sqlx::query_scalar::<_, String>("SELECT session_key FROM sessions WHERE id = $1")
            .bind(row.session_id())
            .fetch_one(&pool)
            .await
        {
            Ok(key) => key,
            Err(_) => return Selected::Unread,
        };
    let dispatch =
        match hosted_execution::http_force::active_dispatch_pg(&pool, row.session_id()).await {
            Ok(dispatch) => dispatch,
            Err(_) => return Selected::Unread,
        };
    let record = record.clone();
    Selected::Target(Box::new(Target {
        pool,
        row,
        record: *record,
        key,
        dispatch,
    }))
}

/// The response, and the greeting this request must withdraw once that response was said.
async fn restart(request: Request) -> (String, Option<Seed>) {
    let Request {
        shared,
        channel,
        epoch,
        operation,
        by,
        target,
        switch,
    } = request;
    let epoch = Arc::new(epoch);
    let mailbox = shared.mailbox(channel);
    let switching = switch.is_some();
    // The turn captured now decides whether the row's dispatch is this restart's to detach.
    let expected = match target.as_deref().filter(|target| target.live()) {
        Some(target) => {
            let expect = herdr_terminate::restart_recovery::expected_for_restart;
            match expect(&shared, &target.record, target.dispatch.clone()).await {
                Ok(expected) => Some(expected),
                Err(result) => return (refused(switching, failure(result)), None),
            }
        }
        None => None,
    };
    let mut seed = match switching {
        true => Err("a terminal switch needs no greeting".into()),
        false => Seed::of(&mailbox, &operation).await,
    };
    let owned = expected
        .as_ref()
        .filter(|expected| expected.captured_dispatch);
    let against = seed::Target {
        nonce: target.as_ref().map(|t| t.record.execution_nonce.as_str()),
        dispatch: owned.and_then(|expected| expected.dispatch.as_deref()),
    };
    #[cfg(test)]
    if let Some(probe) = PROBES.with(|slot| slot.borrow_mut().before_seed.take()) {
        probe().await;
    }
    let admitted = match seed.as_mut() {
        Ok(seed) => seed.admit(&mailbox, (by.0, &by.1), against).await,
        Err(reason) => Admitted::Refused(reason.clone()),
    };
    let (mut seed, own, mut absent) = match (admitted, seed) {
        (Admitted::Conflict, _) => return (REFUSED.into(), None),
        (Admitted::Created, Ok(seed)) => (Some(seed), true, None),
        (Admitted::Joined, Ok(seed)) => (Some(seed), false, None),
        (Admitted::Unconfirmed, Ok(seed)) => (Some(seed), true, Some(true)),
        (Admitted::Refused(reason), _) | (_, Err(reason)) => {
            tracing::info!(%reason, "restart goes on without a greeting");
            (None, false, Some(false))
        }
    };
    let moved = match (&switch, &target) {
        (Some(_), Some(target)) => {
            let (record, id) = (target.record.clone(), operation.seed_identity().1);
            tokio::task::spawn_blocking(move || moved_conversation(&record, id))
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
        }
        _ => Ok(None),
    };
    let moving = match (moved, switch) {
        (Ok(resume), Some(switch)) => switch
            .begin(resume)
            .await
            .map(Some)
            .map_err(|why| (UNSAVED, why)),
        (Ok(_), None) => Ok(None),
        (Err(why), _) => Err((UNMOVED, why)),
    };
    let moving = match moving {
        Ok(moving) => moving,
        Err((said, why)) => {
            tracing::warn!(%why, channel_id = channel.get(), "terminal switch refused");
            return (said.into(), seed.filter(|_| own));
        }
    };
    let ended = match target {
        None => Ok(Applied::Vacant),
        // Already retired: nothing is ended again; the greeting's permit detaches what is left.
        Some(target) => match expected {
            Some(expected) => terminate(&shared, *target, expected, Arc::clone(&epoch)).await,
            None => Ok(Applied::Retired),
        },
    };
    // An unconfirmed commit is settled under the same ticket once the old execution is decided.
    if absent == Some(true)
        && let Some(seed) = seed.as_mut()
    {
        let again = seed::Target {
            nonce: None,
            dispatch: None,
        };
        match seed.admit(&mailbox, (by.0, &by.1), again).await {
            Admitted::Created | Admitted::Joined => absent = None,
            _ => {}
        }
    }
    let status = match &seed {
        Some(seed) if absent.is_none() => seed.status(&mailbox).await.ok(),
        _ => None,
    };
    #[cfg(test)]
    if let Some(probe) = PROBES.with(|slot| slot.borrow_mut().seed_admitted.take()) {
        probe().await;
    }
    // Include no-close requests and admission retries: clear may finish before either commit.
    let ended = ended.map(|applied| {
        if epoch.unchanged() {
            applied
        } else {
            Applied::Cleared
        }
    });
    if let Some(moving) = moving {
        let ended = matches!(
            &ended,
            Ok(Applied::Vacant | Applied::Retired | Applied::Ended | Applied::Pending)
        );
        moving.settle(ended).await;
    }
    match ended {
        Ok(Applied::Cleared) => {
            if let Some(seed) = seed.take().filter(|_| own) {
                // A vacant row cannot refuse a late greeting; keep delivery gated until removal.
                while let Err(error) = seed.withdraw_confirmed(&mailbox).await {
                    tracing::warn!(%error, channel_id = channel.get(), "clear waits for restart greeting withdrawal");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
            (Applied::Cleared.response().into(), None)
        }
        Ok(applied) if switching => (applied.response().into(), None),
        Ok(applied) => {
            let greeting = match (status, absent) {
                (Some(status), _) => greeting(status),
                (None, Some(true)) => "인사말 등록을 확인하지 못했습니다.",
                (None, _) => "인사말 turn은 시작하지 못했습니다.",
            };
            (format!("{}\n{greeting}", applied.response()), None)
        }
        Err(response) => (refused(switching, response), seed.filter(|_| own)),
    }
}

fn greeting(status: SeedStatus) -> &'static str {
    match status {
        SeedStatus::Queued | SeedStatus::Attempt => "인사말을 대기열에 등록했습니다.",
        SeedStatus::Settled => "인사말 turn이 시작됐습니다.",
        SeedStatus::Retained => "인사말 turn을 시작하지 못했습니다. 실패 알림을 확인해 주세요.",
        SeedStatus::Gone | SeedStatus::Absent => "인사말 turn은 시작하지 못했습니다.",
    }
}

/// Ends the exact old execution, or finishes one that already ended, and runs the postlude.
async fn terminate(
    shared: &Arc<SharedData>,
    target: Target,
    expected: http_force::Expected,
    epoch: Arc<Epoch>,
) -> Result<Applied, String> {
    let id = target.row.session_id();
    let pool = target.pool.clone();
    let runtime = shared.clone();
    let applied = end_exact(shared, target, expected, ("restart", None), move |held| {
        async move { apply(&runtime, held, &pool, id, &epoch).await }.boxed()
    })
    .await
    .map_err(failure)?;
    match applied {
        Applied::Failed => Err(Applied::Failed.response().into()),
        applied => Ok(applied),
    }
}

async fn end_exact<T, P>(
    shared: &Arc<SharedData>,
    target: Target,
    expected: http_force::Expected,
    (reason, mut transition): (&str, Option<tokio::sync::OwnedMutexGuard<()>>),
    postlude: P,
) -> Result<T, TerminationResult>
where
    T: Released,
    P: for<'a> FnOnce(&'a RetiredExclusion) -> BoxFuture<'a, T> + Send + 'static,
{
    let Target {
        pool,
        row,
        record,
        key,
        ..
    } = target;
    let registry = shared
        .health_registry()
        .ok_or_else(|| TerminationResult::Refused(REFUSED.into()))?;
    let request = || OperatorTerminate {
        session_key: key.clone(),
        execution_nonce: record.execution_nonce.clone(),
    };
    let recovered = herdr_terminate::restart_recovery::recover_ended_with_transition(
        request(),
        expected.clone(),
        shared.clone(),
        &pool,
        &mut transition,
    )
    .await?;
    if let Some(held) = recovered {
        tracing::info!(
            sessions_row = row.session_id(),
            reason,
            "finished an execution that had already ended"
        );
        let applied = postlude(&held).await;
        drop(held);
        return Ok(applied.released().await);
    }
    let (result, applied) = http_force::terminate_for_http_with_transition(
        registry.as_ref(),
        pool,
        (request(), expected),
        reason,
        transition.map(|guard| (shared.clone(), guard)),
        postlude,
    )
    .await;
    applied.ok_or(result)
}

struct Rebound(Result<HostedResumeResult, HostedResumeError>);

impl Released for Rebound {}

pub(in crate::services::discord) async fn resume(
    shared: Arc<SharedData>,
    request: HostedResumeRequest,
    transition: tokio::sync::OwnedMutexGuard<()>,
) -> Result<HostedResumeResult, HostedResumeError> {
    tokio::spawn(resume_inner(shared, request, transition))
        .await
        .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?
}

fn resume_refusal() -> HostedResumeError {
    HostedResumeError::HostUnsupported(
        "the exact Herdr execution or resume proof is unverified".into(),
    )
}

fn resume_close_error(result: TerminationResult) -> HostedResumeError {
    if matches!(&result, TerminationResult::Refused(reason) if reason == "resume channel is busy or unverified")
    {
        return HostedResumeError::ActiveTurn;
    }
    let (_, detail) = result.outcome();
    HostedResumeError::HostUnsupported(detail.to_string())
}

async fn resume_inner(
    shared: Arc<SharedData>,
    request: HostedResumeRequest,
    transition: tokio::sync::OwnedMutexGuard<()>,
) -> Result<HostedResumeResult, HostedResumeError> {
    let channel = request.channel;
    let provider = &request.provider;
    let gate = Gate::begin(&shared, channel).map_err(|_| HostedResumeError::TransitionBusy)?;
    let epoch = clear_epoch::snapshot(provider.as_str(), &shared.token_hash, channel.get());
    if !epoch.unchanged() {
        return Err(HostedResumeError::TransitionBusy);
    }
    use crate::domain::provider::SessionFile::*;
    let agy = *provider == ProviderKind::Antigravity;
    let method = provider
        .session_feature(|f| f.resume)
        .map_err(|_| resume_refusal())?;
    let target = match select(&shared, provider, channel).await {
        Selected::Target(target) => target,
        Selected::Vacant if agy => return Err(HostedResumeError::NoPreviousSession),
        _ => return Err(resume_refusal()),
    };
    if target.dispatch.is_some() {
        return Err(HostedResumeError::ActiveTurn);
    }
    let placed = target.record.location.as_ref().is_some_and(|location| {
        location.execution_node == request.execution_node
            && location.endpoint_config_key == request.endpoint_key
    });
    if target.row.session_id() != request.row_id
        || crate::domain::session_identity::tmux_name_from_session_key(&request.key).as_deref()
            != Some(&target.record.owner.logical_key)
        || !matches!(
            target.record.state,
            HostedState::Bound | HostedState::Retired
        )
        || !(placed || agy && !target.live())
        || agy
            && crate::services::turn_host::expected_owner(
                provider,
                channel.get(),
                Some(&request.key),
            )
            .as_ref()
                != Some(&target.record.owner)
    {
        return Err(resume_refusal());
    }
    herdr_terminate::require_resume_idle(&shared, channel, &target.record.execution_nonce)
        .await
        .map_err(resume_close_error)?;
    match (agy, method) {
        (true, Conversations) => return resume_agy(&shared, &target, &request, &epoch).await,
        (false, Projects | Rollouts) => (),
        _ => return Err(resume_refusal()),
    }
    let logical = target.record.owner.logical_key.clone();
    let expected_logical = logical.clone();
    let host_clear = tokio::task::spawn_blocking(move || {
        use crate::services::session_host::{HostKindMarker, read_host_kind_marker};
        matches!(
            read_host_kind_marker(&logical),
            HostKindMarker::Absent | HostKindMarker::Known(_)
        )
    })
    .await
    .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?;
    if !host_clear {
        return Err(resume_refusal());
    }
    let (pin, auto) = prepare_resume_target(&shared, &target, &request).await?;
    if request
        .target_is_background(&pin.source.session_id, &expected_logical)
        .await
    {
        return Err(HostedResumeError::BackgroundSession(pin.source.session_id));
    }
    if !epoch.unchanged() {
        return Err(HostedResumeError::TransitionBusy);
    }
    let expected = http_force::Expected {
        owner: target.record.owner.clone(),
        dispatch: None,
        captured_dispatch: true,
    };
    let pool = target.pool.clone();
    let mirror = shared.clone();
    let applied = end_exact(
        &shared,
        *target,
        expected,
        ("resume", Some(transition)),
        move |held| {
            async move {
                Rebound(
                    async {
                        let record = held.execution().ok_or_else(resume_refusal)?;
                        if !epoch.unchanged() {
                            return Err(HostedResumeError::TransitionBusy);
                        }
                        let next = pin.clone();
                        tokio::task::spawn_blocking(move || {
                            verify_resume_target(&next)?;
                            check_age(&next, false)?;
                            std::fs::File::open(&next.source.path)
                                .and_then(|file| file.set_modified(std::time::SystemTime::now()))
                                .map_err(|error| HostedResumeError::Filesystem(error.to_string()))
                        })
                        .await
                        .map_err(|error| HostedResumeError::Filesystem(error.to_string()))??;
                        let saved = resume_plan::save_operator_target_pg(
                            &pool,
                            request.row_id,
                            record,
                            &pin,
                        )
                        .await
                        .map_err(|error| HostedResumeError::Database(error.to_string()))?;
                        if !saved || !epoch.unchanged() {
                            return Err(HostedResumeError::TransitionBusy);
                        }
                        crate::services::discord::rebind_channel_session(
                            &mirror,
                            request.channel,
                            &pin.cwd,
                            &pin.source.session_id,
                        )
                        .await;
                        if !epoch.unchanged() {
                            return Err(HostedResumeError::TransitionBusy);
                        }
                        mirror.archive_replaced_session(
                            &request.provider,
                            request.channel,
                            (
                                request.current_session.as_deref(),
                                Some(&pin.source.session_id),
                            ),
                            None,
                        );
                        Ok(HostedResumeResult {
                            cwd: pin.cwd,
                            native: pin.source.session_id,
                            auto_selected: auto,
                        })
                    }
                    .await,
                )
            }
            .boxed()
        },
    )
    .await
    .map_err(resume_close_error)?;
    drop(gate);
    applied.0
}

async fn resume_agy(
    shared: &SharedData,
    target: &Target,
    request: &HostedResumeRequest,
    epoch: &Epoch,
) -> Result<HostedResumeResult, HostedResumeError> {
    use crate::services::{agy_acp::session_files, tui_o::writer::agy_delivery};
    use adk_engine::services::session_selector_validity::agy_transcript;
    let database = |error: anyhow::Error| HostedResumeError::Database(error.to_string());
    let clear = resume_plan::operator_clear_pg(&target.pool, &target.record.owner, request.row_id)
        .await
        .map_err(database)?;
    let requested = request
        .requested_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let (record, picked) = (target.record.clone(), requested.map(str::to_owned));
    let wanted = request.requested_cwd.clone();
    let channel_folder = request.current_cwd.clone();
    let (native, cwd, transcript) = tokio::task::spawn_blocking(move || {
        let real = |cwd: &str| std::fs::canonicalize(cwd).ok().filter(|cwd| cwd.is_dir());
        let recorded = agy_delivery::recorded_conversation(&record);
        let folder = recorded
            .as_ref()
            .map(|(_, cwd)| cwd.clone())
            .filter(|cwd| real(cwd).is_some())
            .or(channel_folder);
        let found = match picked {
            Some(id) if recorded.as_ref().is_none_or(|(native, _)| *native != id) => {
                past_agy_conversation(&id)?
            }
            _ => recorded.ok_or(HostedResumeError::NoPreviousSession)?,
        };
        let folder = folder.ok_or(HostedResumeError::MissingCwd)?;
        let place = real(&found.1);
        if !session_files::is_native_session_id(&found.0)
            || place.is_none()
            || real(&folder) != place
            || wanted.is_some_and(|wanted| real(&wanted) != place)
        {
            return Err(HostedResumeError::TargetTranscriptMissing(format!(
                "agy conversation {} belongs to another or missing worktree: {}",
                found.0, found.1
            )));
        }
        let transcript = agy_transcript(&found.0)
            .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?;
        if transcript.as_ref().is_some_and(|(_, expired)| *expired) {
            return Err(HostedResumeError::TargetTranscriptMissing(
                "세션 기록이 만료되었습니다.".into(),
            ));
        }
        Ok((found.0, folder, transcript))
    })
    .await
    .map_err(|error| HostedResumeError::Filesystem(error.to_string()))??;
    if requested.is_none()
        && request.current_session.as_ref() == Some(&native)
        && request.current_cwd.as_ref() == Some(&cwd)
    {
        return Err(HostedResumeError::NoPreviousSession);
    }
    if !epoch.unchanged() {
        return Err(HostedResumeError::TransitionBusy);
    }
    if !resume_plan::rebind_recorded_pg(
        &target.pool,
        request.row_id,
        &target.record,
        clear,
        (&cwd, &native),
    )
    .await
    .map_err(database)?
    {
        return Err(HostedResumeError::HostUnsupported(
            "the stored agy session changed or another session holds its conversation".into(),
        ));
    }
    if let Some((path, _)) = transcript
        && let Err(error) = std::fs::File::open(&path)
            .and_then(|file| file.set_modified(std::time::SystemTime::now()))
    {
        tracing::warn!(%error, path = %path.display(), "resumed agy transcript was not renewed");
    }
    crate::services::discord::rebind_channel_session(shared, request.channel, &cwd, &native).await;
    Ok(HostedResumeResult {
        cwd,
        native,
        auto_selected: requested.is_none(),
    })
}

fn past_agy_conversation(id: &str) -> Result<(String, String), HostedResumeError> {
    use crate::services::agy_acp::session_files;
    let missing = || {
        HostedResumeError::TargetTranscriptMissing(format!("no agy conversation {id} on this host"))
    };
    let profile =
        adk_engine::services::session_selector_validity::agy_profile().ok_or_else(missing)?;
    let found = session_files::conversations(&profile)
        .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?
        .into_iter()
        .find(|conversation| conversation.id == id)
        .ok_or_else(missing)?;
    let transcript = session_files::transcript_path(&profile, id).ok_or_else(missing)?;
    if !transcript.is_file() {
        return Err(missing());
    }
    Ok((found.id, found.cwd))
}

async fn prepare_resume_target(
    shared: &SharedData,
    current: &Target,
    request: &HostedResumeRequest,
) -> Result<(OperatorTarget, bool), HostedResumeError> {
    use super::super::config::provider_settings::{inherited_launch_role, resume_channel_labels};
    let owned = current.record.owner.clone();
    let (clear_generation, clear_token) =
        resume_plan::operator_clear_pg(&current.pool, &owned, request.row_id)
            .await
            .map_err(|error| HostedResumeError::Database(error.to_string()))?;
    let auto = request
        .requested_id
        .as_deref()
        .is_none_or(|session| session.trim().is_empty());
    let request = (*request).clone();
    let record = current.record.clone();
    let channel = request.channel;
    let (channel_name, parent, live_route) = resume_channel_labels(shared, channel)
        .await
        .map_err(HostedResumeError::HostUnsupported)?;
    let target = tokio::task::spawn_blocking(move || {
        let role = inherited_launch_role(channel, channel_name.as_deref(), parent);
        if live_route
            && role
                .as_ref()
                .and_then(|role| role.provider.as_ref())
                .is_some_and(|provider| provider != &request.provider)
        {
            return Err(resume_refusal());
        }
        let agent = role.as_ref().map(|role| role.role_id.as_str());
        find_resume_target(request, record, (clear_generation, clear_token), agent)
    })
    .await
    .map_err(|error| HostedResumeError::Filesystem(error.to_string()))??;
    if target.owner.provider == "claude" {
        let profile = resume_plan::operator_profile_pg(
            &current.pool,
            current.row.session_id(),
            &target.source.binding_nonce,
        )
        .await
        .map_err(|error| HostedResumeError::Database(error.to_string()))?;
        let proven = profile.as_ref().is_some_and(|(profile, root)| {
            *profile == target.profile && root.as_deref() == target.provider_root.to_str()
        });
        if !proven {
            return Err(resume_refusal());
        }
    }
    let available = resume_plan::operator_target_available_pg(
        &current.pool,
        current.row.session_id(),
        &target.owner.provider,
        &target.source.session_id,
    )
    .await
    .map_err(|error| HostedResumeError::Database(error.to_string()))?;
    if !available {
        return Err(resume_refusal());
    }
    Ok((target, auto))
}

fn find_resume_target(
    request: HostedResumeRequest,
    record: hosted_execution::HostedExecution,
    (clear_generation, clear_token): (i64, Option<uuid::Uuid>),
    agent: Option<&str>,
) -> Result<OperatorTarget, HostedResumeError> {
    use crate::services::tui_prompt_dedupe::{binding_context::execution_context, binding_events};
    use binding_events::BindingTarget;
    let provider = &request.provider;
    let channel = request.channel.get();
    let overlay = crate::services::discord::org_schema::preview_resume_launch_overlay(
        provider, channel, agent,
    )
    .map_err(HostedResumeError::Filesystem)?;
    let root = match provider {
        ProviderKind::Claude => {
            crate::services::claude::herdr_turn::handoff::operator_claude_root(&overlay)
        }
        ProviderKind::Codex => {
            crate::services::codex::herdr_turn::restart_intent::operator_codex_root(&overlay)
        }
        _ => None,
    }
    .ok_or_else(resume_refusal)?;
    let records =
        crate::services::herdr_launch::operator_resume_records(channel, &record.owner.runtime_root)
            .map_err(HostedResumeError::TargetTranscriptMissing)?;
    let requested = request
        .requested_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let known = records.iter().rev().filter_map(|event| {
        if event.channel_id != channel
            || event.provider != record.owner.provider
            || event.tmux_session != record.owner.logical_key
            || event.evidence.hook_event.is_none()
        {
            return None;
        }
        let nonce = event.execution_nonce.as_deref()?;
        let source = match &event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
            _ => return None,
        };
        Some((event, nonce, source))
    });
    let stored = request.current_session.as_deref();
    let live_bound_session = if record.state == HostedState::Bound {
        let (latest, nonce, source) = known.clone().next().ok_or_else(resume_refusal)?;
        if nonce != record.execution_nonce
            || stored.is_some_and(|id| id != source.session_id)
            || records
                .iter()
                .rev()
                .find(|event| {
                    event.tmux_session == record.owner.logical_key
                        && !matches!(event.new, BindingTarget::Rejected { .. })
                })
                .map(|event| event.seq)
                != Some(latest.seq)
        {
            return Err(resume_refusal());
        }
        Some(source.session_id.as_str())
    } else {
        stored
    };
    let cwds = request.candidate_cwds();
    let mut seen = std::collections::HashSet::new();
    for (event, nonce, source) in known.clone().filter(|(_, _, source)| {
        requested.map_or(
            Some(source.session_id.as_str()) != live_bound_session,
            |id| id == source.session_id,
        ) && seen.insert(source.session_id.as_str())
    }) {
        if known
            .clone()
            .any(|(_, _, other)| other.session_id == source.session_id && other != source)
        {
            return Err(resume_refusal());
        }
        let context = execution_context(provider.as_str(), nonce).map_err(|_| resume_refusal())?;
        if context.host.as_deref() != Some(record.owner.owner_node.as_str())
            || context.channel_id != Some(channel)
            || context.tmux_session != record.owner.logical_key
            || context.owner_runtime_root != record.owner.runtime_root
            || context.provider_root.as_ref() != Some(&root)
        {
            return Err(resume_refusal());
        }
        let mut target = OperatorTarget {
            owner: record.owner.clone(),
            predecessor: record.execution_nonce.clone(),
            source: OperatorSource {
                session_id: source.session_id.clone(),
                path: source.path.clone(),
                dev: source.dev,
                ino: source.ino,
                binding_seq: event.seq,
                binding_nonce: nonce.to_owned(),
            },
            cwd: String::new(),
            provider_root: root.clone(),
            profile: overlay.profile_id.clone(),
            clear_generation,
            clear_token,
            launch_nonce: None,
            completed: false,
        };
        verify_worktree(&mut target, &cwds)?;
        if check_age(&target, requested.is_none())? {
            return Ok(target);
        }
    }
    Err(if requested.is_some() {
        HostedResumeError::TargetTranscriptMissing(
            "no verified source for that session on this channel".into(),
        )
    } else {
        HostedResumeError::NoPreviousSession
    })
}

fn check_age(target: &OperatorTarget, auto: bool) -> Result<bool, HostedResumeError> {
    use crate::services::tui_input::human_frame::history::v2::transcript_evidence;
    use std::os::unix::fs::MetadataExt;
    let source = &target.source;
    let (metadata, _, expired) =
        transcript_evidence::inspect(&source.path, std::time::SystemTime::now())
            .map_err(|e| HostedResumeError::Filesystem(e.to_string()))?
            .ok_or_else(resume_refusal)?;
    if (metadata.dev(), metadata.ino()) != (source.dev, source.ino) {
        return Err(resume_refusal());
    }
    if expired && !auto {
        return Err(HostedResumeError::TargetTranscriptMissing(
            "세션 기록이 만료되었습니다.".into(),
        ));
    }
    Ok(!expired)
}

fn verify_worktree(
    target: &mut OperatorTarget,
    cwds: &[std::path::PathBuf],
) -> Result<(), HostedResumeError> {
    if cwds.is_empty() {
        return Err(HostedResumeError::MissingCwd);
    }
    let mut matched = None;
    for path in cwds {
        let Some(cwd) = path
            .canonicalize()
            .ok()
            .filter(|cwd| cwd.is_dir())
            .and_then(|cwd| cwd.into_os_string().into_string().ok())
        else {
            continue;
        };
        if matched.as_ref() == Some(&cwd) {
            continue;
        }
        target.cwd = cwd;
        if verify_resume_target(target).is_ok() {
            if matched.replace(target.cwd.clone()).is_some() {
                return Err(resume_refusal());
            }
        }
    }
    target.cwd = matched.ok_or_else(|| {
        HostedResumeError::TargetTranscriptMissing(
            "the selected provider transcript is unverified in the requested worktree".into(),
        )
    })?;
    Ok(())
}

fn verify_resume_target(target: &OperatorTarget) -> Result<(), HostedResumeError> {
    let observed = match target.owner.provider.as_str() {
        "claude" => {
            crate::services::claude::herdr_turn::handoff::operator_claude_source(target).map(drop)
        }
        "codex" => crate::services::herdr_launch::operator_codex_start(target).map(drop),
        _ => return Err(resume_refusal()),
    };
    observed.map_err(HostedResumeError::TargetTranscriptMissing)
}

pub(in crate::services::discord) enum SeedBlocked {
    Refused(String),
    Unsettled(String),
}

/// The greeting starts only once the execution it was queued against is retired and detached;
/// after a daemon death the permit finishes that itself and never sends a close.
pub(in crate::services::discord) async fn seed_permit(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    context: &serde_json::Value,
) -> Result<(), SeedBlocked> {
    use SeedBlocked::{Refused, Unsettled};
    let against = seed::target(context);
    let target = match select(shared, &shared.provider, channel).await {
        Selected::Vacant => return Ok(()),
        Selected::Unread => return Err(Unsettled("현재 세션을 읽지 못했습니다".into())),
        Selected::Refused(_) => return Err(Refused("현재 세션을 확인할 수 없습니다".into())),
        Selected::Target(target) => target,
    };
    let retired = target.record.state == HostedState::Retired;
    let nonce = target.record.execution_nonce.as_str();
    if Some(nonce) != against.nonce {
        return match other_execution_admits(context, nonce, retired) {
            true => Ok(()),
            false => Err(Refused("재시작 대상이 아닌 세션이 실행 중입니다".into())),
        };
    }
    if retired {
        let settled = restart_ended(shared, channel, nonce).await;
        settled.map_err(Unsettled)?;
        if target.dispatch.is_none() || target.dispatch.as_deref() != against.dispatch {
            return Ok(());
        }
    }
    let epoch = clear_epoch::snapshot(shared.provider.as_str(), &shared.token_hash, channel.get());
    let Target {
        pool,
        row,
        record,
        key,
        dispatch,
    } = *target;
    // The greeting's durable context is the evidence of which dispatch its restart captured.
    let expected = http_force::Expected {
        owner: record.owner.clone(),
        captured_dispatch: dispatch.is_some() && dispatch.as_deref() == against.dispatch,
        dispatch,
    };
    let request = OperatorTerminate {
        session_key: key,
        execution_nonce: record.execution_nonce.clone(),
    };
    let recover = herdr_terminate::restart_recovery::recover_ended;
    let recovered = recover(request, expected, shared.clone(), &pool).await;
    let outcome = recovered
        .as_ref()
        .map(Option::is_some)
        .map_err(|e| e.outcome().0);
    tracing::info!(
        channel_id = channel.get(),
        ?outcome,
        "restart greeting permit recovery"
    );
    match recovered {
        Ok(Some(held)) => match apply(shared, &held, &pool, row.session_id(), &epoch).await {
            Applied::Pending => Err(Unsettled("답변 중 받은 글을 정리하고 있습니다".into())),
            Applied::Failed => Err(Refused("기존 세션 정리를 마치지 못했습니다".into())),
            _ => Ok(()),
        },
        Ok(None) => Err(Refused(
            "재시작이 끝나지 않아 기존 세션이 계속 실행 중입니다".into(),
        )),
        Err(result) => Err(Refused(format!(
            "기존 세션의 종료를 확인하지 못했습니다: {}",
            result.outcome().1
        ))),
    }
}

/// Another execution's row lets the greeting start when it is retired, or when it is the successor
/// the greeting's own launch recorded before creating it; its next turn recovers it by its form.
fn other_execution_admits(context: &serde_json::Value, nonce: &str, retired: bool) -> bool {
    retired || seed::successor_nonce(context) == Some(nonce)
}

#[cfg(test)]
#[path = "seed_successor_tests.rs"]
mod seed_successor_tests;

enum Applied {
    Vacant,
    Retired,
    Ended,
    Pending,
    Cleared,
    Failed,
}
impl Applied {
    fn response(&self) -> &'static str {
        match self {
            Self::Vacant => "종료할 활성 세션이 없어 새 세션으로 시작합니다.",
            Self::Retired => "기존 세션은 이미 종료되어 있습니다.",
            Self::Ended => "기존 세션 종료를 확인했습니다.",
            Self::Pending => "기존 세션을 종료했습니다. 답변 중 받은 글을 정리하고 있습니다.",
            Self::Cleared => "겹친 비우기 요청으로 재시작을 중단했습니다.",
            Self::Failed => {
                "기존 세션 종료를 확인했습니다.\n세션 정리를 마치지 못했습니다. 인사말 turn은 시작하지 못했습니다."
            }
        }
    }
}
impl Released for Applied {}
#[cfg(test)]
type DisconnectProbe = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;
#[cfg(test)]
#[derive(Default)]
struct RestartProbes {
    before_seed: Option<DisconnectProbe>,
    seed_admitted: Option<DisconnectProbe>,
}
#[cfg(test)]
thread_local! {
    static PROBES: std::cell::RefCell<RestartProbes> = std::cell::RefCell::new(RestartProbes::default());
}
#[cfg(test)]
pub(in crate::services::discord) fn probe_restart_seed_admitted_for_tests(probe: DisconnectProbe) {
    PROBES.with(|slot| slot.borrow_mut().seed_admitted = Some(probe));
}
#[cfg(test)]
pub(in crate::services::discord) fn probe_restart_seed_for_tests(probe: DisconnectProbe) {
    PROBES.with(|slot| slot.borrow_mut().before_seed = Some(probe));
}
async fn apply(
    shared: &Arc<SharedData>,
    held: &RetiredExclusion,
    pool: &PgPool,
    id: i64,
    epoch: &Epoch,
) -> Applied {
    if !epoch.unchanged() {
        return clear_selector(held, pool, id).await;
    }
    let settled = match held.execution() {
        Some(record) => restart_ended(shared, held.channel(), &record.execution_nonce).await,
        None => Ok(()),
    };
    let disconnected = held.disconnect_session_keeping_provider(pool).await;
    let disconnected = disconnected
        .inspect_err(|error| tracing::warn!(%error, "restart disconnect failed"))
        .is_ok();
    if disconnected && !epoch.unchanged() {
        return clear_selector(held, pool, id).await;
    }
    match settled {
        Err(error) => {
            tracing::warn!(%error, "restart input settlement pending");
            Applied::Pending
        }
        Ok(()) if disconnected => Applied::Ended,
        Ok(()) => Applied::Failed,
    }
}
async fn clear_selector(held: &RetiredExclusion, pool: &PgPool, id: i64) -> Applied {
    let Some(record) = held.execution() else {
        return Applied::Failed;
    };
    let mut retired = record.clone();
    retired.state = HostedState::Retired;
    match hosted_execution::http_force::clear_retired_selector_pg(pool, id, &retired).await {
        Ok(true) => Applied::Cleared,
        Ok(false) | Err(_) => Applied::Failed,
    }
}

fn refused(switching: bool, response: String) -> String {
    if !switching {
        return response;
    }
    let mut said = response.replace("인사말 turn은 시작하지 못했습니다.", "");
    if !said.starts_with(Applied::Ended.response()) {
        said.insert_str(0, "지금 세션이 이어집니다.\n");
    }
    format!("터미널 엔진을 바꾸지 않았습니다.\n{}", said.trim_end())
}

fn failure(result: TerminationResult) -> String {
    let (outcome, detail) = result.outcome();
    tracing::warn!(outcome, %detail, "restart termination did not complete");
    match result {
        TerminationResult::Refused(_) | TerminationResult::Disabled => REFUSED.into(),
        _ => FAILED.into(),
    }
}
