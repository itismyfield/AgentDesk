use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::domain::ids::ChannelId;
use futures::FutureExt;
#[cfg(any(test, feature = "test-support"))]
use futures::future::BoxFuture;

use crate::db::dispatched_sessions::hosted_execution::{
    self, HostedState,
    resume_plan::{self, OperatorSource, OperatorTarget},
};
use crate::db::session_transcripts::{PreviousProviderSession, idle_previous};
use crate::domain::host_observation::EffortResume;
use crate::domain::provider::{ProviderKind, SessionFile};
use crate::services::chat::external_sessions::EXTERNAL_OWNED_NOTICE;
use crate::services::chat::finish::active_supply::{interrupts_response, restart_ended};
use crate::services::chat::queue::input_owner::restart_gate::{self, Gate};
use crate::services::chat::queue::input_owner::restart_seed::{
    self as seed, Admitted, Seed, SeedStatus,
};
use crate::services::chat::queue::waiting_inputs::list_waiting_inputs;
use crate::services::chat::session_termination::http_force::{self, Released};
use crate::services::chat::session_termination::restart_recovery::{
    Applied, NO_GREETING, REFUSED, apply_restart, end_exact, terminate_restart, unconfirmed,
};
pub use crate::services::chat::session_termination::restart_recovery::{Selected, Target, select};
use crate::services::chat::session_termination::{self, OperatorTerminate, TerminationResult};
use crate::services::chat::{Error, SharedData};
use crate::services::codex::hosted_turn::restart_intent::moved_conversation;
use crate::services::hosted_launch::clear_epoch::{self, Epoch};
use crate::services::runtime_ports::{HostedResumeError, HostedResumeRequest, HostedResumeResult};
use crate::services::session_host::terminal_switch::Switch;
use crate::services::session_host::thread_host::order;
use crate::services::turn_orchestrator::restart_operation::Operation;

const PROCESSED: &str = "이미 처리한 다시 시작 요청이에요.";
const UNMOVED: &str = "이어 갈 대화를 확인하지 못해 현재 세션을 그대로 둬요.";
const UNSAVED: &str = "전환 기록을 저장하지 못해 현재 세션을 그대로 둬요.";

pub type GuardedSwitch = (Switch, Result<Gate, String>);

#[cfg(unix)]
impl crate::services::chat::Data {
    pub(super) async fn close_tui(&self, channel: ChannelId) -> Result<(), String> {
        use session_termination::restart_recovery::expected_for_restart;
        let _order = order(channel.get()).await;
        let (shared, provider) = (&self.shared, &self.provider);
        let epoch = clear_epoch::snapshot(provider.as_str(), &shared.token_hash, channel.get());
        let target = match select(shared, provider, channel).await {
            Selected::Target(target) if target.live() && !target.record.is_recorded() => target,
            Selected::Target(_) | Selected::Vacant => return Ok(()),
            Selected::External => return Err(EXTERNAL_OWNED_NOTICE.into()),
            Selected::Refused(why) => return Err(why),
            Selected::Unread => return Err(REFUSED.into()),
        };
        let expected = expected_for_restart(shared, &target.record, target.dispatch.clone())
            .await
            .map_err(failure)?;
        match terminate_restart(shared, *target, expected, Arc::new(epoch), "restart").await {
            Ok(Applied::Failed) => Err(Applied::Failed.response().into()),
            Ok(_) => Ok(()),
            Err(result) => Err(failure(result)),
        }
    }
}

