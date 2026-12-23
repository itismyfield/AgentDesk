//! Shared provider invocation for user intake and explicit headless turns.
//! Keep their provider selection, cancellation and session options identical.

use std::sync::{Arc, mpsc::Sender};
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;

use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::codex_absence::InflightObs;
use crate::services::discord::inflight::{ManagedSubmission, SubmissionFailure};
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::router::intake_dispatch::replay_admission::ReplayStart;
use crate::services::provider::{CancelToken, ProviderKind, StreamJsonDialectId};
use crate::services::provider_teardown::TeardownClearance;
use crate::services::turn_host::{HerdrRefusal, HerdrTurnPlan, ReturnPlan, TurnHost};
use crate::services::{claude, claude_tui, codex};

#[cfg(unix)]
mod owner_input;
#[cfg(unix)]
pub(in crate::services::discord) mod start_failure;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use owner_input::hand_busy;
#[cfg(unix)]
pub(in crate::services::discord) use owner_input::{
    OwnerTurn, admit_start as owner_admit_start, recover as owner_recover, wake as owner_wake,
};
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use owner_input::{
    RootRecoveryDriveEvent, install_root_recovery_drive_probe, install_root_recovery_launch,
    owner_drive as owner_drive_for_test, start_idle as start_idle_for_test, wake_drive_for_test,
};
pub(in crate::services::discord) fn permits_cold_dispatch(
    host: &TurnHost,
    logical: Option<&str>,
) -> bool {
    let absent =
        logical.is_some_and(crate::services::discord::previous_provider_session::tmux_missing);
    crate::services::turn_host::permits_cold_dispatch(host, absent)
}
pub(super) mod replay_scope;
mod stream_json_turn;
pub(super) use stream_json_turn::AgyForeground;

/// No input owner runs a turn off unix.
#[cfg(not(unix))]
pub(in crate::services::discord) enum OwnerTurn {}
#[cfg(not(unix))]
impl OwnerTurn {
    pub(in crate::services::discord) fn front(
        &self,
    ) -> &crate::services::turn_orchestrator::OwnerFront {
        match *self {}
    }
    pub(in crate::services::discord) async fn complete_locally(self) {
        match self {}
    }
    pub(in crate::services::discord) fn restart_operation(&self) -> Option<&str> {
        match *self {}
    }
}

#[derive(Clone)]
pub(super) struct StreamingTurn<'a> {
    #[cfg(unix)]
    pub native_context: Option<serde_json::Value>,
    pub pool: Option<&'a sqlx::PgPool>,
    pub registration_origin: Option<bool>,
    pub agy_foreground: Option<AgyForeground>,
    /// The bot whose channel lease a Herdr turn takes to resolve an unplaced launch.
    pub shared: Option<&'a Arc<crate::services::discord::SharedData>>,
    pub provider: &'a ProviderKind,
    pub prompt: &'a str,
    pub session_id: Option<&'a str>,
    pub working_dir: &'a str,
    pub system_prompt: Option<&'a str>,
    pub allowed_tools: &'a [String],
    pub cancel: Arc<CancelToken>,
    pub codex_observation: Option<&'a InflightObs>,
    pub tmux_session_name: Option<&'a str>,
    /// Host-guard verdict for the turn's tmux teardowns, judged before spawn.
    pub teardown: Option<&'a TeardownClearance>,
    pub host: &'a TurnHost,
    pub channel_id: u64,
    pub model: Option<&'a str>,
    pub native_fast_mode: Option<bool>,
    /// The channel's requested reasoning effort for the provider launch.
    pub effort: Option<&'a str>,
    pub compact_percent: Option<u64>,
    pub compact_lower_bound_tokens: u64,
    pub compact_token_limit: Option<u64>,
    pub force_fresh: bool,
    /// Pre-payload fence of a managed Claude TUI turn; only the Claude legacy driver reads it.
    pub submission: Option<&'a ManagedSubmission>,
}

#[cfg(all(test, unix))]
impl<'a> StreamingTurn<'a> {
    fn test_fixture(
        pool: Option<&'a sqlx::PgPool>,
        provider: &'a ProviderKind,
        host: &'a TurnHost,
        channel: u64,
        pane: Option<&'a str>,
        prompt: &'a str,
    ) -> Self {
        Self {
            #[cfg(unix)]
            native_context: None,
            pool,
            registration_origin: None,
            agy_foreground: None,
            shared: None,
            provider,
            prompt,
            session_id: None,
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            cancel: Arc::new(CancelToken::new()),
            codex_observation: None,

            tmux_session_name: pane,
            teardown: None,
            host,
            channel_id: channel,
            model: None,
            native_fast_mode: None,
            effort: None,
            compact_percent: None,
            compact_lower_bound_tokens: 0,
            compact_token_limit: None,
            force_fresh: false,
            submission: None,
        }
    }
}

