#[cfg(unix)]
use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::services::agent_protocol::StreamMessage;
#[cfg(unix)]
use crate::services::turn_host::{HostedRefusal, TurnHost};
#[cfg(unix)]
use crate::{domain::provider::ProviderKind, services::provider::CancelToken};

pub mod owner_input;
#[cfg(unix)]
pub mod start_failure;
#[cfg(not(any(test, feature = "test-support")))]
pub use owner_input::wake as owner_wake;
pub use owner_input::{OwnerTurn, admit_start as owner_admit_start, recover as owner_recover};
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn owner_wake(
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    channel: crate::domain::ids::ChannelId,
) {
    (shared.owner_wake)(shared, channel);
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use owner_input::{
    RootRecoveryDriveEvent, install_root_recovery_drive_probe, install_root_recovery_launch,
    owner_drive as owner_drive_for_test, start_granted_front as start_idle_for_test,
    wake_drive_for_test,
};

pub(super) use stream::StreamingTurn;
mod stream {
    use crate::services::turn_host::TurnHost;
    use crate::{domain::provider::ProviderKind, services::provider::CancelToken};
    use std::sync::Arc;
    #[derive(Clone)]
    pub(in crate::services::discord::router::message_handler) struct StreamingTurn<'a> {
        #[cfg(unix)]
        pub native_context: Option<serde_json::Value>,
        pub pool: Option<&'a sqlx::PgPool>,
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
        pub effort: Option<&'a str>,
        pub compact_token_limit: Option<u64>,
        pub force_fresh: bool,
    }
}
#[cfg(all(test, unix))]
mod fixtures {
    use super::*;

    impl<'a> StreamingTurn<'a> {
        pub(super) fn test_fixture(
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
                compact_token_limit: None,
                force_fresh: false,
            }
        }
    }
}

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
        stderr: String::new(),
    }
}

pub(super) fn producer_error(error: String) -> StreamMessage {
    StreamMessage::Error {
        message: error,
        stderr: String::new(),
    }
}

pub(super) fn execute(
    turn: StreamingTurn<'_>,
    sender: Sender<StreamMessage>,
    owner: Option<OwnerTurn>,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        use crate::services::session_host::thread_host::registration;
        let original = registration(turn.channel_id).and_then(|m| m.original);
        let mut turn = turn;
        if let Some(dir) = original.as_ref().and_then(|at| at.cwd.to_str()) {
            turn.working_dir = dir;
        }
        execute_with_recovery(turn, sender, owner)
    }
    #[cfg(not(unix))]
    {
        execute_inner(turn, sender, owner).map_err(String::from)
    }
}

fn execute_inner(
    turn: StreamingTurn<'_>,
    sender: Sender<StreamMessage>,
    owner: Option<OwnerTurn>,
) -> crate::services::discord::queue_io::input_owner::refusal::Attempt {
    #[cfg(unix)]
    if let Some(owner) = owner {
        if *turn.provider == ProviderKind::Claude && matches!(turn.host, TurnHost::Hosted(_)) {
            let channel = turn.channel_id;
            let claim = (
                owner.mailbox().clone(),
                owner.claim().front().clone(),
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
        owner.defer_before_submit("recorded input cannot run through terminal dispatch");
        return Err("recorded input requires an ACP handoff".into());
    }
    drive(turn, sender).map_err(Into::into)
}

#[cfg(unix)]
fn execute_with_recovery(
    turn: StreamingTurn<'_>,
    sender: Sender<StreamMessage>,
    owner: Option<OwnerTurn>,
) -> Result<(), String> {
    let failure = owner.as_ref().map(start_failure::Failure::owner);
    if failure.is_none() {
        return execute_inner(turn, sender, owner).map_err(String::from);
    }
    crate::services::claude::hosted_turn::take_owner_bound_failure();
    let context = turn.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute_inner(turn, sender, owner)
    }));
    let result = match result {
        Ok(result) => result,
        Err(info) => match producer_panic("owner streaming", info) {
            StreamMessage::Error { message, .. } => Err(message.into()),
            _ => unreachable!(),
        },
    };
    failure
        .expect("owner failure context")
        .finish_attempt(&context, result, None)
        .map_err(String::from)
}