pub async fn run<Warn, WarnFut, Say, SayFut>(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    (id, command, requester): (&str, &'static str, &str),
    switch: Option<GuardedSwitch>,
    warn: Warn,
    say: Say,
) -> Result<(), Error>
where
    Warn: FnOnce() -> WarnFut,
    WarnFut: std::future::Future<Output = Result<(), Error>>,
    Say: FnOnce(String) -> SayFut,
    SayFut: std::future::Future<Output = Result<(), Error>>,
{
    let (switch, gate) = switch.unzip();
    let operation = match Operation::new(provider.as_str(), &shared.token_hash, channel.get(), id) {
        Ok(operation) => operation,
        Err(_) => return say(refused(subject(&switch), REFUSED.into())).await,
    };
    if let Some(response) = restart_gate::completed(&operation) {
        return say(response).await;
    }
    let gate = match gate.unwrap_or_else(|| Gate::begin(&shared, channel, false)) {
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
    let settled = match Seed::prior(&mailbox, &operation).await {
        Ok(SeedStatus::Absent) | Err(_) => match select(&shared, &provider, channel).await {
            Selected::External => Err(EXTERNAL_OWNED_NOTICE.into()),
            Selected::Refused(response) => Err(response),
            Selected::Unread => Err(REFUSED.into()),
            Selected::Vacant => Ok(None),
            Selected::Target(target) => Ok(Some(target)),
        },
        Ok(_) if switch.is_some() => Err(PROCESSED.into()),
        Ok(status) => Err(format!("{PROCESSED}\n{}", greeting(status))),
    };
    let target = match settled {
        Ok(target) => target,
        Err(response) => {
            let response = refused(subject(&switch), response);
            restart_gate::remember(&operation, response.clone());
            report(&provider, channel, (command, requester, ""), "refused");
            drop(gate);
            return say(response).await;
        }
    };
    if let Some(target) = target.as_ref().filter(|target| target.live())
        && interrupts_response(&shared, channel, &target.record.execution_nonce).await
    {
        warn().await?;
    }
    let requester = requester.to_string();
    let at = target.as_ref().and_then(|it| it.record.location.as_ref());
    let host = at.map(|at| at.host.clone()).unwrap_or_default();
    let (answer, answered) = tokio::sync::oneshot::channel::<()>();
    let (result, finished) = tokio::sync::oneshot::channel();
    let outcome = switch.as_ref().map(|switch| switch.outcome.clone());
    let switching = subject(&switch);
    let resumed = Arc::clone(&shared);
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
            .unwrap_or_else(|_| (refused(switching, unconfirmed()), None));
        restart_gate::remember(&operation, response.clone());
        let ended = if failed.is_some() {
            "failed"
        } else {
            outcome
                .as_ref()
                .map_or("answered", |switch| switch.report())
        };
        report(&provider, channel, (command, &requester, &host), ended);
        if let Some(outcome) = outcome {
            if outcome.succeeded() {
                resumed.resume_after_settings(channel).await;
            }
            let _cleared = order(channel.get()).await;
            let inputs = list_waiting_inputs(&mailbox).await;
            let waiting = inputs.is_ok_and(|inputs| inputs.iter().any(|it| !it.retained()));
            outcome.waiting.store(waiting, Ordering::Release);
        }
        let _ = result.send(response);
        if let Some(seed) = failed {
            let _ = answered.await;
            seed.withdraw(&mailbox).await;
        }
        drop(gate);
    });
    let response = finished.await;
    let said = say(response.unwrap_or_else(|_| refused(switching, unconfirmed()))).await;
    drop(answer);
    said
}