pub(super) async fn observe_codex_turn(
    provider: &ProviderKind,
    channel: u64,
    tmux: Option<&str>,
    host: &TurnHost,
    token: &Arc<CancelToken>,
) -> Option<InflightObs> {
    if !matches!(provider, ProviderKind::Codex) || !matches!(host, TurnHost::Tmux) {
        return None;
    }
    let tmux = tmux?;
    let episode = async {
        crate::services::discord::inflight::read_only_owner_snapshot::codex_episode_snapshot(
            channel, tmux, token,
        )
        .await
        .map(|snapshot| snapshot.episode().clone())
    };
    crate::services::discord::codex_absence::observe_turn(channel, tmux, token, episode).await
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) struct InputEffectProbe {
    pub channel: u64,
    /// Receives the thread the provider ran on, so a caller can tell it left the async task.
    pub entered: tokio::sync::oneshot::Sender<std::thread::ThreadId>,
    pub release: std::sync::mpsc::Receiver<()>,
    pub terminal_before_release: bool,
}
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static INPUT_EFFECT_PROBE: std::sync::Mutex<
    Option<InputEffectProbe>,
> = std::sync::Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
pub(super) type InputEffectObserver = Box<dyn FnOnce(String) + Send>;
#[cfg(any(test, feature = "test-support"))]
pub(super) static INPUT_EFFECT_OBSERVER: std::sync::Mutex<Option<(u64, InputEffectObserver)>> =
    std::sync::Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
pub(super) struct SubmittedPrompt {
    pub prompt: String,
    pub session_id: Option<String>,
}
#[cfg(any(test, feature = "test-support"))]
pub(super) static INPUT_PROMPT_PROBE: std::sync::Mutex<
    Option<(u64, tokio::sync::oneshot::Sender<SubmittedPrompt>)>,
> = std::sync::Mutex::new(None);
/// Provider dispatches a test counts on one channel; a counted dispatch with no effect probe left
/// is refused, so a duplicate start never reaches the real provider.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static COUNTED_DISPATCHES: std::sync::Mutex<Option<(u64, usize)>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
static COUNTED_FALLBACKS: std::sync::Mutex<Option<(u64, usize)>> = std::sync::Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
fn count_dispatch(
    counter: &std::sync::Mutex<Option<(u64, usize)>>,
    channel: u64,
) -> Result<(), String> {
    let mut counted = counter.lock().unwrap();
    let Some((_, count)) = counted.as_mut().filter(|(counted, _)| *counted == channel) else {
        return Ok(());
    };
    *count += 1;
    let probed = INPUT_EFFECT_PROBE
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|probe| probe.channel == channel);
    if probed {
        Ok(())
    } else {
        Err("counted test dispatch has no provider probe".into())
    }
}
#[cfg(any(test, feature = "test-support"))]
fn input_effect_probe(
    turn: &StreamingTurn<'_>,
    sender: &Sender<StreamMessage>,
) -> Option<Result<(), String>> {
    let probe = {
        let mut slot = INPUT_EFFECT_PROBE.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|probe| probe.channel == turn.channel_id)
        {
            slot.take()
        } else {
            None
        }
    }?;
    let observer = {
        let mut slot = INPUT_EFFECT_OBSERVER.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|(channel, _)| *channel == turn.channel_id)
        {
            slot.take().map(|(_, observer)| observer)
        } else {
            None
        }
    };
    if let Some(observer) = observer {
        observer(turn.provider.as_str().to_owned());
    }
    let _ = probe.entered.send(std::thread::current().id());
    let terminal = || {
        sender
            .send(StreamMessage::Done {
                result: input_result::take_result(turn.channel_id),
                session_id: Some("input-effect-provider".into()),
            })
            .map_err(|error| error.to_string())
    };
    if probe.terminal_before_release {
        let result = terminal();
        // Sender disconnect also releases the fixture during assertion unwinding.
        let _ = probe.release.recv_timeout(Duration::from_secs(30));
        Some(result)
    } else {
        let _ = probe.release.recv_timeout(Duration::from_secs(30));
        Some(terminal())
    }
}

