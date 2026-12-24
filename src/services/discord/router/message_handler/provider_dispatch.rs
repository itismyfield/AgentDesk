//! Shared provider invocation for user intake and explicit headless turns.
//! Keep their provider selection, cancellation and session options identical.

use std::sync::{Arc, mpsc::Sender};
#[cfg(any(test, feature = "test-support"))]
use std::time::Duration;

use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::replay_policy::permit::EffectTarget;
use crate::services::discord::router::intake_dispatch::replay_admission::ReplayStart;
use crate::services::provider::{CancelToken, ProviderExecutionAdapter, ProviderKind};
use crate::services::turn_host::{HerdrRefusal, HerdrTurnPlan, TurnHost};
use crate::services::{claude, codex};

#[cfg(unix)]
mod owner_input;
#[cfg(unix)]
pub(in crate::services::discord) mod start_failure;
use crate::services::turn_host::recheck_cold_dispatch;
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
pub(super) mod replay_scope;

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
    pub agy_imessage: bool,
    /// The bot whose channel lease a Herdr turn takes to resolve an unplaced launch.
    pub shared: Option<&'a Arc<crate::services::discord::SharedData>>,
    pub provider: &'a ProviderKind,
    pub prompt: &'a str,
    pub session_id: Option<&'a str>,
    pub working_dir: &'a str,
    pub system_prompt: Option<&'a str>,
    pub allowed_tools: &'a [String],
    pub cancel: Arc<CancelToken>,
    pub tmux_session_name: Option<&'a str>,
    pub session_key: Option<&'a str>,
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
            native_context: None,
            pool,
            agy_imessage: false,
            shared: None,
            provider,
            prompt,
            session_id: None,
            working_dir: "/tmp",
            system_prompt: None,
            allowed_tools: &[],
            cancel: Arc::new(CancelToken::new()),
            tmux_session_name: pane,
            session_key: None,
            host,
            channel_id: channel,
            model: None,
            native_fast_mode: None,
            effort: None,
            compact_percent: None,
            compact_lower_bound_tokens: 0,
            compact_token_limit: None,
            force_fresh: false,
        }
    }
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
        recorded_limit: None,
        stderr: String::new(),
        exit_code: None,
    }
}