pub(super) use hosted::cold_dispatch_is_current;
use hosted::drive;
mod hosted {
    use super::StreamingTurn;
    #[cfg(unix)]
    use super::herdr;
    use crate::domain::provider::ProviderKind;
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::turn_host::{
        HostedRefusal, HostedTurnPlan, TurnHost, recheck_cold_dispatch,
    };
    use std::sync::mpsc::Sender;
    pub(in crate::services::discord::router::message_handler) fn cold_dispatch_is_current(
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

    pub(super) fn drive(
        turn: StreamingTurn<'_>,
        sender: Sender<StreamMessage>,
    ) -> Result<(), String> {
        let plan = match turn.host {
            TurnHost::NonTerminal => {
                return Err(HostedRefusal::HostUnconfigured.to_string());
            }
            TurnHost::Refused(refusal) => return Err(refusal.to_string()),
            TurnHost::Hosted(plan) => plan,
        };
        hosted_turn(&turn, plan, sender)
    }

    fn hosted_turn(
        turn: &StreamingTurn<'_>,
        plan: &HostedTurnPlan,
        sender: Sender<StreamMessage>,
    ) -> Result<(), String> {
        #[cfg(unix)]
        if plan.switched_on(turn.provider) {
            return herdr::execute(turn, plan, sender);
        }
        let refusal = HostedRefusal::ExecutorNotWired;
        tracing::warn!(endpoint = %plan.endpoint.config_key, bootstrap = plan.bootstrap, "{refusal}");
        Err(refusal.to_string())
    }
}
#[cfg(unix)]
mod herdr {
    use std::path::Path;
    use std::sync::{Arc, mpsc::Sender};

    use sqlx::PgPool;
    use tokio::runtime::Handle;