/// Stands in for the Claude driver inside the submission scope, on the real provider thread.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) type ClaudeLegacyProbe =
    Box<dyn FnOnce() -> Result<(), String> + Send>;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static CLAUDE_LEGACY_PROBE: std::sync::Mutex<
    Option<(u64, ClaudeLegacyProbe)>,
> = std::sync::Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static CLAUDE_LEGACY_DONE: std::sync::Mutex<
    Option<(u64, String)>,
> = std::sync::Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
fn claude_legacy_probe(channel: u64) -> Option<Result<(), String>> {
    let mut slot = CLAUDE_LEGACY_PROBE.lock().unwrap();
    if !slot.as_ref().is_some_and(|(probed, _)| *probed == channel) {
        return None;
    }
    slot.take().map(|(_, probe)| probe())
}

/// User and headless workers report panic failures through the same bridge message.
pub(super) fn producer_panic(scope: &str, info: Box<dyn std::any::Any + Send>) -> StreamMessage {
    let message = if let Some(value) = info.downcast_ref::<String>() {
        value.clone()
    } else if let Some(value) = info.downcast_ref::<&str>() {
        value.to_string()
    } else {
        "unknown panic".to_string()
    };
    tracing::error!("  [{}] PANIC: {}", scope, message);
    StreamMessage::Error {
        message: format!("Internal error (panic): {}", message),
        stdout: String::new(),
        stderr: String::new(),
        exit_code: None,
    }
}

/// The bridge message for a provider `Err`. A prompt held before submit sends none, so the
/// bridge keeps the Waiting row instead of finishing the turn as a provider failure.
pub(super) fn producer_error(
    submission: Option<&ManagedSubmission>,
    channel_id: u64,
    error: String,
) -> Option<StreamMessage> {
    if submission.is_some_and(|attempt| attempt.preparation_hold().is_some()) {
        return None;
    }
    match submission.map(ManagedSubmission::classify_failure) {
        Some(SubmissionFailure::GuardedStopped(run)) => {
            tracing::warn!(channel_id, ?run, "guarded Claude submission remains held");
            return None;
        }
        Some(SubmissionFailure::GuardedRunning) => return None,
        Some(SubmissionFailure::PreSubmitPersistenceRefused(refused)) => {
            tracing::warn!(channel_id, %refused, "provider held the prompt before submit");
            return None;
        }
        Some(SubmissionFailure::IdleStashObserved) => {
            tracing::warn!(
                channel_id,
                "provider failed after an observed idle-stash delivery"
            );
        }
        Some(SubmissionFailure::SubmissionIndeterminate) => {
            tracing::warn!(channel_id, "provider failed after the submission fence");
        }
        Some(SubmissionFailure::ProviderExecutionFailed) | None => {}
    }
    Some(StreamMessage::Error {
        message: error,
        stdout: String::new(),
        stderr: String::new(),
        exit_code: None,
    })
}

pub(super) fn execute(
    turn: StreamingTurn<'_>,
    start: ReplayStart,
    sender: Sender<StreamMessage>,
    owner: Option<OwnerTurn>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        start_failure::run(turn, start, sender, owner)
    }
    #[cfg(not(unix))]
    {
        execute_inner(turn, start, sender, owner).map_err(String::from)
    }
}