pub(super) fn producer_error(error: String) -> StreamMessage {
    StreamMessage::Error {
        message: error,
        recorded_limit: None,
        stderr: String::new(),
        exit_code: None,
    }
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
    if turn.agy_imessage {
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

pub(super) fn cold_dispatch_is_current(
    host: &TurnHost,
    pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel: u64,
    key: Option<&str>,
) -> bool {
    tokio::runtime::Handle::try_current().is_ok_and(|runtime| {
        runtime.block_on(recheck_cold_dispatch(host, pool, provider, channel, key))
    })
}

fn drive(turn: StreamingTurn<'_>, sender: Sender<StreamMessage>) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    if matches!(turn.host, TurnHost::Herdr(_) | TurnHost::NonTerminal) {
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
        TurnHost::NonTerminal if *turn.provider == ProviderKind::Antigravity => {
            return Err(HerdrRefusal::ProviderUnsupported {
                provider: turn.provider.as_str().into(),
            }
            .to_string());
        }
        TurnHost::NonTerminal => {}
        TurnHost::Refused(refusal) => return Err(refusal.to_string()),
        // A Herdr turn never falls back to another driver.
        TurnHost::Herdr(plan) => return herdr_turn(&turn, plan, sender),
    }
    #[cfg(test)]
    count_dispatch(&COUNTED_FALLBACKS, turn.channel_id)?;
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
    match turn.provider.execution_adapter() {
        Some(ProviderExecutionAdapter::Claude) => claude::execute_command_streaming(
            turn.prompt,
            turn.session_id,
            turn.working_dir,
            sender,
            turn.system_prompt,
            Some(turn.allowed_tools),
            Some(turn.cancel),
            None,
            Some(turn.channel_id),
            Some(turn.provider.clone()),
            turn.model,
            turn.native_fast_mode,
            turn.effort,
            turn.compact_percent,
            turn.compact_lower_bound_tokens,
        ),
        Some(ProviderExecutionAdapter::Codex) => {
            codex::execute_command_streaming_request(codex::CommandStreamingRequest {
                prompt: turn.prompt,
                session_id: turn.session_id,
                working_dir: turn.working_dir,
                sender,
                system_prompt: turn.system_prompt,
                allowed_tools: Some(turn.allowed_tools),
                cancel_token: Some(turn.cancel),
                tmux_session_name: None,
                report_channel_id: Some(turn.channel_id),
                report_provider: Some(turn.provider.clone()),
                model: turn.model,
                effort: turn.effort,
                fast_mode_enabled: turn.native_fast_mode,
                compact_token_limit: turn.compact_token_limit,
            })
        }
        Some(ProviderExecutionAdapter::AgyAcp) => Err(HerdrRefusal::ProviderUnsupported {
            provider: turn.provider.as_str().into(),
        }
        .to_string()),
        None => {
            let _ = sender.send(StreamMessage::Error {
                message: format!("Provider '{}' is not installed", turn.provider.as_str()),
                recorded_limit: None,
                stderr: String::new(),
                exit_code: None,
            });
            Ok(())
        }
    }
}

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

        fn hold_notice(&self) -> Option<Arc<herdr_turn::HoldNotice>> {
            Some(self.input_hold_notice("codex"))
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

        fn observe_model(&self, selector: &str, answer: &serde_json::Value) {
            if let Some(shared) = self.shared {
                crate::services::discord::model_catalog::record_current_claude_model_answer(
                    &shared.overrides.model_overrides,
                    crate::services::discord::ChannelId::new(self.channel_id),
                    selector,
                    answer,
                );
            }
        }

        fn hold_notice(&self) -> Option<Arc<herdr_turn::HoldNotice>> {
            Some(self.input_hold_notice("claude"))
        }
    }

    impl BootPorts<'_> {
        fn input_hold_notice(&self, provider: &'static str) -> Arc<herdr_turn::HoldNotice> {
            let (pool, channel, runtime) = (self.pool.clone(), self.channel_id, Handle::current());
            let post = crate::services::discord::queue_io::retained_notice::input_hold;
            Arc::new(move |nonce: &str, hold: &str| {
                runtime.block_on(post(&pool, provider, channel, (nonce, hold)))
            })
        }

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

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord::router::message_handler) mod input_result;

#[cfg(test)]
mod agy_admission_tests {
    use crate::services::provider::ProviderKind;
    use crate::services::turn_host::{ExecutionMode, HerdrRefusal, TurnHost, for_key};

    const CHANNEL: u64 = 41;

    #[tokio::test]
    async fn agy_channel_without_a_recorded_writer_refuses_instead_of_printing() {
        let _hosts = crate::config::session_hosts::force_for_test(Some("home"), &[]);
        let agy = ProviderKind::Antigravity;
        let host = for_key(None, &agy, CHANNEL, None, true, ExecutionMode::NonTerminal).await;
        assert!(
            matches!(host, TurnHost::Refused(HerdrRefusal::ProviderUnsupported { provider }) if provider == agy.as_str())
        );
        let dispatch = for_key(None, &agy, CHANNEL, None, false, ExecutionMode::NonTerminal).await;
        assert!(
            matches!(dispatch, TurnHost::Refused(HerdrRefusal::ProviderUnsupported { provider }) if provider == agy.as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn independent_dispatch_and_imessage_refuse_without_emitting_output() {
        use super::{ReplayStart, StreamingTurn, drive, execute};
        let child = {
            let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
            crate::services::discord::admin_host_guard::tests::api_child(concat!(
                module_path!(),
                "::independent_dispatch_and_imessage_refuse_without_emitting_output"
            ))
        };
        if !child {
            return;
        }
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let mut turn = StreamingTurn::test_fixture(
            None,
            &ProviderKind::Antigravity,
            &TurnHost::NonTerminal,
            CHANNEL,
            None,
            "hello",
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let refusal = HerdrRefusal::ProviderUnsupported {
            provider: turn.provider.as_str().into(),
        };
        assert_eq!(
            drive(turn.clone(), tx.clone()).unwrap_err(),
            refusal.to_string()
        );
        turn.agy_imessage = true;
        assert_eq!(
            execute(turn, ReplayStart::legacy(), tx, None).unwrap_err(),
            "agy iMessage turn cannot use another execution path"
        );
        assert!(rx.try_iter().next().is_none());
    }
}