    use super::StreamingTurn;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLookupKey, HostedOwner, HostedRecord, HostedState,
    };
    use crate::domain::host_observation::EffortResume;
    use crate::domain::provider::ProviderKind;
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::claude::hosted_turn::{
        AttachRequest, Confirmed, HostedTurn, HostedTurnPorts,
    };
    use crate::services::claude_tui::hook_server::{HookEvent, subscribe_hook_events};
    use crate::services::codex::hosted_turn::{CodexHostedPorts, CodexHostedTurn};
    use crate::services::discord::queue_io::resume_intent;
    use crate::services::discord::recovery_engine::host_reconcile::reconcile_hosted_session_pg;
    use crate::services::discord::recovery_engine::hosted_attach::{
        HostedSourceAttach, attach_launched_codex_hosted_source, attach_launched_hosted_source,
    };
    use crate::services::discord::session_transition::UnplacedLease;
    use crate::services::discord::{model_catalog, official_range};
    use crate::services::hosted_launch::OwnerPort;
    use crate::services::session_host::{
        HostedEndpointId, HostedExecutionReader, HostedPaneEvidence, HostedPaneReading,
        hosted_turn_launch,
    };
    use crate::services::tui_prompt_dedupe::binding_events::SourceId;
    use crate::services::turn_host::HostedTurnPlan;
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
        HostedTurn::with_claimed_child_original(channel, original, run)
    }

    pub(super) fn execute(
        turn: &StreamingTurn<'_>,
        plan: &HostedTurnPlan,
        sender: Sender<StreamMessage>,
    ) -> Result<(), String> {
        let pool = turn.pool.ok_or("hosted turn: no database")?;
        let ports = BootPorts {
            pool,
            channel_id: turn.channel_id,
            shared: turn.shared,
        };
        let on_screen = plan.row.as_ref().is_some_and(|row| {
            matches!(&row.record, HostedRecord::Known(record)
                if record.state != HostedState::Retired && !record.is_recorded())
        });
        if !on_screen {
            let at = (turn.provider, turn.channel_id);
            Handle::current()
                .block_on(official_range::leave(pool, at, Path::new(turn.working_dir)))
                .map_err(|error| format!("NotSent({error:?})"))?;
        }
        if *turn.provider == ProviderKind::Codex {
            let codex = CodexHostedTurn {
                session_id: turn.session_id.filter(|_| !turn.force_fresh),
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
            let thread = (turn.channel_id, key.as_deref());
            let row = plan.row.as_ref();
            let child = plan.endpoint.codex_child(&codex.owner, thread, row)?;
            return hosted_turn_launch::codex(codex, plan.host, child, &ports, sender);
        }
        let hosted = claude_turn(turn, plan, pool, owner(turn.provider, turn.channel_id)?);
        execute_claude(hosted, plan, &ports, sender)
    }

    pub(super) fn execute_claude(
        hosted: HostedTurn<'_>,
        plan: &HostedTurnPlan,
        ports: &dyn HostedTurnPorts,
        sender: Sender<StreamMessage>,
    ) -> Result<(), String> {
        let key = crate::services::platform::active_provider_context(&hosted.owner.provider)
            .and_then(|context| context.session_key);
        let child = hosted.plan_child(plan.row.as_ref(), key.as_deref())?;
        hosted_turn_launch::claude(hosted, plan.host, child, ports, sender)
    }

    pub(super) fn claude_turn<'a>(
        turn: &StreamingTurn<'a>,
        plan: &'a HostedTurnPlan,
        pool: &'a PgPool,
        row_owner: HostedOwner,
    ) -> HostedTurn<'a> {
        HostedTurn {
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

    fn owner(provider: &ProviderKind, channel_id: u64) -> Result<HostedOwner, String> {
        let context = crate::services::platform::active_provider_context(provider.as_str());
        let key = context.and_then(|context| context.session_key);
        let identity = key
            .as_deref()
            .and_then(crate::services::discord::session_identity::SessionIdentity::parse);
        let Some((token_hash, logical_key)) =
            identity.and_then(|identity| Some((identity.token_hash?, identity.tmux_name)))
        else {
            return Err(format!("hosted turn: no namespaced session key ({key:?})"));
        };
        let node = crate::config::session_hosts::local_node();
        let root = crate::config::runtime_root().map(|root| root.display().to_string());
        Ok(HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: token_hash,
            channel_id: channel_id.to_string(),
            logical_key,
            owner_node: node.ok_or("hosted turn: no cluster.instance_id")?,
            runtime_root: root.ok_or("hosted turn: no runtime root")?,
        })
    }

    pub(super) struct BootPorts<'a> {
        pub(super) pool: &'a PgPool,
        pub(super) channel_id: u64,
        pub(super) shared: Option<&'a Arc<crate::services::discord::SharedData>>,
    }

    impl CodexHostedPorts for BootPorts<'_> {
        fn attach(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            source: &SourceId,
            confirmed: Confirmed<'_>,
        ) -> Result<bool, String> {
            let reader = GateReader::of(record, confirmed)?;
            let attached = Handle::current().block_on(attach_launched_codex_hosted_source(
                self.pool,
                owner,
                self.channel_id,
                &record.execution_nonce,
                source,
                &reader,
            ));
            match attached {
                HostedSourceAttach::Published { bound, .. } => Ok(bound),
                other => Err(format!("hosted turn: codex source not attached: {other:?}")),
            }
        }

        fn confirm_bound(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            confirmed: Confirmed<'_>,
        ) -> Result<(), String> {
            self.confirmed(owner, record, confirmed)
        }

        fn save_settings_resume(
            &self,
            record: &HostedExecution,
            native: String,
        ) -> Result<String, String> {
            let shared = self.shared.ok_or("no Codex restart owner")?;
            let channel = crate::domain::ids::ChannelId::new(self.channel_id);
            Handle::current().block_on(resume_intent::record_hosted(
                shared, channel, record, native, None,
            ))
        }

        fn cancel_settings_resume(&self, operation: String) -> Result<(), String> {
            let shared = self.shared.ok_or("no Codex restart owner")?;
            let channel = crate::domain::ids::ChannelId::new(self.channel_id);
            Handle::current()
                .block_on(resume_intent::cancel(shared, channel, operation))
                .map(drop)
        }

        fn effort_resume(&self) -> Result<Option<EffortResume>, String> {
            let Some(shared) = self.shared else {
                return Ok(None);
            };
            let channel = crate::domain::ids::ChannelId::new(self.channel_id);
            Handle::current().block_on(resume_intent::hosted_resume(shared, channel))
        }

        fn unplaced_lease(&self, _: &HostedOwner) -> Result<UnplacedLease, String> {
            self.lease()
        }

        fn owner_port(&self) -> OwnerPort {
            crate::services::discord::SESSION_OWNER_PORT
        }
    }

    impl HostedTurnPorts for BootPorts<'_> {
        fn child(
            &self,
            turn: &crate::services::claude::hosted_turn::HostedTurn<'_>,
            nonce: &str,
        ) -> Result<Option<Arc<dyn crate::services::claude::hosted_turn::ChildExecution>>, String>
        {
            crate::services::claude::hosted_turn::child::of(turn, nonce)
        }

        fn hook_events(&self) -> tokio::sync::broadcast::Receiver<HookEvent> {
            subscribe_hook_events()
        }

        fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
            let reader = GateReader::of(request.record, request.confirmed)?;
            let attached = Handle::current().block_on(attach_launched_hosted_source(
                self.pool,
                request.owner,
                self.channel_id,
                &request.record.execution_nonce,
                request.session_id,
                request.transcript,
                &reader,
            ));
            match attached {
                HostedSourceAttach::Published { bound, .. } => Ok(bound),
                other => Err(format!("hosted turn: source not attached: {other:?}")),
            }
        }

        fn confirm_bound(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            confirmed: Confirmed<'_>,
        ) -> Result<(), String> {
            self.confirmed(owner, record, confirmed)
        }

        fn owner_port(&self) -> OwnerPort {
            crate::services::discord::SESSION_OWNER_PORT
        }

        fn observe_model(&self, selector: &str, answer: &serde_json::Value) {
            if let Some(shared) = self.shared {
                model_catalog::record_current_claude_model_answer(
                    &shared.overrides.model_overrides,
                    crate::services::discord::ChannelId::new(self.channel_id),
                    selector,
                    answer,
                );
            }
        }
    }

    impl BootPorts<'_> {
        fn lease(&self) -> Result<UnplacedLease, String> {
            let shared = self.shared.ok_or("no channel lease")?;
            let channel = crate::services::discord::ChannelId::new(self.channel_id);
            Handle::current()
                .block_on(UnplacedLease::acquire(shared.as_ref(), channel))
                .map_err(|_| "transition_busy".to_string())
        }

        fn confirmed(
            &self,
            owner: &HostedOwner,
            record: &HostedExecution,
            confirmed: Confirmed<'_>,
        ) -> Result<(), String> {
            let reader = GateReader::of(record, confirmed)?;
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
                "hosted turn: bound execution not confirmed: {verdict:?}"
            ))
        }
    }

    struct GateReader<'a> {
        endpoint: HostedEndpointId,
        pane: &'a str,
        evidence: HostedPaneEvidence,
        confirmed: Confirmed<'a>,
    }

    impl<'a> GateReader<'a> {
        fn of(record: &'a HostedExecution, confirmed: Confirmed<'a>) -> Result<Self, String> {
            let (Some(location), Some(expected)) = (&record.location, &record.expected) else {
                return Err("hosted turn: the execution has no launch evidence".into());
            };
            let evidence = HostedPaneEvidence {
                binding_nonce: Some(expected.binding_nonce.clone()),
                root: Some(expected.root.clone()),
                provider_process: Some(expected.provider_process.clone()),
                agent_session_id: None,
            };
            Ok(Self {
                endpoint: HostedEndpointId::of(location),
                pane: &location.pane_id,
                evidence,
                confirmed,
            })
        }
    }

    impl HostedExecutionReader for GateReader<'_> {
        fn endpoint(&self) -> Option<&HostedEndpointId> {
            Some(&self.endpoint)
        }

        fn read_pane(&self, pane_id: &str) -> HostedPaneReading {
            if pane_id == self.pane && (self.confirmed)() {
                return HostedPaneReading::Present(self.evidence.clone());
            }
            HostedPaneReading::Unreadable("the pane gate did not confirm the execution".into())
        }
    }
}