fn execute_inner(
    turn: StreamingTurn<'_>,
    start: ReplayStart,
    sender: Sender<StreamMessage>,
    owner: Option<OwnerTurn>,
) -> crate::services::discord::queue_io::input_owner::refusal::Attempt {
    if turn
        .agy_foreground
        .as_ref()
        .is_some_and(AgyForeground::requires_agy)
        && (*turn.provider != ProviderKind::Antigravity
            || !matches!(turn.host, TurnHost::Tmux)
            || owner.is_some())
    {
        return Err("agy iMessage turn cannot use another execution path".into());
    }
    let start = if start.receipt_id().is_some() {
        let scope = replay_scope::selected(turn.provider, turn.channel_id, turn.tmux_session_name);
        start
            .in_scope(scope.driver.as_str(), scope.runtime)
            .map_err(|error| format!("replay driver scope changed: {error:?}"))?
    } else {
        start
    };
    // Spent before any driver, Herdr included, so a protected start's first input needs its permit.
    let target = EffectTarget::ProviderStart {
        provider: turn.provider.as_str().to_string(),
        channel: turn.channel_id.to_string(),
    };
    start
        .spend(&target, turn.prompt, &turn.cancel)
        .map_err(|refusal| format!("replay start refused: {refusal:?}"))?;
    // The session comes back from Herdr first, then the owner or the driver runs it on tmux under
    // a clearance that tears nothing down.
    let (tmux, mut turn) = (TurnHost::Tmux, turn);
    let returned;
    if let TurnHost::Return(plan) = turn.host {
        return_to_tmux(&turn, plan)?;
        returned = TeardownClearance::Returned(
            turn.teardown
                .and_then(TeardownClearance::create_permit)
                .cloned(),
        );
        (turn.host, turn.teardown) = (&tmux, Some(&returned));
    }
    #[cfg(unix)]
    if let Some(owner) = owner {
        if *turn.provider == ProviderKind::Claude && matches!(turn.host, TurnHost::Herdr(_)) {
            let channel = turn.channel_id;
            let claim = (
                owner.mailbox().clone(),
                owner.front().clone(),
                owner.claim().number(),
            );
            return herdr::with_claimed_original(channel, claim, || {
                owner_input::execute_owned(turn, sender, owner)
            });
        }
        return owner_input::execute_owned(turn, sender, owner);
    }
    #[cfg(not(unix))]
    if let Some(owner) = owner {
        match owner {}
    }
    #[cfg(all(any(test, feature = "test-support"), unix))]
    match owner_input::take(&turn) {
        Some(owner_input::Taken::Done(result)) => return result,
        Some(owner_input::Taken::Launch(launch)) => {
            return launch.finish(|| drive(turn, sender)).0;
        }
        None => {}
    }
    drive(turn, sender).map_err(Into::into)
}

fn drive(turn: StreamingTurn<'_>, sender: Sender<StreamMessage>) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    if matches!(
        turn.host,
        TurnHost::Herdr(_) | TurnHost::Tmux | TurnHost::StreamJson
    ) {
        count_dispatch(&COUNTED_DISPATCHES, turn.channel_id)?;
        {
            let mut probe = INPUT_PROMPT_PROBE.lock().unwrap();
            if probe
                .as_ref()
                .is_some_and(|(channel, _)| *channel == turn.channel_id)
            {
                let (_, capture) = probe.take().unwrap();
                let _ = capture.send(SubmittedPrompt {
                    prompt: turn.prompt.to_owned(),
                    session_id: turn.session_id.map(str::to_owned),
                });
            }
        }
        if let Some(result) = input_effect_probe(&turn, &sender) {
            return result;
        }
    }
    match turn.host {
        TurnHost::StreamJson if *turn.provider != ProviderKind::Antigravity => {
            return Err("stream-json provider mismatch".into());
        }
        TurnHost::Tmux | TurnHost::StreamJson => {}
        TurnHost::Refused(refusal) => return Err(refusal.to_string()),
        // A Herdr turn never falls back to another driver.
        TurnHost::Herdr(plan) => return herdr_turn(&turn, plan, sender),
        // `execute` brings a returning session back before any driver runs.
        TurnHost::Return(_) => return Err("herdr return: not returned before the turn".into()),
    }
    #[cfg(test)]
    count_dispatch(&COUNTED_FALLBACKS, turn.channel_id)?;
    #[cfg(unix)]
    let _registration =
        crate::services::discord::session_locator::RegistrationScope::enter_for_legacy_launch(
            turn.pool,
            turn.shared
                .map(|shared| shared.token_hash.as_str())
                .unwrap_or(""),
            turn.provider,
            turn.channel_id,
            turn.tmux_session_name,
            turn.cancel.turn_nonce(),
            turn.registration_origin,
        )?;
    let _execution_guard = crate::services::cluster::execution_capacity::acquire(
        turn.pool,
        turn.provider.as_str(),
        turn.channel_id,
        Arc::clone(&turn.cancel),
    )?;
    let turn = StreamingTurn {
        system_prompt: turn.system_prompt.and_then(|prompt| {
            crate::services::provider::system_prompt_for_provider_turn(
                turn.provider,
                turn.session_id,
                prompt,
            )
        }),
        ..turn
    };
    #[cfg(any(test, feature = "test-support"))]
    let _driver_setup =
        crate::services::discord::codex_absence::test_setup::enter(turn.channel_id, turn.prompt);
    match turn.provider.clone() {
        ProviderKind::Claude => claude_tui::guarded_outcome::with_owner(
            turn.submission.map(ManagedSubmission::observer),
            || {
                claude_tui::submission_fence::with_scope(
                    turn.submission.map(ManagedSubmission::fence),
                    || {
                        #[cfg(any(test, feature = "test-support"))]
                        if let Some(result) = claude_legacy_probe(turn.channel_id) {
                            if result.is_ok() {
                                let mut done = CLAUDE_LEGACY_DONE.lock().unwrap();
                                if done
                                    .as_ref()
                                    .is_some_and(|(channel, _)| *channel == turn.channel_id)
                                {
                                    let (_, result) = done.take().unwrap();
                                    let _ = sender.send(StreamMessage::Done {
                                        result,
                                        session_id: Some("start-failure-fixture".into()),
                                    });
                                }
                            }
                            return result;
                        }
                        claude::execute_command_streaming(
                            turn.prompt,
                            turn.session_id,
                            turn.working_dir,
                            sender,
                            turn.system_prompt,
                            Some(turn.allowed_tools),
                            Some(turn.cancel),
                            turn.tmux_session_name,
                            turn.teardown,
                            Some(turn.channel_id),
                            Some(turn.provider.clone()),
                            turn.model,
                            turn.native_fast_mode,
                            turn.effort,
                            turn.compact_percent,
                            turn.compact_lower_bound_tokens,
                        )
                    },
                )
            },
        ),
        ProviderKind::Codex => codex::execute_command_streaming_observed(
            codex::CommandStreamingRequest {
                prompt: turn.prompt,
                session_id: turn.session_id,
                working_dir: turn.working_dir,
                sender,
                system_prompt: turn.system_prompt,
                allowed_tools: Some(turn.allowed_tools),
                cancel_token: Some(turn.cancel),
                tmux_session_name: turn.tmux_session_name,
                teardown: turn.teardown,
                report_channel_id: Some(turn.channel_id),
                report_provider: Some(turn.provider.clone()),
                model: turn.model,
                effort: turn.effort,
                fast_mode_enabled: turn.native_fast_mode,
                compact_token_limit: turn.compact_token_limit,
                force_fresh_provider_session: turn.force_fresh,
            },
            turn.codex_observation,
        ),
        ProviderKind::Antigravity => {
            stream_json_turn::execute(StreamJsonDialectId::Agy, &turn, sender)
        }
        ProviderKind::Unsupported(name) => {
            let _ = sender.send(StreamMessage::Error {
                message: format!("Provider '{}' is not installed", name),
                stdout: String::new(),
                stderr: String::new(),
                exit_code: None,
            });
            Ok(())
        }
    }
}