fn busy(held: Option<(std::time::Duration, bool)>) -> String {
    use super::channel_settings::notices::RESTART_BUSY;
    match held {
        Some((held, _)) => format!("{RESTART_BUSY} ({}초 경과)", held.as_secs()),
        None => RESTART_BUSY.into(),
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
    let switching = subject(&switch);
    let expected = match target.as_deref().filter(|target| target.live()) {
        Some(target) => {
            let expect = session_termination::restart_recovery::expected_for_restart;
            match expect(&shared, &target.record, target.dispatch.clone()).await {
                Ok(expected) => Some(expected),
                Err(result) => return (refused(switching, failure(result)), None),
            }
        }
        None => None,
    };
    let mut seed = match switching {
        Some(_) => Err("a switch needs no greeting".into()),
        None => Seed::of(&mailbox, &operation).await,
    };
    let owned = expected
        .as_ref()
        .filter(|expected| expected.captured_dispatch);
    let against = seed::Target {
        nonce: target.as_ref().map(|t| t.record.execution_nonce.as_str()),
        dispatch: owned.and_then(|expected| expected.dispatch.as_deref()),
    };
    #[cfg(any(test, feature = "test-support"))]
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
        (Some(_), Some(target)) => carried(target, operation.seed_identity().1).await,
        _ => Ok(None),
    };
    let mode_switch = switch
        .as_ref()
        .filter(|s| s.outcome.mode.is_some())
        .map(|s| s.outcome.clone());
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
            let said = format!("{} 바꾸지 않았어요. {said}", switching.unwrap_or_default());
            return (said, seed.filter(|_| own));
        }
    };
    let ended = match target {
        None => Ok(Applied::Vacant),
        Some(target) => match expected {
            Some(expected) => {
                terminate_restart(&shared, *target, expected, Arc::clone(&epoch), "restart")
                    .await
                    .map_err(failure)
            }
            None => Ok(Applied::Retired),
        },
    };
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
    #[cfg(any(test, feature = "test-support"))]
    if let Some(probe) = PROBES.with(|slot| slot.borrow_mut().seed_admitted.take()) {
        probe().await;
    }
    let ended = ended.map(|applied| {
        if matches!(applied, Applied::Failed) || epoch.unchanged() {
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
        Ok(Applied::Failed) => {
            if let Some(outcome) = mode_switch {
                let why = if epoch.unchanged() {
                    Applied::Failed.response()
                } else {
                    "세션 초기화와 겹쳐 정리를 마치지 못했어요."
                };
                return (outcome.cleanup_failed(why), None);
            }
            let response = format!(
                "{}\n{} {NO_GREETING}",
                Applied::Ended.response(),
                Applied::Failed.response()
            );
            (refused(switching, response), seed.filter(|_| own))
        }
        Ok(Applied::Cleared) => {
            if let Some(seed) = seed.take().filter(|_| own) {
                while let Err(error) = seed.withdraw_confirmed(&mailbox).await {
                    tracing::warn!(%error, channel_id = channel.get(), "clear waits for restart greeting withdrawal");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
            (Applied::Cleared.response().into(), None)
        }
        Ok(applied) if switching.is_some() => (applied.response().into(), None),
        Ok(applied) => {
            let greeting = match (status, absent) {
                (Some(status), _) => greeting(status),
                (None, Some(true)) => "인사말 등록을 확인하지 못했어요.".into(),
                (None, _) => NO_GREETING.into(),
            };
            (format!("{}\n{greeting}", applied.response()), None)
        }
        Err(response) => (refused(switching, response), seed.filter(|_| own)),
    }
}

pub fn greeting(status: SeedStatus) -> String {
    match status {
        SeedStatus::Queued | SeedStatus::Attempt => "인사말을 대기열에 등록했어요.".into(),
        SeedStatus::Settled => "인사말을 시작했어요.".into(),
        SeedStatus::Retained => format!("{NO_GREETING} 실패 알림을 확인해 주세요."),
        SeedStatus::Gone | SeedStatus::Absent => NO_GREETING.into(),
    }
}

struct Rebound(Result<HostedResumeResult, HostedResumeError>);

impl Released for Rebound {}

pub async fn resume(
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
        "the exact Hosted execution or resume proof is unverified".into(),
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
    let gate =
        Gate::begin(&shared, channel, false).map_err(|_| HostedResumeError::TransitionBusy)?;
    let epoch = clear_epoch::snapshot(provider.as_str(), &shared.token_hash, channel.get());
    if !epoch.unchanged() {
        return Err(HostedResumeError::TransitionBusy);
    }
    use SessionFile::*;
    let method = provider
        .session_feature(|f| f.resume)
        .map_err(|_| resume_refusal())?;
    let stream_only = !provider.supports_tui_hosting();
    let target = match select(&shared, provider, channel).await {
        Selected::Target(target) => target,
        Selected::Vacant if stream_only => return Err(HostedResumeError::NoPreviousSession),
        _ => return Err(resume_refusal()),
    };
    if target.dispatch.is_some() {
        return Err(HostedResumeError::ActiveTurn);
    }
    let chosen = request.requested_id.is_some() || request.requested_cwd.is_some();
    let idle = if chosen {
        None
    } else {
        idle_previous(&target.pool, request.row_id)
            .await
            .map_err(|error| HostedResumeError::Database(error.to_string()))?
    };
    let recorded = (chosen || idle.is_some())
        && target.record.is_recorded()
        && crate::services::session_host::surface_policy::uses_relay(provider, channel.get());
    let placed = match &request.placement {
        Some((endpoint, node)) => {
            target.record.location.as_ref().is_some_and(|location| {
                location.execution_node == *node && location.endpoint_config_key == *endpoint
            }) || (stream_only || recorded) && !target.live()
        }
        None => recorded && target.record.direct,
    };
    if target.row.session_id() != request.row_id
        || crate::domain::session_identity::tmux_name_from_session_key(&request.key).as_deref()
            != Some(&target.record.owner.logical_key)
        || !matches!(
            target.record.state,
            HostedState::Bound | HostedState::Retired
        )
        || !placed
        || (stream_only || recorded)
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
    session_termination::require_resume_idle(&shared, channel, &target.record.execution_nonce)
        .await
        .map_err(resume_close_error)?;
    match (stream_only, method) {
        (true, Conversations) | (false, Projects | Rollouts) if stream_only || recorded => {
            return resume_recorded(&shared, &target, &request, &epoch, idle).await;
        }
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
    let (pin, auto) = prepare_resume_target(&shared, &target, &request, idle.as_ref()).await?;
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
                            check_age(&next, false, idle.as_ref())?;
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
                        crate::services::chat::session_runtime::rebind_channel_session(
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

async fn resume_recorded(
    shared: &SharedData,
    target: &Target,
    request: &HostedResumeRequest,
    epoch: &Epoch,
    idle: Option<PreviousProviderSession>,
) -> Result<HostedResumeResult, HostedResumeError> {
    use crate::services::agy_acp::session_files;
    use crate::services::chat::{agy_delivery, official_range::bound_conversation};
    use crate::services::session_host::{surface_policy, terminal_choice::Mode};
    use adk_engine::services::session_selector_validity::agy_transcript;
    let old = match bound_conversation(target, request.channel.get()).await {
        Some(id) => agy_delivery::keeps_own_conversation(&target.pool, &id).await,
        None => false,
    };
    let now = surface_policy::current_mode(&request.provider, request.channel.get(), old);
    if now == Ok(Mode::Tui) {
        let why = "화면 모드에서는 예전 대화를 열 수 없어요. `/tuimode off` 뒤에 다시 해 주세요";
        return Err(HostedResumeError::HostUnsupported(why.into()));
    }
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
    let candidate_cwds = request.candidate_cwds();
    let provider = request.provider.clone();
    let channel = request.channel.get();
    let (native, cwd, transcript, leaves_current) = tokio::task::spawn_blocking(move || {
        let real = |cwd: &str| std::fs::canonicalize(cwd).ok().filter(|cwd| cwd.is_dir());
        if let Some(previous) = idle {
            let cwd = channel_folder
                .filter(|cwd| real(cwd).is_some())
                .ok_or(HostedResumeError::MissingCwd)?;
            let path = crate::services::chat::previous_provider_session::channel_transcript(
                &provider,
                channel,
                &previous.session_id,
                Some(std::path::Path::new(&cwd)),
            )
            .filter(|path| Some(path) == previous.path.as_ref())
            .ok_or_else(resume_refusal)?;
            return Ok((previous.session_id, cwd, Some((path, false)), true));
        }
        let recorded = agy_delivery::recorded_conversation(&record);
        let held = recorded.as_ref().map(|(native, _)| native.clone());
        if provider
            .session_feature(|f| f.resume)
            .is_ok_and(|method| method != SessionFile::Conversations)
        {
            let id = picked
                .or_else(|| held.clone())
                .ok_or(HostedResumeError::NoPreviousSession)?;
            let (cwd, path) = past_channel_conversation(&provider, channel, &id, &candidate_cwds)?;
            let leaves_current = held.as_ref() != Some(&id);
            return Ok((id, cwd, Some((path, false)), leaves_current));
        }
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
        let leaves_current = held.is_some_and(|held| held != found.0);
        Ok((found.0, folder, transcript, leaves_current))
    })
    .await
    .map_err(|error| HostedResumeError::Filesystem(error.to_string()))??;
    if requested.is_none()
        && request.current_session.as_ref() == Some(&native)
        && (request.requested_cwd.is_none() || request.current_cwd.as_ref() == Some(&cwd))
    {
        return Err(HostedResumeError::NoPreviousSession);
    }
    if !epoch.unchanged() {
        return Err(HostedResumeError::TransitionBusy);
    }
    if request
        .target_is_background(&native, &target.record.owner.logical_key)
        .await
    {
        return Err(HostedResumeError::BackgroundSession(native));
    }
    if requested.is_some()
        && crate::db::dispatched_sessions::belongs_to_another_channel_pg(
            &target.pool,
            request.row_id,
            &request.provider,
            request.channel.get(),
            &native,
        )
        .await
        .map_err(|error| HostedResumeError::Database(error.to_string()))?
    {
        return Err(HostedResumeError::TargetTranscriptMissing(format!(
            "conversation {native} belongs to another channel"
        )));
    }
    let retired;
    let execution = if leaves_current && target.live() {
        retired = agy_delivery::replace_quiet(&target.pool, &target.row)
            .await
            .map_err(|_| HostedResumeError::ActiveTurn)?;
        let hosted_execution::HostedRecord::Known(execution) = &retired.record else {
            return Err(resume_refusal());
        };
        execution
    } else {
        &target.record
    };
    let Some(rebind) = resume_plan::begin_recorded_rebind_pg(
        &target.pool,
        request.row_id,
        execution,
        clear,
        (&cwd, &native),
    )
    .await
    .map_err(database)?
    else {
        return Err(HostedResumeError::HostUnsupported(
            "the stored session changed or another session holds its conversation".into(),
        ));
    };
    if let Some((path, _)) = transcript {
        tokio::task::spawn_blocking(move || {
            std::fs::File::open(path)?.set_modified(std::time::SystemTime::now())
        })
        .await
        .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?
        .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?;
    }
    if !epoch.unchanged() {
        return Err(HostedResumeError::TransitionBusy);
    }
    rebind
        .commit()
        .await
        .map_err(|error| HostedResumeError::Database(error.to_string()))?;
    crate::services::chat::session_runtime::rebind_channel_session(
        shared,
        request.channel,
        &cwd,
        &native,
    )
    .await;
    Ok(HostedResumeResult {
        cwd,
        native,
        auto_selected: requested.is_none(),
    })
}

fn past_channel_conversation(
    provider: &ProviderKind,
    channel: u64,
    id: &str,
    cwds: &[std::path::PathBuf],
) -> Result<(String, std::path::PathBuf), HostedResumeError> {
    use crate::services::chat::previous_provider_session::channel_transcript;
    use crate::services::codex_tui::rollout_index::read_rollout_session_meta;
    use crate::services::tui_input::human_frame::history::v2::transcript_evidence;
    let missing = || {
        HostedResumeError::TargetTranscriptMissing(format!(
            "no {} conversation {id} in this channel's worktree",
            provider.as_str()
        ))
    };
    if cwds.is_empty() {
        return Err(HostedResumeError::MissingCwd);
    }
    let rollouts = provider
        .session_feature(|f| f.transcript)
        .is_ok_and(|method| method == SessionFile::Rollouts);
    let mut found = None;
    for cwd in cwds {
        let Some(cwd) = cwd.canonicalize().ok().filter(|cwd| cwd.is_dir()) else {
            continue;
        };
        let Some(path) = channel_transcript(provider, channel, id, Some(&cwd)) else {
            continue;
        };
        let here = !rollouts
            || read_rollout_session_meta(&path)
                .and_then(|meta| meta.cwd.canonicalize().ok())
                .is_some_and(|recorded| recorded == cwd);
        let cwd = cwd.into_os_string().into_string().map_err(|_| missing())?;
        if !here || found.as_ref().is_some_and(|(known, _)| *known == cwd) {
            continue;
        }
        if found.replace((cwd, path)).is_some() {
            return Err(resume_refusal());
        }
    }
    let (cwd, path) = found.ok_or_else(missing)?;
    let (_, _, expired) = transcript_evidence::inspect(&path, std::time::SystemTime::now())
        .map_err(|error| HostedResumeError::Filesystem(error.to_string()))?
        .ok_or_else(missing)?;
    if expired {
        return Err(HostedResumeError::TargetTranscriptMissing(
            "세션 기록이 만료되었습니다.".into(),
        ));
    }
    Ok((cwd, path))
}

fn past_agy_conversation(id: &str) -> Result<(String, String), HostedResumeError> {
    use crate::services::agy_acp::session_files;
    let missing = || {
        HostedResumeError::TargetTranscriptMissing(format!("no agy conversation {id} on this host"))
    };
    let profile =
        adk_engine::services::session_selector_validity::agy_profile().ok_or_else(missing)?;
    let found = session_files::conversations(&profile, session_files::Folder::Own)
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
    idle: Option<&PreviousProviderSession>,
) -> Result<(OperatorTarget, bool), HostedResumeError> {
    use super::provider_settings::{inherited_launch_role, resume_channel_labels};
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
    let parent_id = parent.as_ref().map(|p| p.0.get());
    let role = tokio::task::spawn_blocking(move || {
        inherited_launch_role(channel, channel_name.as_deref(), parent)
    })
    .await
    .map_err(|_| resume_refusal())?;
    let provider = &request.provider;
    let bound = role.as_ref().and_then(|r| r.provider.as_ref());
    if live_route && bound.is_some_and(|kind| kind != provider) {
        return Err(resume_refusal());
    }
    let agent = role.map(|role| role.role_id);
    let mut project = None;
    if let (Some(parent), Some(agent)) = (parent_id, agent.as_deref()) {
        use crate::db::projects::runs::thread_session;
        use crate::services::chat::previous_provider_session::project_profile;
        let thread = (channel.get(), parent);
        let stage = thread_session(&current.pool, thread, (agent, provider.as_str()))
            .await
            .map_err(|_| resume_refusal())?;
        if let Some(stage) = stage {
            let profile = project_profile(
                &current.pool,
                &shared.token_hash,
                provider,
                channel,
                stage.project_profile,
            )
            .await;
            project = Some((parent, profile));
        }
    }
    let idle = idle.cloned();
    let target = tokio::task::spawn_blocking(move || {
        find_resume_target(
            request,
            record,
            (clear_generation, clear_token),
            agent.as_deref(),
            project,
            idle.as_ref(),
        )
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
    project: Option<(u64, Option<String>)>,
    idle: Option<&PreviousProviderSession>,
) -> Result<OperatorTarget, HostedResumeError> {
    use crate::services::tui_prompt_dedupe::{binding_context::execution_context, binding_events};
    use binding_events::BindingTarget;
    let provider = &request.provider;
    let channel = request.channel.get();
    let overlay = crate::services::chat::org_schema::preview_resume_launch_overlay(
        provider, channel, agent, project,
    )
    .map_err(HostedResumeError::Filesystem)?;
    let root = match provider {
        ProviderKind::Claude => {
            crate::services::claude::hosted_turn::handoff::operator_claude_root(&overlay)
        }
        ProviderKind::Codex => {
            crate::services::codex::hosted_turn::restart_intent::operator_codex_root(&overlay)
        }
        _ => None,
    }
    .ok_or_else(resume_refusal)?;
    let records = crate::services::hosted_launch::operator_resume_records(
        channel,
        &record.owner.runtime_root,
    )
    .map_err(HostedResumeError::TargetTranscriptMissing)?;
    let requested = request
        .requested_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| idle.map(|previous| previous.session_id.as_str()));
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
        if check_age(&target, requested.is_none(), idle)? {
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

fn check_age(
    target: &OperatorTarget,
    auto: bool,
    idle: Option<&PreviousProviderSession>,
) -> Result<bool, HostedResumeError> {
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
    if idle.is_some_and(|previous| {
        previous.session_id == source.session_id && previous.path.as_ref() == Some(&source.path)
    }) {
        return Ok(true);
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
            crate::services::claude::hosted_turn::handoff::operator_claude_source(target).map(drop)
        }
        "codex" => crate::services::hosted_launch::operator_codex_start(target).map(drop),
        _ => return Err(resume_refusal()),
    };
    observed.map_err(HostedResumeError::TargetTranscriptMissing)
}

use crate::services::chat::shared_state::SeedBlocked;

pub async fn seed_permit(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    context: &serde_json::Value,
) -> Result<(), SeedBlocked> {
    use SeedBlocked::{Refused, Unsettled};
    let against = seed::target(context);
    let target = match select(shared, &shared.provider, channel).await {
        Selected::Vacant => return Ok(()),
        Selected::Unread => return Err(Unsettled("현재 세션을 읽지 못했습니다".into())),
        Selected::Target(target) => target,
        _ => return Err(Refused("현재 세션을 확인할 수 없습니다".into())),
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
    let expected = http_force::Expected {
        owner: record.owner.clone(),
        captured_dispatch: dispatch.is_some() && dispatch.as_deref() == against.dispatch,
        dispatch,
    };
    let request = OperatorTerminate {
        session_key: key,
        execution_nonce: record.execution_nonce.clone(),
    };
    let recover = session_termination::restart_recovery::recover_ended;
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
        Ok(Some(held)) => match apply_restart(shared, &held, &pool, row.session_id(), &epoch).await
        {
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

fn other_execution_admits(context: &serde_json::Value, nonce: &str, retired: bool) -> bool {
    retired || seed::successor_nonce(context) == Some(nonce)
}

#[cfg(test)]
#[path = "../../discord/commands/restart/seed_successor_tests.rs"]
mod seed_successor_tests;

#[cfg(any(test, feature = "test-support"))]
type DisconnectProbe = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct RestartProbes {
    before_seed: Option<DisconnectProbe>,
    seed_admitted: Option<DisconnectProbe>,
}
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static PROBES: std::cell::RefCell<RestartProbes> = std::cell::RefCell::new(RestartProbes::default());
}
#[cfg(any(test, feature = "test-support"))]
pub fn probe_restart_seed_admitted_for_tests(probe: DisconnectProbe) {
    PROBES.with(|slot| slot.borrow_mut().seed_admitted = Some(probe));
}
#[cfg(any(test, feature = "test-support"))]
pub fn probe_restart_seed_for_tests(probe: DisconnectProbe) {
    PROBES.with(|slot| slot.borrow_mut().before_seed = Some(probe));
}

fn subject(switch: &Option<Switch>) -> Option<&'static str> {
    switch.as_ref().map(|switch| switch.outcome.subject())
}

async fn carried(target: &Target, operation: String) -> Result<Option<EffortResume>, String> {
    let record = target.record.clone();
    if !record.is_recorded() && !ProviderKind::stream_only_canonical_id(&record.owner.provider) {
        return tokio::task::spawn_blocking(move || moved_conversation(&record, operation))
            .await
            .unwrap_or_else(|error| Err(error.to_string()));
    }
    let ids = target.row.provider_session_ids(&target.pool).await?;
    let native = ids.ok_or("the recorded session changed")?;
    Ok(native
        .raw_provider_session_id
        .map(|native_session| EffortResume {
            original: None,
            operation,
            native_session,
            retired_nonce: record.execution_nonce,
            required: true,
        }))
}

fn refused(switching: Option<&str>, response: String) -> String {
    let Some(subject) = switching else {
        return response;
    };
    let mut said = response.trim_end_matches(NO_GREETING).trim_end().to_owned();
    if !said.starts_with(Applied::Ended.response()) {
        said.insert_str(
            0,
            &format!("{}\n", super::channel_settings::notices::KEEP_CHAT),
        );
    }
    format!("{subject} 바꾸지 않았어요.\n{said}")
}

fn failure(result: TerminationResult) -> String {
    let (outcome, detail) = result.outcome();
    tracing::warn!(outcome, %detail, "restart termination did not complete");
    match result {
        TerminationResult::Refused(_) | TerminationResult::Disabled => REFUSED.into(),
        _ => unconfirmed(),
    }
}