/// Hands the channel's Herdr execution back to tmux before its tmux turn runs.
#[cfg(unix)]
fn return_to_tmux(turn: &StreamingTurn<'_>, plan: &ReturnPlan) -> Result<(), String> {
    use crate::services::claude::herdr_return::{ProductionPorts, ReturnTurn, execute};
    let pool = turn.pool.ok_or("herdr return: no database")?;
    let back = ReturnTurn {
        pool,
        channel_id: turn.channel_id,
        working_dir: turn.working_dir,
        session_id: turn.session_id,
        force_fresh: turn.force_fresh,
    };
    execute(
        &back,
        plan,
        &tokio::runtime::Handle::current(),
        &ProductionPorts,
    )
}

#[cfg(not(unix))]
fn return_to_tmux(_turn: &StreamingTurn<'_>, plan: &ReturnPlan) -> Result<(), String> {
    let _ = (&plan.row, &plan.record);
    Err("herdr return: unix only".into())
}

/// The switch is read first; off, the turn is refused before any I/O.
#[cfg_attr(not(unix), allow(unused_variables))]
fn herdr_turn(
    turn: &StreamingTurn<'_>,
    plan: &HerdrTurnPlan,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    #[cfg(unix)]
    if crate::services::turn_host::herdr_turn_switched_on_for(turn.provider) {
        return herdr::execute(turn, plan, sender);
    }
    let refusal = HerdrRefusal::ExecutorNotWired;
    tracing::warn!(endpoint = %plan.endpoint.config_key, bootstrap = plan.bootstrap, "{refusal}");
    Err(refusal.to_string())
}

#[cfg(unix)]
mod herdr {
    use std::sync::{Arc, mpsc::Sender};

    use sqlx::PgPool;
    use tokio::runtime::Handle;

    use super::StreamingTurn;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLookupKey, HostedOwner,
    };
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::claude::herdr_turn::{self, AttachRequest, HerdrTurn, HerdrTurnPorts};
    use crate::services::claude_tui::hook_server::{HookEvent, subscribe_hook_events};
    use crate::services::codex::herdr_turn::{
        CodexHerdrPorts, CodexHerdrTurn, restart_intent::EffortResume,
    };
    use crate::services::discord::commands::effort_restart::intent;
    use crate::services::discord::recovery_engine::host_reconcile::reconcile_hosted_session_pg;
    use crate::services::discord::session_transition::UnplacedLease;
    use crate::services::discord::tui_prompt_relay::herdr_source::{
        HerdrSourceAttach, attach_launched_codex_herdr_source, attach_launched_herdr_source,
    };
    use crate::services::herdr_launch::{HerdrLaunchHost, OwnerPort};
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::HerdrTarget;
    use crate::services::session_host::{
        HerdrEndpointId, HerdrExecutionReader, HerdrPaneEvidence, HerdrPaneReading,
    };
    use crate::services::tui_prompt_dedupe::binding_events::SourceId;
    use crate::services::turn_host::HerdrTurnPlan;
    use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};

    pub(super) fn with_claimed_original<R>(
        channel: u64,
        (mailbox, front, number): (
            ChannelMailboxHandle,
            (Option<String>, PendingQueueItem),
            u64,
        ),
        run: impl FnOnce() -> R,
    ) -> R {
        let original = move || {
            let front = front.clone();
            let runtime = Handle::try_current().map_err(|error| error.to_string())?;
            runtime.block_on(mailbox.v2_request(move |slot| {
                let owner = slot.as_ref().ok_or("child input owner unavailable")?;
                let item = &front.1;
                if item.channel_id != Some(channel)
                    || owner.claim_number() != number
                    || !owner.claimed(item.message_id, &front)
                {
                    return Err("original child input no longer claimed".into());
                }
                Ok((item.message_id, item.queued_generation))
            }))
        };
        HerdrTurn::with_claimed_child_original(channel, original, run)
    }

    pub(super) fn execute(
        turn: &StreamingTurn<'_>,
        plan: &HerdrTurnPlan,
        sender: Sender<StreamMessage>,
    ) -> Result<(), String> {
        let pool = turn.pool.ok_or("herdr turn: no database")?;
        let _execution_guard = crate::services::cluster::execution_capacity::acquire(
            turn.pool,
            turn.provider.as_str(),
            turn.channel_id,
            Arc::clone(&turn.cancel),
        )?;
        let ports = BootPorts {
            pool,
            channel_id: turn.channel_id,
            shared: turn.shared,
        };
        if *turn.provider == ProviderKind::Codex {
            let codex = CodexHerdrTurn {
                pool,
                owner: owner(turn.provider, turn.channel_id)?,
                channel_id: turn.channel_id,
                endpoint: plan.endpoint.clone(),
                row: plan.row.as_ref().map(|observed| &observed.record),
                prompt: turn.prompt,
                working_dir: turn.working_dir,
                system_prompt: turn.system_prompt,
                allowed_tools: turn.allowed_tools,
                model: turn.model,
                effort: turn.effort,
                fast_mode: turn.native_fast_mode,
                compact_token_limit: turn.compact_token_limit,
                cancel: Some(Arc::clone(&turn.cancel)),
                bootstrap: plan.bootstrap,
            };
            let key = crate::services::platform::active_provider_context(turn.provider.as_str())
                .and_then(|context| context.session_key);
            let child = plan.codex_child(turn.channel_id, key.as_deref(), &codex.owner)?;
            return crate::services::codex::herdr_turn::execute_planned(
                codex, child, &ports, sender,
            );
        }
        let mut herdr = claude_turn(turn, plan, pool, owner(turn.provider, turn.channel_id)?);
        let key = crate::services::platform::active_provider_context(turn.provider.as_str())
            .and_then(|context| context.session_key);
        let child = herdr.plan_child(plan, key.as_deref())?;
        herdr.force_fresh |= child.is_some();
        herdr_turn::dispatch::execute_planned(herdr, child, &ports, sender)
    }

    pub(super) fn claude_turn<'a>(
        turn: &StreamingTurn<'a>,
        plan: &'a HerdrTurnPlan,
        pool: &'a PgPool,
        row_owner: HostedOwner,
    ) -> HerdrTurn<'a> {
        HerdrTurn {
            pool,
            owner: row_owner,
            channel_id: turn.channel_id,
            endpoint: plan.endpoint.clone(),
            row: plan.row.as_ref().map(|observed| &observed.record),
            prompt: turn.prompt,
            working_dir: turn.working_dir,
            session_id: turn.session_id,
            force_fresh: turn.force_fresh,
            system_prompt: turn.system_prompt.filter(|prompt| !prompt.is_empty()),
            model: turn.model,
            effort: turn.effort,
            fast_mode: turn.native_fast_mode,
            hook_endpoint: crate::services::claude_tui::hook_server::current_hook_endpoint(),
            cancel: Some(Arc::clone(&turn.cancel)),
        }
    }

    /// The channel's canonical row owner, named by the session key the turn runs under.
    fn owner(provider: &ProviderKind, channel_id: u64) -> Result<HostedOwner, String> {
        let context = crate::services::platform::active_provider_context(provider.as_str());
        let key = context.and_then(|context| context.session_key);
        let identity = key
            .as_deref()
            .and_then(crate::services::discord::session_identity::SessionIdentity::parse);
        let Some((token_hash, logical_key)) =
            identity.and_then(|identity| Some((identity.token_hash?, identity.tmux_name)))
        else {
            return Err(format!("herdr turn: no namespaced session key ({key:?})"));
        };
        let node = crate::config::session_hosts::local_node();
        let root = crate::config::runtime_root().map(|root| root.display().to_string());
        Ok(HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: token_hash,
            channel_id: channel_id.to_string(),
            logical_key,
            owner_node: node.ok_or("herdr turn: no cluster.instance_id")?,
            runtime_root: root.ok_or("herdr turn: no runtime root")?,
        })
    }

    pub(super) struct BootPorts<'a> {
        pub(super) pool: &'a PgPool,
        pub(super) channel_id: u64,
        pub(super) shared: Option<&'a Arc<crate::services::discord::SharedData>>,
    }

    impl CodexHerdrPorts for BootPorts<'_> {
        fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
            herdr_turn::boot_launch_host()
        }

        fn attach(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            source: &SourceId,
            target: &HerdrTarget,
        ) -> Result<bool, String> {
            let reader = GateReader::of(record, target)?;
            let attached = Handle::current().block_on(attach_launched_codex_herdr_source(
                self.pool,
                owner,
                self.channel_id,
                &record.execution_nonce,
                source,
                &reader,
            ));
            match attached {
                HerdrSourceAttach::Published { bound, .. } => Ok(bound),
                other => Err(format!("herdr turn: codex source not attached: {other:?}")),
            }
        }

        fn confirm_bound(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            target: &HerdrTarget,
        ) -> Result<(), String> {
            self.confirmed(owner, record, target)
        }

        fn save_settings_resume(
            &self,
            record: &HostedExecution,
            native: String,
        ) -> Result<String, String> {
            let shared = self.shared.ok_or("no Codex restart owner")?;
            let channel = poise::serenity_prelude::ChannelId::new(self.channel_id);
            Handle::current().block_on(async {
                let persistence = shared.queue_persistence_context(&shared.provider, channel);
                shared
                    .mailbox(channel)
                    .v2_ensure_channel(&persistence, channel)
                    .await?;
                intent::record_herdr(shared, channel, record, native, None).await
            })
        }

        fn cancel_settings_resume(&self, operation: String) -> Result<(), String> {
            let shared = self.shared.ok_or("no Codex restart owner")?;
            let channel = poise::serenity_prelude::ChannelId::new(self.channel_id);
            Handle::current()
                .block_on(intent::cancel(shared, channel, operation))
                .map(drop)
        }

        fn effort_resume(&self) -> Result<Option<EffortResume>, String> {
            let Some(shared) = self.shared else {
                return Ok(None);
            };
            let channel = poise::serenity_prelude::ChannelId::new(self.channel_id);
            Handle::current().block_on(intent::herdr_resume(shared, channel))
        }

        fn unplaced_lease(&self, _: &HostedOwner) -> Result<UnplacedLease, String> {
            self.lease()
        }

        fn owner_port(&self) -> OwnerPort {
            crate::services::discord::HERDR_OWNER_PORT
        }
    }

    impl HerdrTurnPorts for BootPorts<'_> {
        fn child(
            &self,
            turn: &crate::services::claude::herdr_turn::HerdrTurn<'_>,
            nonce: &str,
        ) -> Result<Option<Arc<dyn crate::services::claude::herdr_turn::ChildExecution>>, String>
        {
            crate::services::claude::herdr_turn::child::of(turn, nonce)
        }

        fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
            herdr_turn::boot_launch_host()
        }

        fn hook_events(&self) -> tokio::sync::broadcast::Receiver<HookEvent> {
            subscribe_hook_events()
        }

        fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
            let reader = GateReader::of(request.record, request.target)?;
            let attached = Handle::current().block_on(attach_launched_herdr_source(
                self.pool,
                request.owner,
                self.channel_id,
                &request.record.execution_nonce,
                request.session_id,
                request.transcript,
                &reader,
            ));
            match attached {
                HerdrSourceAttach::Published { bound, .. } => Ok(bound),
                other => Err(format!("herdr turn: source not attached: {other:?}")),
            }
        }

        fn confirm_bound(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            target: &HerdrTarget,
        ) -> Result<(), String> {
            self.confirmed(owner, record, target)
        }

        fn unplaced_lease(&self, _: &HostedOwner) -> Result<UnplacedLease, String> {
            self.lease()
        }

        fn owner_port(&self) -> OwnerPort {
            crate::services::discord::HERDR_OWNER_PORT
        }

        fn hold_notice(&self) -> Option<Arc<herdr_turn::HoldNotice>> {
            let (pool, channel, runtime) = (self.pool.clone(), self.channel_id, Handle::current());
            let post = crate::services::discord::queue_io::retained_notice::input_hold;
            Some(Arc::new(move |nonce: &str, hold: &str| {
                runtime.block_on(post(&pool, "claude", channel, (nonce, hold)))
            }))
        }
    }

    impl BootPorts<'_> {
        /// Waits on the channel's transition lease as any transition claim does.
        fn lease(&self) -> Result<UnplacedLease, String> {
            let shared = self.shared.ok_or("no channel lease")?;
            let channel = crate::services::discord::ChannelId::new(self.channel_id);
            Handle::current()
                .block_on(UnplacedLease::acquire(shared.as_ref(), channel))
                .map_err(|_| "transition_busy".to_string())
        }

        /// `Ok` only while the reconcile reads the Bound execution as a match.
        fn confirmed(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            target: &HerdrTarget,
        ) -> Result<(), String> {
            let reader = GateReader::of(record, target)?;
            let identity = crate::db::dispatched_session_canonical_identity::CanonicalSessionIdentity {
                kind: crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
                discord_token_hash: &owner.discord_token_hash,
                channel_id: &owner.channel_id,
            };
            let provider = &owner.provider;
            let key = HostedLookupKey::Canonical { provider, identity };
            let verdict =
                Handle::current().block_on(reconcile_hosted_session_pg(self.pool, key, &reader));
            if verdict.admits_reconnect() {
                return Ok(());
            }
            Err(format!(
                "herdr turn: bound execution not confirmed: {verdict:?}"
            ))
        }
    }

    /// The pane as its own gate reads it: the stored execution only when the gate's probe confirms
    /// root, provider and nonce on one server; never a guess.
    struct GateReader<'a> {
        endpoint: HerdrEndpointId,
        pane: &'a str,
        evidence: HerdrPaneEvidence,
        target: &'a HerdrTarget,
    }

    impl<'a> GateReader<'a> {
        fn of(record: &'a HostedExecution, target: &'a HerdrTarget) -> Result<Self, String> {
            let (Some(location), Some(expected)) = (&record.location, &record.expected) else {
                return Err("herdr turn: the execution has no launch evidence".into());
            };
            let evidence = HerdrPaneEvidence {
                binding_nonce: Some(expected.binding_nonce.clone()),
                root: Some(expected.root.clone()),
                provider_process: Some(expected.provider_process.clone()),
                agent_session_id: None,
            };
            Ok(Self {
                endpoint: HerdrEndpointId::of(location),
                pane: &location.pane_id,
                evidence,
                target,
            })
        }
    }

    impl HerdrExecutionReader for GateReader<'_> {
        fn endpoint(&self) -> Option<&HerdrEndpointId> {
            Some(&self.endpoint)
        }

        fn read_pane(&self, pane_id: &str) -> HerdrPaneReading {
            if pane_id == self.pane && self.target.execution_confirmed() {
                return HerdrPaneReading::Present(self.evidence.clone());
            }
            HerdrPaneReading::Unreadable("the pane gate did not confirm the execution".into())
        }
    }
}

#[cfg(test)]
#[path = "provider_dispatch_herdr_tests.rs"]
pub(crate) mod herdr_tests;

#[cfg(test)]
#[path = "provider_dispatch_codex_herdr_tests.rs"]
mod codex_herdr_tests;

#[cfg(test)]
#[path = "provider_dispatch_submission_tests.rs"]
mod submission_tests;

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord::router::message_handler) mod input_result;
