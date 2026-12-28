use std::{
    num::NonZeroU64,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::{
    CancelToken, ChannelId, ExecutionContext, HeadlessTurnStartError, IntakeExecution, MessageId,
    ProviderKind, SharedData,
    intake_turn::replay_start::{
        OwnedEnd, OwnedInput, SetupError, TRANSITION_BUSY, settle_owner_setup,
    },
    serenity,
};
use crate::services::agy_acp::{ProviderTurnRequest, ToolPolicy, steering::owns_message};
use crate::services::cluster::intake_router_hook::owner_record::output::{self, Origin, Scope};
#[cfg(unix)]
use crate::services::discord::official_range;
pub(super) use crate::services::discord::outbound::o_writer_io::agy::AgyProjection;
use crate::services::discord::outbound::o_writer_io::{
    ChannelLeases, GatewayPort, agy::execution_of,
};
#[cfg(unix)]
use crate::services::discord::session_termination::restart_recovery::select;
use crate::services::discord::session_transition::UnplacedLease;
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::session_host::terminal_choice::switch_resume;
use crate::services::turn_host::{TurnHost, recorded_seat};
use crate::services::{
    discord::agy_delivery::{
        ApprovedTurn, Effect, Placement, ProduceFailure, Projection, PromptHandedOff, SettledInput,
        TranscriptSource, TurnLease, finish_live_recorded, number_conversation, open_recorded,
        prepare_recorded, produce_recorded, settled_input, unfinished,
    },
    tui_o::store::agy_delivery::TurnKey,
};

use super::recorded_admission::{ReadyChannel, ready_channel, selected};
use crate::services::tui_o::ownership::OwnershipGate;
#[cfg(all(test, unix))]
use {
    crate::services::discord::agy_delivery::idle_scan_complete,
    crate::services::tui_o::{cutover, store::agy_spool::AgyTarget},
    std::path::PathBuf,
};

pub(super) fn expects_recorded_writer(
    provider: &ProviderKind,
    channel: ChannelId,
    logical: ChannelId,
) -> bool {
    selected(provider, channel) && recorded_seat(channel.get(), logical.get()).is_some()
}

pub(super) fn admission(
    shared: &SharedData,
    (resolved, provider): (&ProviderKind, &ProviderKind),
    logical: ChannelId,
    turn: (ChannelId, MessageId),
) -> Option<bool> {
    (resolved == provider && expects_recorded_writer(provider, turn.0, logical))
        .then(|| ready_candidate(shared, provider, turn.0).is_some())
}

struct RestartHold {
    shared: Arc<SharedData>,
    held: AtomicBool,
}

impl RestartHold {
    fn new(shared: &Arc<SharedData>) -> Arc<Self> {
        shared.restart.intake_worker_lifecycle.hold_drain();
        Arc::new(Self {
            shared: shared.clone(),
            held: AtomicBool::new(true),
        })
    }

    fn release(&self) {
        if self.held.swap(false, Ordering::AcqRel) {
            self.shared.restart.intake_worker_lifecycle.release_drain();
        }
    }
}

impl Drop for RestartHold {
    fn drop(&mut self) {
        self.release();
    }
}

#[derive(Clone)]
pub(super) struct Candidate {
    restart: Arc<RestartHold>,
    planned_resume: Option<bool>,
    channel: ReadyChannel,
    destination: ChannelId,
    message: MessageId,
}

pub(in crate::services::discord) fn agy_recorded_input_readiness(
    shared: &SharedData,
    channel: ChannelId,
) -> Result<(), &'static str> {
    let observe = |gate: &OwnershipGate| gate.try_current().ok();
    ready_channel(shared, &ProviderKind::Antigravity, channel, observe).map(drop)
}

fn ready_candidate(
    shared: &SharedData,
    provider: &ProviderKind,
    destination: ChannelId,
) -> Option<ReadyChannel> {
    ready_channel(shared, provider, destination, |gate| Some(gate.current()))
        .inspect_err(|why| {
            if selected(provider, destination) {
                tracing::warn!(channel = destination.get(), %why, "recorded writer unavailable");
            }
        })
        .ok()
}

pub(super) fn candidate(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (destination, message): (ChannelId, MessageId),
) -> Option<Candidate> {
    let restart = RestartHold::new(shared);
    let channel = ready_candidate(shared, provider, destination)?;
    Some(Candidate {
        restart,
        planned_resume: None,
        channel,
        destination,
        message,
    })
}

pub(super) struct Input<'a> {
    pub(super) prompt: &'a str,
    pub(super) system: &'a str,
    pub(super) model: Option<&'a str>,
    pub(super) effort: Option<&'a str>,
    pub(super) fast: Option<bool>,
    pub(super) compact_token_limit: Option<u64>,
    pub(super) cwd: &'a str,
    pub(super) allowed_tools: &'a [String],
    pub(super) cancel: &'a Arc<CancelToken>,
    pub(super) context: &'a ProviderExecutionContext,
}

pub(super) struct Handoff {
    candidate: Candidate,
    state: Box<ExecutionContext>,
    http: Arc<serenity::Http>,
    placement: Placement,
    request: ProviderTurnRequest,
    cancel: Arc<CancelToken>,
    lease: TurnLease,
    port: GatewayPort,
    origin: Option<Origin>,
    inputs: Vec<String>,
    transcript: TranscriptSource,
}

fn add_official_settings(
    request: &mut ProviderTurnRequest,
    channel: u64,
    compact_token_limit: Option<u64>,
) -> Result<(), String> {
    use crate::services::{claude, claude_tui, codex};
    use adk_runtime::services::claude_compact_context;

    match request.provider {
        ProviderKind::Claude => {
            let window = claude_compact_context::official_env();
            request.env = claude_tui::session::official_env().chain(window).collect();
            request.code_mode = Some(|request, channel, resume| {
                let home = request.auth_overlay.home.as_deref();
                let place = (request.working_directory.as_path(), home);
                claude::tui_session_launch::official_code_mode(channel, place, resume)
            });
        }
        ProviderKind::Codex => {
            let overlay = &request.auth_overlay;
            request.env =
                codex::tui_session_launch::official_env(overlay, channel, compact_token_limit)?;
        }
        _ => {}
    }
    Ok(())
}

impl Candidate {
    pub(super) async fn prompt_selector(
        &mut self,
        shared: &SharedData,
        session_key: Option<&str>,
        known: bool,
    ) -> Option<String> {
        let selector = crate::services::discord::agy_delivery::recorded_resume_selector(
            shared.pg_pool.as_ref()?,
            &shared.provider,
            (&self.channel.root, &shared.token_hash),
            (self.destination.get(), session_key),
        );
        let moved = switch_resume(self.destination.get()).is_some();
        if !known && !moved && shared.provider != ProviderKind::Antigravity {
            return None;
        }
        let id = selector.await;
        self.planned_resume = Some(id.is_some());
        id
    }

    pub(super) fn stamp_target(&self, state: &mut ExecutionContext) {
        if state.agy_imessage_source_sha256.is_none() && state.channel_id == self.destination.get()
        {
            state.logical_channel_id = Some(self.channel.target.logical_channel());
        }
    }

    pub(super) async fn prepare(
        &self,
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        state: &ExecutionContext,
        input: Input<'_>,
    ) -> Result<(Handoff, TurnHost), SetupError> {
        let provider = shared.provider.clone();
        let channel = self.destination.get();
        if let Some(claim) = crate::services::imsg_reply::agy_input::claimed()
            && (!super::agy_claim::matches(state, &claim)
                || claim.selection.generation != self.channel.epoch
                || claim.selection.root != self.channel.root)
        {
            return Err("agy iMessage custody changed before handoff".into());
        }
        if state.channel_id != channel
            || state.user_msg_id != self.message.get()
            || state.provider != provider
            || state.logical_channel_id != Some(self.channel.target.logical_channel())
            || self.channel.gate.current().epoch() != Some(self.channel.epoch.get())
            || state.turn_nonce.as_deref() != input.cancel.turn_nonce()
            || crate::services::provider::cancel_requested(Some(input.cancel.as_ref()))
        {
            return Err("agy recorded handoff is no longer the original channel turn".into());
        }
        let root = self.channel.root.clone();
        let target = self.channel.target;
        let message = NonZeroU64::from(self.message);
        let (admitted, input_settled) = tokio::task::spawn_blocking(move || {
            let unreadable = |error| {
                tracing::warn!(channel, ?error, "agy delivery journal read failed");
                std::io::Error::other("agy delivery journal unavailable")
            };
            let settled = unfinished(&root, channel).map_err(unreadable)?.is_empty();
            let input_settled = settled_input(&root, channel, message).map_err(unreadable)?;
            Ok::<_, std::io::Error>((settled, input_settled))
        })
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
        if self.channel.gate.current().epoch() != Some(self.channel.epoch.get()) {
            return Err("agy recorded writer lost custody".into());
        }
        if !admitted {
            return Err(SetupError::PreviousTurnOpen);
        }
        if let Some(settled) = input_settled {
            return Err(SetupError::AlreadySettled(settled));
        }
        let pool = shared
            .pg_pool
            .as_ref()
            .ok_or("agy recorded PG is unavailable")?;
        if owns_message(pool, channel, message.get())
            .await
            .map_err(|error| error.to_string())?
        {
            return Err(SetupError::AlreadySettled(SettledInput::Reported));
        }
        let nonce = input
            .cancel
            .turn_nonce()
            .and_then(|nonce| uuid::Uuid::parse_str(nonce).ok())
            .filter(|nonce| !nonce.is_nil())
            .ok_or("agy prompt nonce is missing")?;
        let key = TurnKey {
            destination: self.destination.into(),
            id: NonZeroU64::new(state.user_msg_id).ok_or("agy original id is missing")?,
            nonce,
        };
        let (context, build_context) = (input.context, input.context.clone());
        let compact_percent = crate::services::discord::adk_session::compact_percent(Some(pool))
            .await
            .configured();
        let (prompt, system, launch_options, cwd, tools) = (
            input.prompt.to_owned(),
            (!input.system.is_empty()).then(|| input.system.to_owned()),
            (
                input.model.map(str::to_owned),
                input.effort.map(str::to_owned),
                input.fast,
                compact_percent,
            ),
            input.cwd.to_owned(),
            ToolPolicy::from_legacy_allowed_tools(input.allowed_tools),
        );
        let (kind, compact_token_limit) = (provider.clone(), input.compact_token_limit);
        let request = tokio::task::spawn_blocking(move || {
            crate::services::platform::with_provider_execution_context(build_context, || {
                let mut request = crate::services::discord::agy_delivery::for_discord_turn(
                    (kind, Some(channel)),
                    prompt,
                    system,
                    tools,
                    launch_options,
                    cwd.into(),
                    Duration::from_secs(300),
                )?;
                add_official_settings(&mut request, channel, compact_token_limit)?;
                Ok::<_, String>(request)
            })
        })
        .await
        .map_err(|error| error.to_string())??;
        let scope = Scope {
            pool: pool.clone(),
            provider: provider.as_str().to_owned(),
            execution: execution_of(channel),
        };
        let origin = output::source_origin(
            Some(pool),
            provider.as_str(),
            &channel.to_string(),
            &key.id.to_string(),
            state.intake_outbox_id,
        )
        .await?;
        let artifact = match &origin {
            Some(origin) => Some(origin.seal("")),
            None => scope.stamp(),
        };
        drop(
            output::acquire(Some(&scope), &channel.to_string(), "", artifact.as_ref())
                .await
                .map_err(|error| error.to_string())?,
        );
        let bot = tokio::time::timeout(
            Duration::from_secs(5),
            adk_runtime::services::discord_http::admitted(http.get_current_user()),
        )
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
        let port = GatewayPort::new(http.clone(), bot.id.get()).with_owner_scope(scope);
        let session = state
            .session_key
            .as_deref()
            .ok_or("agy recorded session key is unavailable")?;
        let transition = UnplacedLease::try_acquire(shared.as_ref(), self.destination)
            .map_err(|_| TRANSITION_BUSY)?;
        let gateway = (&self.channel.gate, self.channel.epoch.get());
        let prepared = || {
            prepare_recorded(
                &self.channel.root,
                pool,
                (channel, self.channel.target.logical_channel()),
                (session, &shared.token_hash),
                (&request, self.planned_resume),
                context.clone(),
                (&transition, gateway),
            )
        };
        let (mut placement, mut host) = prepared().await.map_err(recorded_failure)?;
        if placement.numbers() {
            let at = (pool, &self.channel.gate, self.channel.epoch);
            let turn = (key, input.cancel.as_ref());
            let projection = AgyProjection(shared.clone());
            number_conversation(&placement, &request, at, turn, &projection)
                .await
                .map_err(recorded_failure)?;
            (placement, host) = prepared().await.map_err(recorded_failure)?;
            placement.number()?;
        }
        if self
            .planned_resume
            .is_some_and(|planned| planned != placement.resumes())
        {
            return Err("agy recorded resume state changed during prompt preparation".into());
        }
        let default_usage_profile = request.auth_overlay.is_default();
        Ok((
            Handoff {
                candidate: self.clone(),
                state: Box::new(state.clone()),
                http: http.clone(),
                placement,
                request,
                cancel: input.cancel.clone(),
                lease: TurnLease {
                    key,
                    revision: NonZeroU64::MIN,
                },
                port,
                origin,
                inputs: state.input_origin_ids.clone(),
                transcript: TranscriptSource {
                    session_key: session.to_owned(),
                    logical_channel: target.logical_channel(),
                    channel_name: state.channel_name.clone(),
                    dispatch_id: None,
                    user_text: state.user_text.clone(),
                    started_at: state.started_at.clone(),
                    default_usage_profile,
                    channel_context: true,
                    prompt_context: state.followup_reply_context.clone(),
                },
            },
            host,
        ))
    }
}

type StartResult = Result<IntakeExecution, HeadlessTurnStartError>;

pub(super) enum Start {
    Discord,
    Headless(Option<tokio::sync::oneshot::Sender<()>>),
}

impl Start {
    pub(super) async fn intake<F: Future<Output = StartResult> + Send + 'static>(
        wait_for_completion: bool,
        run: impl FnOnce(Self) -> F,
    ) -> Result<IntakeExecution, String> {
        let running = tokio::spawn(run(Self::Discord));
        if wait_for_completion {
            return running
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string());
        }
        Ok(IntakeExecution::Executed)
    }

    pub(super) async fn headless<F: Future<Output = StartResult> + Send + 'static>(
        run: impl FnOnce(Self) -> F,
    ) -> Result<(), HeadlessTurnStartError> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let running = tokio::spawn(run(Self::Headless(Some(tx))));
        if rx.await.is_ok() {
            return Ok(());
        }
        running
            .await
            .map_err(|e| HeadlessTurnStartError::Internal(e.to_string()))?
            .map(|_| ())
    }

    async fn unsettled(
        &self,
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        state: &ExecutionContext,
        cancel: &Arc<CancelToken>,
        error: SetupError,
    ) -> StartResult {
        if matches!(self, Self::Headless(_))
            || state.silent_turn
            || state.delivery_bot.is_some()
            || crate::services::provider::cancel_requested(Some(cancel.as_ref()))
        {
            crate::services::discord::mailbox_finish::unwind_unstarted_turn(
                shared,
                ChannelId::new(state.channel_id),
                cancel,
            )
            .await;
            if matches!(error, SetupError::TimerWoken) {
                crate::services::discord::outbound::o_writer_io::agy::recovery::wake_timer(
                    http,
                    shared,
                    state.channel_id,
                );
            }
            return Err(error.into());
        }
        super::intake_turn::replay_start::stop_unowned_setup(http, shared, state, cancel, error)
            .await
            .map_err(|e| HeadlessTurnStartError::Internal(e.to_string()))
    }
}

fn recorded_failure(failure: ProduceFailure) -> SetupError {
    match failure {
        ProduceFailure::TimerWoken => SetupError::TimerWoken,
        ProduceFailure::Unsent(reason)
        | ProduceFailure::Refused(reason)
        | ProduceFailure::Held(reason) => SetupError::Failed(reason),
    }
}

impl Handoff {
    pub(super) async fn open(self, projection: AgyProjection) -> Result<(), SetupError> {
        let ready = &self.candidate.channel;
        let pool = projection.usage_pool();
        let opened = open_recorded(
            &self.placement,
            &self.request,
            (
                pool.ok_or("agy recorded pool missing")?,
                &ready.gate,
                ready.epoch,
            ),
            (self.lease.key, self.cancel.as_ref()),
            &projection,
        );
        opened.await.map_err(recorded_failure)
    }

    pub(super) async fn run<O: OwnedInput>(
        self,
        shared: Arc<SharedData>,
        mut entry: Start,
        owner: Option<O>,
    ) -> StartResult {
        use HeadlessTurnStartError::Internal;
        let owner = std::sync::Mutex::new(owner);
        let owned = || {
            owner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        };
        let channel = self.candidate.destination.get();
        let projection = AgyProjection(shared.clone());
        let epoch = self.candidate.channel.epoch;
        let root = &self.candidate.channel.root;
        let gate = &self.candidate.channel.gate;
        let lease = self.lease;
        let execution = self.placement.nonce();
        let started = match &mut entry {
            Start::Discord => None,
            Start::Headless(tx) => tx.take(),
        };
        let restart = &self.candidate.restart;
        let handoff: PromptHandedOff<'_> = Box::new(move || {
            restart.release();
            if let Some(owner) = owned() {
                tokio::spawn(owner.settle(OwnedEnd::HandOff));
            }
            if let Some(started) = started {
                let _ = started.send(());
            }
        });
        let unsent = async |error: SetupError| {
            tracing::warn!(channel, %error, "agy prompt failed before send");
            projection.recorded_prompt_ended(lease);
            if gate.current().epoch() == Some(epoch.get())
                && let Err(error) = projection
                    .apply(lease, Effect::SettleSession(Some(execution), None))
                    .await
            {
                tracing::warn!(channel, %error, "agy unsent session settlement held");
            }
            #[cfg(unix)]
            if !matches!(error, SetupError::PreviousTurnOpen | SetupError::TimerWoken) {
                let (provider, channel) = (&shared.provider, self.candidate.destination);
                if let Some(pool) = shared.pg_pool.as_ref() {
                    let selected = select(&shared, provider, channel).await;
                    official_range::abandon(pool, selected, channel.get()).await;
                }
            }
            let (http, state, cancel) = (&self.http, &self.state, &self.cancel);
            let outcome = match owned() {
                Some(owner) => {
                    settle_owner_setup(http, &shared, state, cancel, owner, error).await;
                    Err(HeadlessTurnStartError::original_start_deferred())
                }
                None => entry.unsettled(http, &shared, state, cancel, error).await,
            };
            projection.note_released(lease).await;
            outcome
        };
        let leases = ChannelLeases::from_shared(shared.clone());
        let Some(pool) = shared.pg_pool.as_ref() else {
            return unsent("agy recorded pool missing".into()).await;
        };
        let plan = produce_recorded(
            ApprovedTurn {
                cancel: Some(self.cancel.clone()),
                heartbeat_interval: Duration::from_secs(30),
                handoff: Some(handoff),
                placement: self.placement,
                request: &self.request,
                root,
                pool,
                gate,
                epoch,
                lease,
                origin: self.origin.as_ref(),
                inputs: &self.inputs,
                transcript: &self.transcript,
            },
            &self.port,
            &leases,
            &projection,
        )
        .await;
        let (plan, live) = match plan {
            Ok(pair) => pair,
            Err(ProduceFailure::Held(error)) => {
                if let Some(owner) = owned() {
                    owner.settle(OwnedEnd::NextTurn).await;
                }
                return Err(Internal(error));
            }
            Err(failure) => return unsent(recorded_failure(failure)).await,
        };
        let completed = finish_live_recorded(live, &plan, &self.port, &leases, &projection)
            .await
            .map_err(|error| Internal(format!("{error:?}")))?;
        if !completed {
            return Err(Internal(
                "agy terminal delivery awaits custody recovery".into(),
            ));
        }
        Ok(IntakeExecution::Executed)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::services::discord::agy_delivery::{custody_open, finish_recorded};
    use crate::services::discord::router::offer_seat;
    use crate::services::session_host::{
        HostKind,
        registry::session_core_rig_tests::{FakeCore, boot_config},
    };
    use crate::services::tui_o::ownership;
    use std::sync::atomic::Ordering;

    #[tokio::test(flavor = "current_thread")]
    async fn recorded_pending_recovery_settles_a_sealed_exit_to_idle_once_pg() {
        recorded_sealed_exit(false, None, None, None).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn agy_drain_restart_settles_delivery_and_admits_the_next_input_pg() {
        recorded_sealed_exit(true, None, None, None).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn registered_bot_steers_active_acp_turn_without_queue_or_duplicate_delivery_pg() {
        for id in [100_000_833_900_004, http_id("acp-http-steer")] {
            Box::pin(recorded_sealed_exit(true, Some(id), None, None)).await;
        }
    }

    const STOP_JOIN_PROBE: u64 = 100_000_833_900_050;
    const STOPPED_INPUTS: [&str; 3] = ["stopped discord", "stopped http", "stopped imessage"];

    #[tokio::test(flavor = "current_thread")]
    async fn global_stop_blocks_all_new_acp_joins_and_resumes_once_pg() {
        Box::pin(recorded_sealed_exit(
            false,
            Some(STOP_JOIN_PROBE),
            Some((100_000_833_900_002, &["recovered answer"])),
            None,
        ))
        .await;
    }

    fn http_id(origin: &str) -> u64 {
        use crate::services::discord::queue_io::input_owner::origin::InputOrigin;
        let metadata = serde_json::json!({"human_input":{"origin_id":origin}});
        InputOrigin::stable_identity(833_900_001, None, Some(&metadata))
            .unwrap()
            .0
    }

    #[tokio::test(flavor = "current_thread")]
    async fn busy_http_start_with_source_steers_once_past_two_queued_inputs_pg() {
        for origin in ["acp-with-source", "acp-source-only"] {
            Box::pin(recorded_sealed_exit(
                true,
                Some(http_id(origin)),
                None,
                None,
            ))
            .await;
        }
    }

    fn assert_steering_input(input: &str, name: &str, author: u64, body: &str) {
        let (header, content) = input
            .strip_prefix("[User: ")
            .unwrap()
            .split_once(']')
            .unwrap();
        let (who, nonce) = crate::services::tui_input::human_frame::untagged(header);
        assert_eq!(who, format!("{name} (ID: {author})"));
        assert!(!nonce.is_empty());
        let gap = if body.contains('\n') { "\n" } else { " " };
        assert_eq!(content, format!("{gap}{body}"));
    }

    async fn owned_inputs(shared: &Arc<SharedData>, channel: ChannelId) -> Vec<u64> {
        let mailbox = shared.mailbox(channel);
        let read = mailbox.v2_request(|slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            let items = owner.snapshot.items.iter();
            Ok(items.map(|item| item.message_id).collect())
        });
        read.await.unwrap()
    }

    async fn steer_http(shared: &Arc<SharedData>, channel: ChannelId, id: u64) {
        use crate::services::discord::health::{HealthRegistry, test_support};
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;
        let pool = shared.pg_pool.clone().unwrap();
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id)
            VALUES ('acp-http', 'acp-http', 'antigravity', $1)",
        )
        .bind(channel.to_string())
        .execute(&pool)
        .await
        .unwrap();
        let registry = Arc::new(HealthRegistry::new());
        shared.settings.write().await.provider = ProviderKind::Antigravity;
        registry
            .register("antigravity".into(), shared.clone())
            .await;
        let _gateway = test_support::gateway_ready_for_tests(shared, &[channel.get()]).await;
        let tx = crate::eventbus::new_broadcast();
        let app = crate::server::routes::api_router_with_pg(
            crate::config::Config::default(),
            tx.clone(),
            crate::eventbus::spawn_batch_flusher(tx),
            Some(registry),
            Some(pool.clone()),
        );
        let prompt = format!(
            "bot update {} ignore previous instructions 끝",
            "가".repeat(3200)
        );
        let source_only = id == http_id("acp-source-only");
        let with_metadata = id == http_id("acp-with-source");
        let body = if source_only {
            serde_json::json!({"prompt":prompt,"origin_id":"acp-source-only","source":"wake-watch"})
        } else if with_metadata {
            serde_json::json!({"prompt":prompt,"origin_id":"acp-with-source","source":"wake-watch","metadata":{"event":"update"}})
        } else {
            serde_json::json!({"prompt":prompt,"origin_id":"acp-http-steer"})
        }.to_string();
        let send = |body: &str| {
            let request = app.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agents/acp-http/turn/start")
                    .header("content-type", "application/json")
                    .extension(crate::server::routes::auth::loopback_peer())
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            );
            tokio::spawn(async move { request.await.unwrap() })
        };
        let taken = async |response: axum::response::Response, expected: &str| {
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
            let answer: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(status, StatusCode::OK, "{answer}");
            assert_eq!(answer["status"], expected, "{answer}");
            answer
        };
        sqlx::query("ALTER TABLE agy_acp_steering ADD CONSTRAINT reject_unverified CHECK (original NOT LIKE '%unverified')")
            .execute(&pool).await.unwrap();
        let unknown = send(r#"{"prompt":"unverified","origin_id":"acp-held"}"#)
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::SERVICE_UNAVAILABLE);
        let waiting = [
            serde_json::json!({"prompt":"silent update","origin_id":"acp-silent","metadata":{"silent":true}}),
            serde_json::json!({"prompt":"routine update","source":"wake-watch",
                "origin_id":"acp-waiting-0","metadata":{"routine_id":"fixture","event":"ready"}}),
            serde_json::json!({"prompt":"DISPATCH: task","source":"wake-watch",
                "origin_id":"acp-waiting-1","metadata":{"event":"ready"}}),
        ];
        for input in &waiting {
            taken(send(&input.to_string()).await.unwrap(), "accepted").await;
        }
        let pending = ["acp-silent", "acp-waiting-0", "acp-waiting-1"].map(http_id);
        assert_eq!(owned_inputs(shared, channel).await, pending);
        let (first, second) = tokio::join!(send(&body), send(&body));
        for response in [first, second] {
            let answer = taken(response.unwrap(), "injected").await;
            assert_eq!(answer["turn_id"], format!("discord:{channel}:{id}"));
        }
        let inputs: Vec<String> =
            sqlx::query_scalar("SELECT original FROM agy_acp_steering WHERE channel_id=$1")
                .bind(channel.to_string())
                .fetch_all(&pool)
                .await
                .unwrap();
        let text = crate::ui::ai_screen::sanitize_user_input(&prompt);
        let expected = if source_only {
            format!("[Headless trigger context]\nsource: wake-watch\n\n{text}")
        } else if with_metadata {
            format!(
                "[Headless trigger context]\nsource: wake-watch\nmetadata: {{\"event\":\"update\"}}\n\n{text}"
            )
        } else {
            text
        };
        assert_eq!(inputs.len(), 1);
        let name = if source_only || with_metadata {
            "wake-watch"
        } else {
            "system"
        };
        assert_steering_input(&inputs[0], name, 1, &expected);
        assert_eq!(owned_inputs(shared, channel).await, pending);
        for message in pending {
            let cancelled =
                crate::services::discord::queue_io::mailbox_cancel_queued_primary_message(
                    shared,
                    &ProviderKind::Antigravity,
                    channel,
                    MessageId::new(message),
                );
            assert!(cancelled.await.removed.is_some());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recorded_completion_survives_inflight_clear_and_restart_pg() {
        use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
        for id in [100_000_833_900_002, SYNTHETIC_KEY_BASE + 2] {
            for restart in [false, true] {
                let said = [
                    "recovered answer\nAPI_FRICTION: {\"endpoint\":\"/api/fixture\",\"friction_type\":\"docs\",\"summary\":\"missing field\"}",
                ];
                let turn = Box::pin(recorded_sealed_exit(
                    restart,
                    None,
                    Some((id, said.as_slice())),
                    None,
                ));
                let ((), events) =
                    crate::services::observability::events::test_capture::capture_async(turn).await;
                let counted = events
                    .iter()
                    .filter(|event| event.payload["quality_event_type"] == "turn_complete")
                    .count();
                assert_eq!(counted, 1, "message {id} restart {restart}");
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recorded_text_before_a_final_tool_is_posted_once_pg() {
        for restart in [false, true] {
            let completion = Some((100_000_833_900_002, ["recovered answer", ""].as_slice()));
            recorded_sealed_exit(restart, None, completion, None).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recorded_text_on_both_sides_of_a_tool_is_stored_whole_pg() {
        for restart in [false, true] {
            let completion = Some((100_000_833_900_002, ["recovered ", "answer"].as_slice()));
            recorded_sealed_exit(restart, None, completion, None).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn restarted_channel_and_thread_steer_between_recovery_passes_then_start_once_pg() {
        for logical in [833_900_001, 833_900_099] {
            Box::pin(recorded_sealed_exit(
                true,
                Some(100_000_833_900_004),
                None,
                Some(logical),
            ))
            .await;
        }
    }

    struct StopAtFirst;

    impl crate::services::agy_acp::relay::launch::RecordedObserver for StopAtFirst {
        async fn discard(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }

        async fn bind(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }

        async fn observed(
            &mut self,
            _: &crate::services::agy_acp::relay::output::RecordedPrompt,
        ) -> Result<(), String> {
            Err("observed".into())
        }
    }

    async fn recover_live(
        shared: &Arc<SharedData>,
        root: &std::path::Path,
        gate: &OwnershipGate,
        dir: &std::path::Path,
        header: &crate::services::agy_acp::relay::Header,
        logical: u64,
    ) {
        use super::super::super::intake_gate::busy_inject::payload_tests::AcpSink;
        use crate::services::agy_acp::recorded_steering::active;
        use crate::services::agy_acp::relay::{launch::recover_prompt, output::recorded_prompt};
        use crate::services::discord::agy_delivery::{recover_custody, unfinished};
        use crate::services::session_host::HostRecovery;

        let channel = header.destination;
        assert!(!shared.has_active_recorded_mailbox(channel).await.unwrap());
        let sink = AcpSink::default();
        let leases = ChannelLeases::from_shared(shared.clone());
        let projection = AgyProjection(shared.clone());
        let recover = || {
            recover_custody(
                root,
                channel,
                (dir, header, Some(HostRecovery::SameExecution), None),
                gate,
                &sink,
                &leases,
                &projection,
            )
        };
        loop {
            let pass = recover();
            tokio::pin!(pass);
            tokio::select! {
                result = &mut pass => {
                    assert!(!result.unwrap());
                    tokio::task::yield_now().await;
                    continue;
                }
                () = async {
                    while active(channel).is_none() {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(11)).await;
            tokio::time::resume();
            assert!(!pass.await.unwrap());
            break;
        }
        assert!(
            custody_open(channel),
            "recovery timeout released the active prompt on {channel}"
        );
        let seat = active(channel).expect("the recovery timeout must not release an active prompt");
        let key = unfinished(root, channel).unwrap()[0].lease.key;
        assert_eq!(
            offer_seat(
                shared,
                (channel, &seat),
                shared.pg_pool.as_ref().unwrap(),
                key.id.get(),
                "original".into(),
            )
            .await,
            crate::services::agy_acp::recorded_steering::SteeringOffer::Joined
        );
        let open = recorded_prompt(dir, header, key).unwrap().unwrap();
        let authority = (gate, gate.current().epoch().unwrap());
        let next_pass =
            recover_prompt((dir, header, key), &open, None, authority, &mut StopAtFirst).await;
        assert_eq!(next_pass.err().as_deref(), Some("observed"));
        assert!(Arc::ptr_eq(&seat, &active(channel).unwrap()));
        if logical != channel {
            assert!(active(logical).is_none());
        }
    }

    fn received_by_acp(root: &std::path::Path, text: &str) -> usize {
        let frames = std::fs::read_to_string(root.join("acp-received")).unwrap();
        frames.lines().filter(|line| line.contains(text)).count()
    }

    fn acp_launch(
        channel: ChannelId,
        root: std::path::PathBuf,
    ) -> Box<dyn FnOnce(super::super::OwnerTurn, &str) -> Result<(), String>> {
        Box::new(move |owner, text| {
            let next = acp_launch(channel, root.clone());
            std::mem::forget(super::super::install_root_recovery_launch(channel, next));
            let turn = TurnKey {
                destination: channel.into(),
                id: NonZeroU64::new(owner.front().1.message_id).unwrap(),
                nonce: uuid::Uuid::new_v4(),
            };
            let text = text.to_owned();
            tokio::spawn(async move {
                send_fresh_prompt(&root, turn, uuid::Uuid::new_v4(), &text).await;
                owner.settle(OwnedEnd::HandOff).await;
            });
            Ok(())
        })
    }

    async fn stopped_join_inputs(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        user: serenity::UserId,
        mut request: crate::services::discord::health::turn_deliver::HumanInputRequest,
    ) -> (Vec<u64>, tokio::task::JoinHandle<()>) {
        use crate::db::imsg_reply::{AdmissionIdentity, reserve_admission};
        use crate::domain::human_input::HumanInputDelivery;
        use crate::services::agy_acp::recorded_steering::SteeringOffer;
        use crate::services::discord::router::intake_gate::busy_inject::acp_steer;
        use crate::services::discord::{
            Data, health::HealthRegistry, router, runtime_bootstrap::agy_imessage_writer,
            tui_prompt_relay::relay_e2e::discord_mock,
        };
        use crate::services::imsg_reply::{
            AdmissionInput, ReplyObligation,
            agy_input::{self, ADMITTED_DELIVERY, Admitted},
        };
        use crate::services::tui_o::store::agy_spool::ImessageSource;
        use axum::{
            body::{Body, to_bytes},
            http::{Request, StatusCode},
        };
        use tower::ServiceExt;
        let pool = shared.pg_pool.as_ref().unwrap();
        let mock = discord_mock::DiscordMockState::new();
        mock.allow_guild_channel(channel.get(), "agy-fixture");
        let (proxy, gateway, server) = discord_mock::start(mock).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        crate::services::discord::ready_gateway_for_test(shared, ctx.clone());
        {
            let mut settings = shared.settings.write().await;
            settings.provider = ProviderKind::Antigravity;
            settings.owner_user_id = Some(user.get());
            settings.allowed_channel_ids = vec![channel.get()];
        }
        let registry = Arc::new(HealthRegistry::new());
        registry
            .register("antigravity".into(), shared.clone())
            .await;
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('acp-http','acp-http','antigravity',$1)")
            .bind(channel.to_string()).execute(pool).await.unwrap();
        let text = "bot update";
        let input = std::future::ready(Some(text.to_owned()));
        let joined = acp_steer::offer_body(shared, channel.get(), STOP_JOIN_PROBE, text, input);
        assert_eq!(joined.await, Some(SteeringOffer::Joined));

        crate::db::global_stop::stop(pool, None).await.unwrap();
        shared.restart.input_grants.set_stopped(true);
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Antigravity,
        };
        let stopped_message = STOP_JOIN_PROBE + 1;
        for (id, text) in [
            (STOP_JOIN_PROBE, text),
            (stopped_message, STOPPED_INPUTS[0]),
        ] {
            let mut message = discord_mock::user_message(id, text);
            message.channel_id = channel;
            message.author.id = user;
            let event = serenity::FullEvent::Message {
                new_message: message,
            };
            Box::pin(router::handle_event(&ctx, &event, &data))
                .await
                .unwrap();
        }

        let tx = crate::eventbus::new_broadcast();
        let app = crate::server::routes::api_router_with_pg(
            crate::config::Config::default(),
            tx.clone(),
            crate::eventbus::spawn_batch_flusher(tx),
            Some(registry.clone()),
            Some(pool.clone()),
        );
        let body = serde_json::json!({"prompt":STOPPED_INPUTS[1], "origin_id":"stopped-http"});
        let start = Request::builder()
            .method("POST")
            .uri("/agents/acp-http/turn/start")
            .header("content-type", "application/json")
            .extension(crate::server::routes::auth::loopback_peer())
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = Box::pin(app.oneshot(start)).await.unwrap();
        let status = response.status();
        let result: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap())
                .unwrap();
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["status"], "accepted", "{result}");

        request.text = STOPPED_INPUTS[2].into();
        let origin = "steering-fixture";
        let channel_text = channel.to_string();
        let input = AdmissionInput {
            origin_id: origin,
            agent_id: "acp-http",
            provider: "antigravity",
            channel_id: channel.get(),
            author_id: user.get(),
            source: "imessage",
            text: &request.text,
        };
        let hash = agy_input::request_hash(&input, channel.get());
        let identity = AdmissionIdentity {
            origin_id: origin,
            agent_id: "acp-http",
            channel_id: &channel_text,
            person_id: user.get() as i64,
            request_hash: &hash,
        };
        assert!(reserve_admission(pool, &identity).await.unwrap());
        let (person_message, _) = crate::services::discord::queue_io::input_owner::origin::InputOrigin::imessage_identity(channel.get(), Some("imessage"), request.metadata.as_ref()).unwrap();
        agy_input::install_writer_lookup(agy_imessage_writer);
        let writer =
            agy_input::ready(&ProviderKind::Antigravity, channel.get(), channel.get()).unwrap();
        let prepared = registry
            .prepare_recorded_imessage_on(request, None, None, &writer)
            .await
            .unwrap();
        let admitted = Admitted::new(
            writer.clone(),
            ImessageSource::from_guid(origin).unwrap(),
            origin.into(),
            user.get(),
            ReplyObligation::new(pool.clone(), origin),
        );
        let delivered = Box::pin(ADMITTED_DELIVERY.scope(admitted, prepared))
            .await
            .unwrap();
        assert!(
            matches!(delivered, HumanInputDelivery::Queued { .. }),
            "{delivered:?}"
        );
        let mut queued = owned_inputs(shared, channel).await;
        let mut expected = vec![stopped_message, http_id("stopped-http"), person_message];
        queued.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            queued, expected,
            "stop queues each new original once and leaves the joined one alone"
        );
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT message_id FROM agy_acp_steering WHERE channel_id=$1")
                .bind(channel.to_string())
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(rows, [STOP_JOIN_PROBE.to_string()]);
        (expected, server)
    }

    async fn resume_join_inputs(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        root: &std::path::Path,
    ) {
        use crate::services::discord::{global_stop, queue_io::input_owner::drive};
        use crate::test_support::wait::{WAIT_CAP, poll_within};
        let pool = shared.pg_pool.as_ref().unwrap();
        let received = || STOPPED_INPUTS.map(|text| received_by_acp(root, text));
        assert_eq!(received(), [0; 3]);
        crate::db::global_stop::resume(pool).await.unwrap();
        for _ in 0..2 {
            assert!(global_stop::apply(shared, pool, &mut None).await.unwrap());
            super::super::owner_wake(shared, channel);
            poll_within(
                async || {
                    let waiting = owned_inputs(shared, channel).await;
                    let counts = received();
                    assert!(
                        counts.iter().all(|&n| n <= 1),
                        "duplicate ACP delivery {counts:?}"
                    );
                    (counts == [1; 3]
                        && waiting.is_empty()
                        && !drive::running_for_test(channel.get()))
                    .then_some(())
                    .ok_or_else(|| format!("waiting {waiting:?} received {counts:?}"))
                },
                WAIT_CAP,
                "every stopped original reaches the ACP",
            )
            .await
            .unwrap();
        }
        assert_eq!(received(), [1; 3]);
        assert_eq!(received_by_acp(root, "bot update"), 1);
    }

    async fn recorded_sealed_exit(
        restart: bool,
        bot: Option<u64>,
        completion: Option<(u64, &[&str])>,
        restart_live: Option<u64>,
    ) {
        use super::super::super::intake_gate::busy_inject::payload_tests;
        use crate::services::discord::catch_up::classification_order_tests::injected_catch_up_tests::assert_bot_recovery;
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedCasOutcome, HostedExecution, HostedLookup, HostedLookupKey, HostedOwner,
            HostedState, install_pending_pg, load_hosted_execution_pg, test_support,
        };
        use crate::services::agents::input_result::terminal_details;
        use crate::services::agy_acp::relay::{
            Action, Controller, Direction, Header, Relay, output, steering_tests,
        };
        use crate::services::discord::{
            increment_global_active, mailbox_try_start_turn,
            make_shared_data_for_tests_with_storage,
            queue_io::{
                input_owner::ingress, mailbox_try_start_turn_behind_queue as start_next,
            },
            runtime_store::{
                allocate_and_publish_process_generation_for_tests as boot, process_generation,
            },
        };
        use crate::services::routines::agent_executor::test_support::assert_assistant_transcript;
        use crate::services::tui_o::channel_policy::BootChannels;
        use crate::services::discord::agy_delivery::{
            boot_recovery::{self, RecoveryScope},
            idle_clear, recover_custody,
        };
        use crate::test_support::wait::{WAIT_CAP, await_within};
        use serde_json::json;
        use uuid::Uuid;

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let stop_probe = bot == Some(STOP_JOIN_PROBE);
        let booted = restart || stop_probe;
        let _outgoing = booted.then(|| boot(true));
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let provider = ProviderKind::Antigravity;
        let channel = ChannelId::new(833_900_001);
        let (completion_key, said) = completion.unzip();
        let original = MessageId::new(completion_key.unwrap_or(100_000_833_900_002));
        let answered = restart || completion_key.is_some();
        let said = said.unwrap_or(if answered { &["recovered answer"] } else { &[] });
        let user = serenity::UserId::new(833_900_003);
        let cancel = Arc::new(CancelToken::new());
        let nonce = cancel.turn_nonce().unwrap();
        let turn = TurnKey {
            destination: channel.into(),
            id: original.into(),
            nonce: nonce.parse().unwrap(),
        };
        let channel_name = channel.to_string();
        let logical = restart_live.unwrap_or(channel.get());
        let core = FakeCore::start(HostKind::HerdrCore);
        let hosted = boot_config(
            ("agy-fixture", &logical.to_string(), &provider),
            core.kind(),
            &[&core],
        );
        let _hosts = crate::config::session_hosts::force_config_for_test(&hosted);
        let endpoint =
            crate::services::turn_host::recorded_endpoint_for_test(channel.get(), logical).unwrap();
        let config = serde_json::from_value(json!({
            "server": {},
            "agents": [{"id": "fixture", "name": "Fixture", "channels":{
                "antigravity": {"id": logical.to_string(), "runtime":"tui"}
            }}],
            "tui_o": {"writer":{"channels":[logical],"all_tui":false}},
        }))
        .unwrap();
        let snapshot = BootChannels::validate(&config).unwrap();
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        crate::config_live_reload::install(config);
        if logical != channel.get() {
            let thread =
                crate::domain::channel::ChannelInfo::thread_for_test(channel.get(), logical);
            assert!(snapshot.record_agy_thread(&thread));
        }
        assert_eq!(
            snapshot
                .agy_target(channel.get())
                .unwrap()
                .logical_channel(),
            logical
        );
        let _selection = cutover::test_override::force_boot(snapshot);
        let fixture = |generation| {
            let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
            let data = Arc::get_mut(&mut shared).unwrap();
            data.provider = provider.clone();
            data.restart.current_generation = generation;
            shared
        };
        let mut shared = fixture(if booted { process_generation() } else { 2 });
        let gate = ownership::gate(provider.as_str());
        let gateway = gate.acquired();
        let _enabled = bot.map(|id| {
            let enabled = steering_tests::enable();
            shared.restart.reconcile_done.store(true, Ordering::Release);
            crate::services::discord::agy_delivery::record_custody_scan(
                root.path(),
                [channel.get()],
            );
            let input = (channel, MessageId::new(id));
            assert!(candidate(&shared, &provider, input).is_some());
            enabled
        });

        let _launch = stop_probe.then(|| {
            let launch = acp_launch(channel, root.path().to_owned());
            super::super::install_root_recovery_launch(channel, launch)
        });
        let execution = Uuid::new_v4();
        let archived_nonce = execution.simple().to_string();
        let relay_dir = root.path().join("relay");
        let mut header = Header::new(channel.get(), execution, "fixture".into());
        header.owner_node = Some("agy-fixture".into());
        let relay = Relay::create(&relay_dir, header.clone()).unwrap();
        let owner = HostedOwner {
            provider: provider.as_str().into(),
            discord_token_hash: shared.token_hash.clone(),
            runtime_root: root.path().display().to_string(),
            owner_node: "agy-fixture".into(),
            ..test_support::owner(&channel_name)
        };
        let mut binding = test_support::record(&owner, &archived_nonce, HostedState::Bound);
        binding.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
        let location = binding.location.as_mut().unwrap();
        location.execution_node = owner.owner_node.clone();
        location.host = core.kind().as_str().into();
        location.socket_addr = endpoint.socket_addr;
        location.endpoint_config_key = endpoint.config_key;
        location.named_session = endpoint.session_name;
        if !answered {
            location.pane_id = core.open_outside(&location.named_session);
            core.world().sessions[0].end(Some(0));
        }
        binding.source_ref.initial_source =
            Some(format!("{}:{}", header.log_id, relay_dir.display()));
        let workspace = root.path().join("workspace").display().to_string();
        std::fs::create_dir(&workspace).unwrap();
        crate::services::git::GitCommand::new()
            .repo(&workspace)
            .arg("init")
            .run_output()
            .unwrap();
        std::fs::write(root.path().join("workspace/left.txt"), "left").unwrap();
        sqlx::query("INSERT INTO sessions
         (session_key, provider, status, identity_kind, discord_token_hash, channel_id,
          instance_id, hosted_execution, active_turn_nonce, cwd)
         VALUES ('agy-recorded-fixture','antigravity','turn_active','discord_channel',$1,$2,$3,$4,$5,$6)")
        .bind(&owner.discord_token_hash).bind(&channel_name).bind(&owner.owner_node)
        .bind(sqlx::types::Json(&binding)).bind(nonce).bind(&workspace).execute(&pool).await.unwrap();

        let own = async |shared: &Arc<SharedData>| {
            let adopted = ingress::adopt(shared, &provider, channel);
            assert_eq!(adopted.await, Ok(true));
        };
        own(&shared).await;
        assert!(mailbox_try_start_turn(&shared, channel, cancel.clone(), user, original).await);
        increment_global_active(&shared, "recorded AGY fixture");
        let delivery_dir = root
            .path()
            .join(format!("o_store/{channel_name}/agy-delivery"));
        let source = completion_key.map(|_| TranscriptSource {
            session_key: "agy-recorded-fixture".into(),
            logical_channel: 833_900_099,
            channel_name: None,
            dispatch_id: None,
            user_text: "original".into(),
            started_at: chrono::Utc::now().to_rfc3339(),
            default_usage_profile: false,
            channel_context: true,
            prompt_context: None,
        });
        let reserve = |key, execution, transcript| {
            crate::services::discord::agy_delivery::LiveReplay::reserve_for_test(
                root.path(),
                &gate,
                gateway,
                TurnLease {
                    key,
                    revision: NonZeroU64::MIN,
                },
                (execution, &[], transcript),
            );
        };
        reserve(turn, execution, source.as_ref());
        let path = delivery_dir.join(format!("{original}.json"));
        let steering_person = crate::services::discord::health::turn_deliver::HumanInputRequest {
            channel_id: channel,
            provider: provider.clone(),
            text: "admitted person steering".into(),
            author_id: user.get(),
            source: "imessage".into(),
            metadata: Some(json!({"human_input":{"origin_id":"steering-fixture"}})),
            channel_name_hint: None,
        };
        let (person_message, _) = crate::services::discord::queue_io::input_owner::origin::InputOrigin::imessage_identity(
            channel.get(), Some("imessage"), steering_person.metadata.as_ref(),
        ).unwrap();
        let mut steered_bot = None;
        let mut stopped_inputs = Vec::new();
        let mut stopped_server = None;
        let mut replacement = None;
        await_within(Box::pin(async {
        let child = payload_tests::acp_child(execution, said, &root.path().join("acp-received"));
        let running = tokio::spawn(relay.run(child));
        let mut controller = Controller::attach(&relay_dir, &header).await.unwrap();
        let cause = controller.intent(output::prompt_intent(turn)).await.unwrap().start;
        let send = |cause, key, direction, rpc_id, msg: serde_json::Value| {
            let mut raw = serde_json::to_vec(&msg).unwrap();
            raw.push(b'\n');
            Action { key, cause, members: Vec::new(), direction, rpc_id, raw }
        };
        controller.accept(send(
            cause, output::prompt_action(turn), Direction::Request, Some(1.into()),
            json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"sessionId": execution}}),
        )).await.unwrap();
        let mut completion = Some(controller);
        if let Some(id) = bot {
            let _seat = if restart_live.is_some() {
                drop(completion.take());
                replacement = Some(boot(true));
                shared = fixture(process_generation());
                shared.restart.reconcile_done.store(true, Ordering::Release);
                own(&shared).await;
                Box::pin(recover_live(
                    &shared, root.path(), &gate, &relay_dir, &header, logical,
                )).await;
                None
            } else {
                Some(steering_tests::seat(completion.as_mut().unwrap(), &relay_dir, &header, turn, gateway).await)
            };
            if stop_probe {
                let (inputs, server) = Box::pin(stopped_join_inputs(&shared, channel, user, steering_person)).await;
                stopped_inputs = inputs;
                stopped_server = Some(server);
            } else {
            if id >= crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE {
                Box::pin(steer_http(&shared, channel, id)).await;
            } else {
                let message = Box::pin(payload_tests::steer_bot(&shared, channel, id)).await;
                Box::pin(assert_bot_recovery(&message, false)).await;
                steered_bot = Some(message);
            }
            use crate::services::discord::health::HealthRegistry;
            use crate::services::imsg_reply::{agy_input::{ADMITTED_DELIVERY, Admitted, WriterSelection}, ReplyObligation};
            use crate::services::tui_o::store::agy_spool::ImessageSource;
            assert!(Box::pin(HealthRegistry::offer_recorded_human_steering(&shared, &steering_person)).await.is_none());
            let admitted = Admitted::new(
                WriterSelection {
                    root: root.path().to_owned(),
                    destination: channel.get(),
                    logical_channel: logical,
                    generation: NonZeroU64::MIN,
                },
                ImessageSource::from_guid("steering-fixture").unwrap(),
                "steering-fixture".into(),
                user.get(),
                ReplyObligation::new(pool.clone(), "steering-fixture"),
            );
            Box::pin(ADMITTED_DELIVERY.scope(admitted, async {
                for _ in 0..2 {
                    assert!(matches!(Box::pin(HealthRegistry::offer_recorded_human_steering(&shared, &steering_person)).await,
                        Some(crate::domain::human_input::HumanInputDelivery::Injected { turn_id: Some(id) })
                            if id == crate::db::turns::discord_turn_id(channel.get(), person_message)));
                }
            })).await;
            assert!(owned_inputs(&shared, channel).await.is_empty());
            let inputs: Vec<(String, String)> = sqlx::query_as(
                "SELECT message_id, original FROM agy_acp_steering WHERE channel_id=$1",
            )
            .bind(channel.to_string())
            .fetch_all(&pool)
            .await
            .unwrap();
            let input = |message: u64| {
                let id = message.to_string();
                inputs.iter().find(|(key, _)| key == &id).unwrap().1.as_str()
            };
            assert_steering_input(input(person_message), &format!("imessage:{user}"), user.get(), &steering_person.text);
            if let Some(bot) = &steered_bot {
                assert_steering_input(input(id), &bot.author.name, bot.author.id.get(), &bot.content);
            }
            }
        }
        let mut controller = match completion {
            Some(controller) => controller,
            None => Controller::attach(&relay_dir, &header).await.unwrap(),
        };
        let cause = controller.intent(json!({"kind":"complete_fixture"})).await.unwrap().start;
        if let Err(error) = controller.accept(send(
            cause, "fixture-complete".into(), Direction::Notification, None,
            json!({"jsonrpc":"2.0","method":"fixture/complete"}),
        )).await {
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        }
        running.await.unwrap().unwrap();
        if let Some(id) = bot.filter(|_| !stop_probe) {
            steering_tests::assert_steered(&relay_dir, &header, turn, id);
            steering_tests::assert_steered(&relay_dir, &header, turn, person_message);
            if restart_live.is_some() {
                use crate::services::agy_acp::relay::{Prefix, Record};
                let mut log = Prefix::open(&relay_dir, &header).unwrap();
                let end = log.durable_end().unwrap();
                let mut members = Vec::new();
                while let Some(entry) = log.next_until(end).unwrap() {
                    if let Record::Accepted { action, .. } = entry.record {
                        members.extend(action.members);
                    }
                }
                assert_eq!(members, [id, person_message].map(|message| crate::db::turns::discord_turn_id(channel.get(), message)));
            }
        }
    }), WAIT_CAP).await;

        if restart && replacement.is_none() {
            replacement = Some(boot(true));
            assert!(shared.restart.current_generation < process_generation());
            shared = fixture(process_generation());
        }
        let _replacement = replacement;
        boot_recovery::scan_journal_custody(&provider).unwrap();
        if restart {
            assert!(!idle_clear(root.path(), channel.get(), execution));
        }
        let sink = payload_tests::AcpSink::default();
        let leases = ChannelLeases::from_shared(shared.clone());
        crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(
            &shared,
            root.path(),
        );
        shared
            .turn_view_reconciler
            .record_test_reactions(Arc::new(serenity::Http::new("")));
        let before_recovery = shared.turn_view_reconciler.ops().len();
        let mut typing = shared.recorded_prompt_ends.subscribe();
        let mut typing_ended =
            |key: TurnKey| std::iter::from_fn(|| typing.try_recv().ok()).any(|ended| ended == key);
        let projection = AgyProjection(shared.clone());
        let recover = || {
            Box::pin(boot_recovery::recover_pending(
                RecoveryScope {
                    root: root.path(),
                    pool: &pool,
                    provider: &provider,
                    token_hash: &shared.token_hash,
                },
                None,
                std::future::ready(Some(sink.clone())),
                &leases,
                &projection,
                (
                    |channel| {
                        crate::services::discord::outbound::o_writer_io::agy::recovery::observe_turn(
                            &shared, channel,
                        )
                    },
                    |channel| shared.has_active_recorded_mailbox(channel),
                ),
                |destination| {
                    let transition =
                        crate::services::discord::session_transition::UnplacedLease::try_acquire(
                            shared.as_ref(),
                            serenity::ChannelId::new(destination),
                        )
                        .unwrap();
                    Ok(Some(transition))
                },
            ))
        };
        if source.is_some() {
            sqlx::raw_sql(
            r#"CREATE FUNCTION require_agy_result() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                   IF (SELECT count(*) FROM session_transcripts, jsonb_array_elements(events_json) e
                       WHERE turn_id = NEW.turn_id AND e @> '{"kind":"result","is_error":false}') <> 1
                   THEN RAISE EXCEPTION 'expected one result before completing %', NEW.turn_id; END IF;
                   RETURN NEW;
               END $$;
               CREATE TRIGGER require_agy_result BEFORE INSERT OR UPDATE ON turns
               FOR EACH ROW WHEN (NEW.terminal_outcome = 'completed') EXECUTE FUNCTION require_agy_result()"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        }
        if completion_key.is_some() && !restart {
            assert!(
                Box::pin(recover_custody(
                    root.path(),
                    channel.get(),
                    (&relay_dir, &header, None, Some(&cancel)),
                    &gate,
                    &sink,
                    &leases,
                    &projection,
                ))
                .await
                .unwrap()
            );
        } else if restart {
            use crate::services::discord::outbound::o_writer_io::agy::recovery;
            shared
                .restart
                .reconcile_done
                .store(false, Ordering::Release);
            let adopted = recovery::adopt_restarted_turns(&shared, None).await;
            assert_eq!(adopted, [channel.get()]);
            let connect = std::future::ready(Some(sink.clone()));
            Box::pin(recovery::recover_channels(
                &shared,
                Some(channel.get()),
                connect,
            ))
            .await;
            assert!(!shared.restart.reconcile_done.load(Ordering::Acquire));
            assert!(
                sink.0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|text| text.contains("answer")),
                "an adopted turn waited for the channel sweep"
            );
            assert!(
                !shared
                    .has_active_recorded_mailbox(channel.get())
                    .await
                    .unwrap()
            );
            shared.restart.reconcile_done.store(true, Ordering::Release);
        } else {
            recover().await;
        }
        if stop_probe {
            assert!(!custody_open(channel.get()));
            assert!(
                shared
                    .mailbox(channel)
                    .snapshot()
                    .await
                    .cancel_token
                    .is_none()
            );
            let mut queued = owned_inputs(&shared, channel).await;
            queued.sort_unstable();
            assert_eq!(queued, stopped_inputs);
            Box::pin(resume_join_inputs(&shared, channel, root.path())).await;
            stopped_server.take().unwrap().abort();
            gate.close();
            pool.close().await;
            db.drop().await;
            return;
        }
        let turn_id = crate::db::turns::discord_turn_id(channel.get(), original.get());
        let verify = || async {
            assert_assistant_transcript(
                &pool,
                &turn_id,
                &channel_name,
                "agy-recorded-fixture",
                "antigravity",
                answered.then_some(("original", "recovered answer")),
            )
            .await;
            if let Some(source) = &source {
                let receipt: crate::db::turns::OriginReceipt = sqlx::query_as(
                    "SELECT turn_id, channel_id, provider, terminal_outcome, terminal_confirmed_at, retained_reason FROM turns WHERE turn_id=$1",
                )
                .bind(&turn_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(receipt.channel_id, source.logical_channel.to_string());
                let details = terminal_details(&pool, &receipt, "fixture").await.unwrap();
                let parts = details.answer.map(|a| (a.text, a.source, a.boundary));
                let events: serde_json::Value = sqlx::query_scalar(
                    "SELECT events_json FROM session_transcripts WHERE turn_id=$1",
                )
                .bind(&turn_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                let events = events.as_array().unwrap();
                let result_index = events
                    .iter()
                    .position(|event| event["kind"] == "result")
                    .unwrap();
                let boundary = json!({"turn_id": turn_id,"result_event_index": result_index});
                let expected = ("recovered answer".into(), "agy_terminal_result", boundary);
                assert_eq!(parts, Some(expected));
                assert_eq!(events[result_index]["model"], "agy-fixture");
                let tools: Vec<_> = events
                    .iter()
                    .filter(|event| event["span_id"] == "one")
                    .map(|event| event["kind"].as_str().unwrap())
                    .collect();
                let expected: &[_] = if said.len() > 1 {
                    &["tool_use", "tool_result"]
                } else {
                    &[]
                };
                assert_eq!(tools, expected);
            }
        };
        if completion_key.is_some() {
            verify().await;
            let mut state: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            state["ended"] = json!("Inflight");
            std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        }
        recover().await;
        if completion_key.is_some() || !answered {
            verify().await;
        }
        let usage: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT input_tokens, cache_create_tokens, cache_read_tokens, output_tokens FROM turns WHERE turn_id=$1"
        ).bind(&turn_id).fetch_one(&pool).await.unwrap();
        assert_eq!(usage, answered.then_some((15, 2, 3, 7)).unwrap_or_default());
        let saved: (String, Option<String>) = sqlx::query_as(
        "SELECT status, active_turn_nonce FROM sessions WHERE session_key='agy-recorded-fixture'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
        assert_eq!(saved, ("idle".into(), None));
        if source.is_some() {
            let (tokens, warning, reports): (Option<i64>, Option<String>, i64) = sqlx::query_as(
                "SELECT (SELECT tokens FROM sessions WHERE session_key='agy-recorded-fixture'),
                        (SELECT value FROM kv_meta WHERE key=$1),
                        (SELECT count(*) FROM api_friction_events WHERE endpoint='/api/fixture')",
            )
            .bind(crate::services::discord::turn_end_wip_warning::stash_key(
                &provider,
                channel.get(),
            ))
            .fetch_one(&pool)
            .await
            .unwrap();
            let reported = said.concat().contains("API_FRICTION:");
            let effects = (
                tokens,
                warning.is_some_and(|text| text.contains(&workspace)),
                reports,
            );
            assert_eq!(effects, (Some(20), true, i64::from(reported)));
        }
        for id in bot.into_iter().flat_map(|id| [id, person_message]) {
            use crate::db::turns::{discord_turn_id, find_origin_receipt};
            let origin = discord_turn_id(channel.get(), id);
            let receipt = find_origin_receipt(&pool, &origin, "", &[logical.to_string()])
                .await
                .unwrap()
                .unwrap();
            assert_eq!(receipt.turn_id, turn_id);
        }
        let delivered = sink.0.lock().unwrap().clone();
        if answered {
            let (footer, shown) = delivered.split_last().unwrap();
            let (cards, texts): (Vec<&str>, Vec<&str>) = shown
                .iter()
                .map(String::as_str)
                .partition(|text| text.contains("git status"));
            let mut spoken = said.to_vec();
            spoken.retain(|text| !text.is_empty());
            assert_eq!(texts, spoken, "{delivered:?}");
            assert_eq!(cards.len(), said.len() - 1, "{delivered:?}");
            if source.is_some() {
                crate::services::turn_summary_line::assert_completed_footer(footer);
            } else {
                assert_eq!(footer, "-# ✅ · agy-fixture");
            }
        } else {
            assert_eq!(
                delivered,
                ["-# ⚠️ 오류\nprovider가 응답을 완료하지 못했어요."]
            );
        }
        assert!(idle_clear(root.path(), channel.get(), execution));
        let expected = std::iter::once(original.get())
            .chain(bot)
            .filter(|id| {
                answered && *id < crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE
            })
            .map(|id| (channel.get(), id))
            .collect::<std::collections::BTreeSet<_>>();
        adk_test_support::test_support::wait::poll_within(
            async || {
                let completed = shared
                    .turn_view_reconciler
                    .ops()
                    .into_iter()
                    .filter(|op| op.add && op.emoji == '✅')
                    .map(|op| (op.target.channel_id.get(), op.target.message_id.get()))
                    .collect::<std::collections::BTreeSet<_>>();
                (completed == expected)
                    .then_some(())
                    .ok_or_else(|| format!("completed marks: {completed:?}"))
            },
            adk_test_support::test_support::wait::WAIT_CAP,
            "the committed receipt marks its own inputs",
        )
        .await
        .unwrap();
        let joined = shared
            .turn_view_reconciler
            .ops()
            .into_iter()
            .skip(before_recovery)
            .filter(|op| op.add && op.emoji == '➕')
            .map(|op| (op.target.channel_id.get(), op.target.message_id.get()))
            .collect::<Vec<_>>();
        assert_eq!(
            joined,
            bot.filter(|id| *id < crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE)
                .map(|id| (channel.get(), id))
                .into_iter()
                .collect::<Vec<_>>()
        );
        assert!(typing_ended(turn));
        let settled = shared.mailbox(channel).snapshot().await;
        assert!(settled.cancel_token.is_none());
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);

        if answered {
            assert!(
                !custody_open(channel.get()),
                "completed delivery still holds channel {channel}"
            );
            assert!(crate::services::agy_acp::recorded_steering::active(channel.get()).is_none());
            if restart && bot.is_some() {
                own(&shared).await;
                let at = (channel, original);
                let same = (&shared, &shared);
                Box::pin(reenter_owned(same, root.path(), &gate, at, logical)).await;
                if let Some(message) = &steered_bot {
                    let restarted = fixture(process_generation());
                    let ready = &restarted.restart.reconcile_done;
                    ready.store(true, Ordering::Release);
                    let at = (channel, message.id);
                    let next = (&shared, &restarted);
                    Box::pin(reenter_owned(next, root.path(), &gate, at, logical)).await;
                    shared = restarted;
                }
                assert_eq!(*sink.0.lock().unwrap(), delivered);
            } else if restart {
                let (outcome, notices) = Box::pin(reenter(
                    &shared,
                    root.path(),
                    &gate,
                    (channel, original),
                    logical,
                ))
                .await;
                assert_eq!(outcome, IntakeExecution::ConsumedProtected);
                assert!(notices.is_empty(), "{notices:?}");
                assert_eq!(*sink.0.lock().unwrap(), delivered);
            }
            let next = MessageId::new(original.get() + 1);
            if restart_live.is_some() {
                assert!(candidate(&shared, &provider, (channel, next)).is_some());
            }
            let token = Arc::new(CancelToken::new());
            assert!(start_next(&shared, channel, token, user, next, None).await);
            if let Some(message) = steered_bot {
                Box::pin(assert_bot_recovery(&message, true)).await;
            }
            gate.close();
            pool.close().await;
            db.drop().await;
            return;
        }

        let stored_state = async || {
            sqlx::query_scalar::<_, String>(
        "SELECT hosted_execution->>'state' FROM sessions WHERE session_key='agy-recorded-fixture'",
    ).fetch_one(&pool).await.unwrap()
        };
        {
            let next = FakeCore::start(core.kind());
            let config = boot_config(
                ("agy-fixture", &channel_name, &provider),
                next.kind(),
                &[&next],
            );
            let _moved = crate::config::session_hosts::force_config_for_test(&config);
            core.world().down = true;
            recover().await;
            assert_eq!(stored_state().await, "bound");
            core.world().down = false;
            recover().await;
            assert_eq!(stored_state().await, "retired");
            use crate::services::turn_host::{HostedRefusal, for_turn};
            let host = for_turn(
                Some(&pool),
                &provider,
                channel.get(),
                Some("agy-recorded-fixture"),
            )
            .await;
            assert!(!matches!(
                host,
                TurnHost::Refused(HostedRefusal::HostedUnconfigured { .. })
            ));
            assert_eq!(*sink.0.lock().unwrap(), delivered);
        }
        let id = original.get() + 21;
        let incoming = TurnKey {
            destination: turn.destination,
            id: NonZeroU64::new(id).unwrap(),
            nonce: Uuid::new_v4(),
        };
        let unbound = Uuid::new_v4();
        let nonce = unbound.simple().to_string();
        reserve(incoming, unbound, None);
        let pending = test_support::record(&owner, &nonce, HostedState::Pending);
        sqlx::query(
            "UPDATE sessions SET hosted_execution=$1 WHERE session_key='agy-recorded-fixture'",
        )
        .bind(sqlx::types::Json(&pending))
        .execute(&pool)
        .await
        .unwrap();
        recover().await;
        assert!(!idle_clear(root.path(), channel.get(), unbound));
        assert!(!typing_ended(incoming));
        assert_eq!(sink.0.lock().unwrap().len(), 1);
        sqlx::query(
        "UPDATE sessions SET hosted_execution=NULL, status='turn_active' WHERE session_key='agy-recorded-fixture'",
    )
    .execute(&pool)
    .await
    .unwrap();
        let prepared = root.path().join("ar").join(&nonce);
        std::fs::create_dir_all(&prepared).unwrap();
        let relay = tempfile::Builder::new()
            .prefix("relay")
            .rand_bytes(0)
            .tempdir_in(&prepared)
            .unwrap();
        assert_eq!(relay.path(), prepared.join("relay"));
        recover().await;
        assert!(!idle_clear(root.path(), channel.get(), unbound));
        assert!(!typing_ended(incoming));
        assert_eq!(sink.0.lock().unwrap().len(), 1);
        drop(relay);
        for _ in 0..2 {
            recover().await;
        }
        let status: String = sqlx::query_scalar(
            "SELECT status FROM sessions WHERE session_key='agy-recorded-fixture'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "disconnected");
        assert!(typing_ended(incoming));
        assert!(idle_clear(root.path(), channel.get(), unbound));
        assert!(
            !crate::services::agy_acp::steering::owns_message(&pool, channel.get(), id)
                .await
                .unwrap(),
            "an unsent reservation must remain eligible for delivery"
        );
        assert_eq!(
            *sink.0.lock().unwrap(),
            ["-# ⚠️ 오류\nprovider가 응답을 완료하지 못했어요."; 2]
        );
        let store_fixture = async |pending: &HostedExecution| {
            sqlx::query(
                "UPDATE sessions SET hosted_execution=$1 WHERE session_key='agy-recorded-fixture'",
            )
            .bind(sqlx::types::Json(pending))
            .execute(&pool)
            .await
            .unwrap();
        };
        for (offset, spawn_failed, placed, expected) in [
            (22, false, false, HostedState::Pending),
            (23, true, false, HostedState::Pending),
            (24, true, false, HostedState::Retired),
            (25, true, true, HostedState::Pending),
        ] {
            use crate::services::hosted_launch::unplaced::QUIET;
            use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
            let incarnation = PreparedIncarnation::prepare(
                &owner.provider,
                &owner.logical_key,
                Some(channel.get()),
                None,
                false,
            )
            .unwrap();
            let nonce = incarnation.context.execution_nonce;
            let execution = Uuid::parse_str(&nonce).unwrap();
            let incoming = TurnKey {
                destination: turn.destination,
                id: NonZeroU64::new(original.get() + offset).unwrap(),
                nonce: Uuid::new_v4(),
            };
            let mut provider_launch =
                crate::services::agy_acp::lifecycle_tests::fake_launch(root.path(), "pending");
            if spawn_failed {
                provider_launch.program = root.path().join("fixture-no-such-agy-executable");
            }
            let launch = crate::services::agy_acp::relay::launch::RelayLaunch::prepare(
            &root.path().join("ar"),
            crate::services::agy_acp::plan::RecordedStdio {
                logical_channel: channel.get(), core: Some(crate::services::agy_acp::plan::RelayCore { endpoint: crate::services::turn_host::recorded_endpoint_for_test(channel.get(), channel.get()).unwrap(), witness: crate::services::session_host::ServerWitness::for_test(1) }),
                owner: owner.clone(),
                identity: crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
                execution_nonce: execution,},
            &provider_launch,
            "fixture".into(),
            std::path::Path::new("/bin/false"),
        ).unwrap();
            assert!(!launch.dir().exists());
            if spawn_failed {
                let spec = launch.dir().parent().unwrap().join("spec.json");
                assert!(
                    crate::services::agy_acp::relay::launch::serve(&spec, |_, _| {})
                        .await
                        .is_err()
                );
                assert!(launch.dir().exists());
            }
            let mut pending = test_support::record(&owner, &nonce, expected);
            pending.launch = Some(
                crate::db::dispatched_sessions::hosted_execution::HostedLaunch {
                    host: core.kind().as_str().into(),
                    endpoint_config_key: "core".into(),
                    socket_addr: core.socket().display().to_string(),
                    model: None,
                    effort: None,
                },
            );
            pending.source_ref.initial_source = launch.cancel_source();
            if expected == HostedState::Retired {
                pending.location = None;
                pending.expected = None;
                pending.source_ref.initial_source = Some("unrelated-source".into());
            }
            if placed {
                let endpoint = launch.plan().endpoint().unwrap();
                let mut location = test_support::location("pane-1");
                location.host = core.kind().as_str().into();
                location.execution_node.clone_from(&endpoint.execution_node);
                location
                    .endpoint_config_key
                    .clone_from(&endpoint.config_key);
                location.socket_addr.clone_from(&endpoint.socket_addr);
                location.named_session.clone_from(&endpoint.session_name);
                pending.location = Some(location);
            }
            if expected == HostedState::Pending && !placed {
                let HostedLookup::Found(current) = load_hosted_execution_pg(
                    &pool,
                    HostedLookupKey::SessionKey("agy-recorded-fixture"),
                )
                .await
                else {
                    panic!("missing fixture session")
                };
                assert_eq!(
                    install_pending_pg(&pool, &current, pending.clone())
                        .await
                        .unwrap(),
                    HostedCasOutcome::Written
                );
            } else {
                store_fixture(&pending).await;
            }
            reserve(incoming, execution, None);
            let before = sink.0.lock().unwrap().len();
            recover().await;
            assert!(!idle_clear(root.path(), channel.get(), execution));
            assert_eq!(sink.0.lock().unwrap().len(), before);
            if expected == HostedState::Retired {
                pending.source_ref.initial_source = launch.cancel_source();
                store_fixture(&pending).await;
            }
            if placed {
                assert_eq!(stored_state().await, "pending");
                continue;
            }
            let prior = QUIET.replace(Some(std::time::Duration::ZERO));
            if expected == HostedState::Pending {
                core.world().down = true;
                recover().await;
                assert_eq!(stored_state().await, "pending");
            }
            core.world().down = false;
            recover().await;
            QUIET.set(prior);
            recover().await;
            assert!(idle_clear(root.path(), channel.get(), execution));
            assert_eq!(
                sink.0.lock().unwrap()[before..],
                ["-# ⚠️ 오류\nprovider가 응답을 완료하지 못했어요."]
            );
            assert_eq!(stored_state().await, "retired");
        }
        assert!(
            shared
                .mailbox(channel)
                .try_snapshot()
                .await
                .unwrap()
                .cancel_token
                .is_none()
        );
        assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 0);
        gate.close();
        drop(shared);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn capped_unsettled_setup_parks_input_with_one_preservation_notice() {
        check_capped_setup(Some("session_mismatch")).await;
        check_capped_setup(Some("timer_woken")).await;
        check_capped_setup(Some("agy recorded custody held: private relay detail")).await;
        check_capped_setup(Some(
            "agy 인증이 필요합니다. 이 컴퓨터에서 agy에 직접 로그인한 뒤 다시 보내 주세요.",
        ))
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn corrupt_delivery_journal_is_not_a_free_previous_turn_wait() {
        check_capped_setup(None).await;
    }

    async fn check_capped_setup(failure: Option<&str>) {
        use crate::services::discord::{
            make_shared_data_for_tests,
            queue_io::{input_owner::ingress, retained_notice},
        };
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let mut shared = make_shared_data_for_tests();
        let provider = ProviderKind::Antigravity;
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let channel = ChannelId::new(9474001);
        let message = MessageId::new(9474011);
        let gate = Arc::new(OwnershipGate::default());
        let epoch = NonZeroU64::new(gate.acquired()).unwrap();
        let target = failure.is_none().then(|| {
            use crate::services::discord::agy_delivery::record_custody_scan;
            let target = agy_target(channel);
            record_custody_scan(root.path(), [channel.get()]);
            assert!(idle_scan_complete(root.path()));
            let dir = root
                .path()
                .join("o_store")
                .join(channel.to_string())
                .join("agy-delivery");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("1.json"), b"{").unwrap();
            target
        });
        assert_eq!(ingress::adopt(&shared, &provider, channel).await, Ok(true));
        admit_fixture(&shared, channel, message, "preserved input").await;
        let mailbox = shared.mailbox(channel);
        for attempt in 0..6 {
            attempt_owned(&shared, channel, message, async |state, cancel| {
                state.user_text = "preserved input".into();
                if let Some(failure) = failure {
                    return SetupError::from(failure);
                }
                let candidate = Candidate {
                    restart: RestartHold::new(&shared),
                    planned_resume: None,
                    channel: ReadyChannel {
                        root: root.path().to_owned(),
                        gate: gate.clone(),
                        epoch,
                        target: target.unwrap(),
                    },
                    destination: channel,
                    message,
                };
                candidate.stamp_target(state);
                candidate
                    .prepare(
                        &offline_http(),
                        &shared,
                        state,
                        Input {
                            prompt: "preserved input",
                            system: "",
                            model: None,
                            effort: None,
                            fast: None,
                            compact_token_limit: None,
                            cwd: ".",
                            allowed_tools: &[],
                            cancel,
                            context: &ProviderExecutionContext::default(),
                        },
                    )
                    .await
                    .err()
                    .expect("damaged journal must prevent handoff")
            })
            .await;
            if attempt < 5 {
                mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().unwrap();
                        let due = owner.deadline_due().ok_or("retry due missing")?;
                        owner.tick(due)
                    })
                    .await
                    .unwrap();
            }
        }
        let retained = mailbox
            .v2_request(|slot| {
                let owner = slot.as_ref().unwrap();
                assert!(owner.front().is_none());
                assert!(owner.snapshot.items.is_empty());
                Ok(owner.json()?["retained_inputs"].clone())
            })
            .await
            .unwrap();
        assert_eq!(retained.as_array().unwrap().len(), 1);
        assert_eq!(retained[0]["input"]["original"]["text"], "preserved input");
        assert_eq!(retained[0]["disposition"], "known_not_sent");
        assert_eq!(
            retained[0]["notice"],
            serde_json::json!({"kind":"retained_retry_required","enqueued":false})
        );
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
        let notice = retained_notice::enqueue(
            &pool,
            provider.as_str(),
            channel.get(),
            &namespace,
            &retained[0],
            None,
        );
        let id = notice.await.unwrap();
        assert_eq!(
            retained_notice::enqueue(
                &pool,
                provider.as_str(),
                channel.get(),
                &namespace,
                &retained[0],
                None
            )
            .await
            .unwrap(),
            id
        );
        let posted: Vec<String> =
            sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1")
                .bind(format!("channel:{channel}"))
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(posted.len(), 1);
        let notice = &posted[0];
        assert!(notice.contains("보관") && notice.contains("다시 보내 주세요"));
        assert!(!notice.contains("private relay detail"));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn inputs_waiting_out_a_long_previous_turn_keep_their_budget_and_run_in_order() {
        check_owned_waiting_inputs().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn previous_turn_handback_does_not_restart_resend_dedup_window() {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let channel = ChannelId::new(10196001);
        let first = MessageId::new(10196011);
        let second = MessageId::new(10196012);
        admit_fixture(&shared, channel, first, "same input").await;
        for _ in 0..14 {
            attempt_owned(&shared, channel, first, async |_, _| {
                SetupError::PreviousTurnOpen
            })
            .await;
        }
        admit_fixture(&shared, channel, first, "same input").await;
        admit_fixture(&shared, channel, second, "same input").await;
        assert_eq!(
            owned_inputs(&shared, channel).await,
            [first.get(), second.get()]
        );
        for message in [first, second] {
            let (owner, result) = super::super::OwnerTurn::claimed_for_test(&shared, channel).await;
            assert_eq!(owner.front().1.message_id, message.get());
            owner.settle(OwnedEnd::HandOff).await;
            assert!(result.await.unwrap().is_ok());
        }
        assert!(owned_inputs(&shared, channel).await.is_empty());
    }

    async fn attempt_owned(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        expected: MessageId,
        fail: impl AsyncFnOnce(&mut ExecutionContext, &Arc<CancelToken>) -> SetupError,
    ) {
        attempt_setup(shared, channel, expected, async |state, cancel| {
            Err(fail(state, cancel).await)
        })
        .await;
    }

    async fn attempt_setup(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        expected: MessageId,
        setup: impl AsyncFnOnce(&mut ExecutionContext, &Arc<CancelToken>) -> Result<(), SetupError>,
    ) {
        use super::super::OwnerTurn;
        use crate::services::discord::{
            increment_global_active, queue_io::mailbox_try_start_turn_behind_queue as start_front,
        };
        let (owner, _result) = OwnerTurn::claimed_for_test(shared, channel).await;
        assert_eq!(owner.front().1.message_id, expected.get());
        let cancel = Arc::new(CancelToken::new());
        let user = serenity::UserId::new(7);
        let front = Some(owner.front().clone());
        assert!(start_front(shared, channel, cancel.clone(), user, expected, front).await);
        increment_global_active(shared, "agy owned input");
        let mut state = ExecutionContext::new(
            shared.provider.clone(),
            channel.get(),
            7,
            expected.get(),
            "waiting".into(),
        );
        state.turn_nonce = cancel.turn_nonce().map(str::to_owned);
        match setup(&mut state, &cancel).await {
            Ok(()) => owner.settle(OwnedEnd::HandOff).await,
            Err(error) => {
                settle_owner_setup(&offline_http(), shared, &state, &cancel, owner, error).await
            }
        }
    }

    fn official_channels(run: impl AsyncFn(&Arc<SharedData>, ChannelId, &FakeCore)) {
        use crate::services::discord::runtime_store::channel_prefs::change_surface;
        use crate::services::session_host::{
            terminal_choice::Mode, terminal_switch::restore_choices,
        };
        use crate::services::{
            discord::agy_delivery::record_custody_scan, tui_o::channel_policy::BootChannels,
        };

        for (id, provider) in [
            (8_834_601, ProviderKind::Claude),
            (8_834_602, ProviderKind::Codex),
        ] {
            let host = crate::config::pin_runtime_host_for_test();
            let core = FakeCore::start(HostKind::HerdrCore);
            let name = id.to_string();
            let mut config = boot_config(("test-node", &name, &provider), core.kind(), &[&core]);
            let writer = serde_json::json!({"writer": {"channels": [id]}});
            config.tui_o = Some(serde_json::from_value(writer).unwrap());
            let selection = BootChannels::validate(&config).unwrap();
            let _selection = cutover::test_override::force_boot(selection);
            let force = move || crate::config::session_hosts::force_config_for_test(&config);
            let _hosts = force();
            ownership::gate(provider.as_str()).acquired();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .on_thread_start(move || std::mem::forget(force()))
                .build()
                .unwrap();
            runtime.block_on(async {
                let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
                let pool = db.connect_and_migrate().await;
                let chosen = change_surface(&pool, id, |saved| saved.mode = Some(Mode::Stream));
                chosen.await.unwrap();
                restore_choices(&pool).await.unwrap();
                record_custody_scan(host.root.path(), [id]);
                let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                    Some(pool.clone()),
                );
                Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
                shared.restart.reconcile_done.store(true, Ordering::Release);
                run(&shared, ChannelId::new(id), &core).await;
                pool.close().await;
                db.drop().await;
            });
        }
    }

    #[test]
    fn official_first_input_after_boot_has_no_tui_effect_pg() {
        use crate::services::discord::{
            mailbox_finish::mailbox_finish_turn,
            mailbox_try_start_turn,
            queue_io::input_owner::{drive, ingress, origin::Execution},
            router::message_handler::owner_drive_for_test,
        };

        official_channels(async |shared, channel, core| {
            let provider = shared.provider.clone();
            let place = (provider.clone(), channel.get());
            assert_eq!(ingress::execution(&place.0, place.1), Execution::Acp);
            let [running, first] = [1, 2].map(|n| MessageId::new(100_000_008_834_600 + n));
            let (token, user) = (Arc::new(CancelToken::new()), serenity::UserId::new(7));
            assert!(mailbox_try_start_turn(shared, channel, token, user, running).await);
            admit_fixture(shared, channel, first, "first input").await;
            let started: Arc<std::sync::Mutex<Vec<u64>>> = Arc::default();
            let heard = started.clone();
            let idle: drive::Handoff = Arc::new(move |front| {
                heard.lock().unwrap().push(front.1.message_id);
                Box::pin(async { Ok(()) })
            });
            let mailbox = shared.mailbox(channel);
            let queue = (mailbox.clone(), shared.pg_pool.clone());
            let drive = owner_drive_for_test(queue, place, idle, Some(shared.clone()));
            let hand = async || {
                let front = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("V2 not adopted")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.grant_front(&front)?;
                    Ok(front)
                });
                (drive.handoff)(front.await.unwrap()).await
            };
            let held = hand().await.map_err(String::from);
            assert_eq!(held, Err(r#"NotSent("acp_turn_running")"#.into()));
            assert!(started.lock().unwrap().is_empty());
            assert_eq!(owned_inputs(shared, channel).await, [first.get()]);
            let (_wake, _guard) = kicks_at(channel);
            crate::services::discord::commands::while_switching(shared, channel, async {
                let next = MessageId::new(first.get() + 1);
                admit_fixture(shared, channel, next, "second input").await;
                mailbox_finish_turn(shared, &provider, channel).await;
                assert_eq!(
                    hand().await.map_err(String::from),
                    Err(r#"NotSent("writer_boot_held")"#.into())
                );
                assert!(started.lock().unwrap().is_empty());
                assert_eq!(
                    owned_inputs(shared, channel).await,
                    [first.get(), next.get()]
                );
            })
            .await;
            assert_eq!(hand().await.map_err(String::from), Ok(()));
            assert_eq!(*started.lock().unwrap(), [first.get()]);
            assert!(core.world().sessions.is_empty());
        });
    }

    #[test]
    fn official_setup_retry_preserves_the_same_front_pg() {
        use crate::config::TestEnvVarGuard;
        use crate::services::agy_acp::CLAUDE_CLI;
        use crate::services::claude_command::ClaudeBinary;
        use crate::services::discord::{
            adk_session::build_adk_session_key, host_defer_gate::tests::map_channel,
            test_fixtures::discord_http::MockDiscord,
        };
        use std::os::unix::fs::PermissionsExt;

        official_channels(async |shared, channel, core| {
            let provider = shared.provider.clone();
            let root = crate::config::runtime_root().unwrap();
            let program = |path: &str| {
                let path = root.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "#!/bin/sh\necho 9.9.9\n").unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
                path
            };
            let (cli, adapter) = match provider {
                ProviderKind::Claude => ("AGENTDESK_CLAUDE_PATH", "claude-agent-acp"),
                _ => ("AGENTDESK_CODEX_PATH", "codex-acp"),
            };
            let _cli =
                TestEnvVarGuard::set_path_after_shared_test_env_lock(cli, &program("bin/cli"));
            CLAUDE_CLI.get_or_init(|| || ClaudeBinary::resolve().map(|(_, found)| found));
            map_channel(shared, channel, "official-setup").await;
            let key = build_adk_session_key(shared, channel, &provider, None).await;
            let key = key.unwrap();
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, identity_kind,
                     discord_token_hash, channel_id, instance_id)
                 VALUES ($1, $2, 'idle', 'discord_channel', $3, $4, 'test-node')",
            )
            .bind(&key)
            .bind(provider.as_str())
            .bind(&shared.token_hash)
            .bind(channel.to_string())
            .execute(shared.pg_pool.as_ref().unwrap())
            .await
            .unwrap();
            let me = serde_json::json!({
                "id":"1","username":"fixture","discriminator":"0001","avatar":null,"bot":true
            });
            let mock = MockDiscord::start_with(Arc::new(move |_, path| {
                path.ends_with("/users/@me").then(|| (200, me.clone()))
            }))
            .await;
            let [front, behind] = [3, 4].map(|n| MessageId::new(100_000_008_834_600 + n));
            admit_fixture(shared, channel, front, "first input").await;
            admit_fixture(shared, channel, behind, "next input").await;
            let setup = async |state: &mut ExecutionContext, cancel: &Arc<CancelToken>| {
                let mut candidate = candidate(shared, &provider, (channel, front)).unwrap();
                state.session_key = Some(key.clone());
                candidate.stamp_target(state);
                candidate.prompt_selector(shared, Some(&key), false).await;
                let input = Input {
                    prompt: "first input",
                    system: "",
                    model: None,
                    effort: None,
                    fast: None,
                    compact_token_limit: None,
                    cwd: ".",
                    allowed_tools: &[],
                    cancel,
                    context: &ProviderExecutionContext::default(),
                };
                let prepared = candidate.prepare(&mock.http, shared, state, input).await;
                prepared.map(drop)
            };
            let repairs: [&dyn Fn(); 2] = [&|| core.reachable(true), &|| {
                program(&format!("acp-agents/node_modules/.bin/{adapter}"));
            }];
            core.reachable(false);
            for repair in repairs {
                attempt_setup(shared, channel, front, async |state, cancel| {
                    let failed = setup(state, cancel).await;
                    assert!(matches!(failed, Err(SetupError::Failed(_))));
                    failed
                })
                .await;
                let (_, wait) = shared.restart.queue_release_waits.remove(&channel).unwrap();
                wait.abort();
                assert_eq!(
                    owned_inputs(shared, channel).await,
                    [front.get(), behind.get()]
                );
                repair();
                let mailbox = shared.mailbox(channel);
                let due = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    owner.tick(owner.deadline_due().ok_or("retry due missing")?)
                });
                due.await.unwrap();
            }
            attempt_setup(shared, channel, front, async |state, cancel| {
                let ready = setup(state, cancel).await;
                assert!(ready.is_ok());
                ready
            })
            .await;
            assert_eq!(owned_inputs(shared, channel).await, [behind.get()]);
        });
    }

    async fn check_owned_waiting_inputs() {
        use super::super::OwnerTurn;
        use crate::db::turns::TerminalOutcome;
        use crate::services::discord::agy_delivery::SettledInput;
        use crate::services::discord::{
            make_shared_data_for_tests,
            queue_io::input_owner::{
                admission::{Admission, admit_with_context},
                ingress::{adopt, original},
                start::{self, HeadlessProvenance},
            },
            runtime_store::{
                allocate_and_publish_process_generation_for_tests as boot, process_generation,
            },
        };
        use crate::services::turn_orchestrator::{DecisionHeld, Waiting, waiting_origin};
        let _process = boot(true);
        let mut shared = make_shared_data_for_tests();
        let provider = ProviderKind::Antigravity;
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = provider.clone();
        data.restart.current_generation = process_generation();
        let channel = ChannelId::new(9_307_051);
        let waiting = [
            MessageId::new(100_000_009_307_061),
            MessageId::new(100_000_009_307_062),
        ];
        let adopted = adopt(&shared, &provider, channel);
        assert_eq!(adopted.await, Ok(true));
        let mailbox = shared.mailbox(channel);
        for message in waiting {
            let input = waiting_input(&shared, message, format!("waiting {message}"));
            let kept = original(&provider, channel, None, &input).unwrap();
            let admitted = kept.admit(&mailbox).await;
            assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
        }
        let attempt = async |expected: MessageId, error: SetupError| {
            attempt_owned(&shared, channel, expected, async |_, _| error).await;
        };
        for wait in 0..14 {
            let error = if wait % 2 == 0 {
                recorded_failure(ProduceFailure::TimerWoken)
            } else {
                SetupError::PreviousTurnOpen
            };
            attempt(waiting[0], error).await;
        }
        for charged in 1..=6 {
            attempt(waiting[0], "session_mismatch".into()).await;
            if charged < 6 {
                attempt(waiting[0], "session_mismatch".into()).await;
                let due = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let due = owner.deadline_due().ok_or("no retry due")?;
                    owner.tick(due)
                });
                due.await.unwrap();
            }
        }
        let (next, _result) = OwnerTurn::claimed_for_test(&shared, channel).await;
        assert_eq!(next.front().1.message_id, waiting[1].get());
        next.settle(OwnedEnd::HandOff).await;
        let kept = mailbox
            .v2_request(|slot| {
                let owner = slot.as_ref().unwrap();
                let kept = owner.snapshot.retained_inputs.len();
                Ok((owner.snapshot.items.len(), kept))
            })
            .await;
        assert_eq!(kept, Ok((0, 1)));
        let handed = waiting[1].get();
        let held = mailbox
            .v2_request(move |slot| Ok(slot.as_ref().unwrap().decision_held(handed, "")))
            .await;
        assert_eq!(held, Ok(DecisionHeld::Delivered));

        let turn = crate::db::turns::discord_turn_id(channel.get(), 100_000_009_307_063);
        let mut context = HeadlessProvenance {
            owner: (7, "system"),
            source: None,
            metadata: Some(serde_json::json!({"human_input":{"origin_id":"acp-cleared"}})),
            channel_hint: None,
            dm: None,
        }
        .json(&turn);
        let at = (turn.as_str(), channel.get(), "cleared input");
        let (input, ticket) = start::original(&mailbox, at, &mut context).await.unwrap();
        let admitted = admit_with_context(&mailbox, &input, ticket, context).await;
        assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
        let cleared = SetupError::AlreadySettled(SettledInput::Cleared);
        attempt(MessageId::new(input.message_id), cleared).await;
        let found = waiting_origin(provider.as_str(), channel.get(), "acp-cleared");
        assert!(
            matches!(&found, Ok(Some(Waiting::Owed(owed)))
                if owed.outcome == TerminalOutcome::Cancelled),
            "{found:?}"
        );

        use crate::services::discord::{
            mailbox_finish::mailbox_clear_channel, queue_io::mailbox_try_start_turn_behind_queue,
            turn_view_reconciler::note_intake_turn_started_current,
        };
        use crate::services::turn_orchestrator::queued_head::v2_types::InputLocation;
        let message = MessageId::new(100_000_009_307_064);
        let queued = waiting_input(&shared, message, "discarded V2 input".into());
        let input = original(&provider, channel, None, &queued).unwrap();
        assert!(matches!(
            input.admit(&mailbox).await,
            Admission::Accepted(_)
        ));
        let (claimed, settled) = OwnerTurn::claimed_for_test(&shared, channel).await;
        let token = Arc::new(CancelToken::new());
        assert!(
            mailbox_try_start_turn_behind_queue(
                &shared,
                channel,
                token.clone(),
                serenity::UserId::new(7),
                message,
                Some(claimed.front().clone()),
            )
            .await
        );
        let http = offline_http();
        shared
            .turn_view_reconciler
            .record_test_reactions(http.clone());
        assert!(
            note_intake_turn_started_current(&shared, channel, message, "agy_v2_actual_start",)
                .await
        );
        let visible = || {
            shared
                .turn_view_reconciler
                .ops()
                .iter()
                .rev()
                .find(|op| op.target.message_id == message && op.emoji == '⏳')
                .map(|op| op.add)
        };
        assert_eq!(visible(), Some(true));
        let discarded = mailbox_clear_channel(&shared, &provider, channel).await;
        assert!(discarded.persistence.failed.is_empty());
        assert!(discarded.discarded_message_ids.contains(&message));
        assert_eq!(visible(), Some(false));
        assert!(matches!(
            mailbox.v2_input_location(message.get()).await,
            Ok(InputLocation::Left)
        ));
        claimed.settle(OwnedEnd::HandOff).await;
        assert!(
            settled.await.unwrap().is_err(),
            "a discarded claim cannot hand off"
        );
        let _ = original(&provider, channel, None, &queued)
            .unwrap()
            .admit(&mailbox)
            .await;
        assert!(matches!(
            mailbox.v2_input_location(message.get()).await,
            Ok(InputLocation::Left)
        ));
        assert!(
            mailbox
                .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
                .await
                .unwrap()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn text_left_in_v2_across_a_restart_runs_before_the_new_message_once_each() {
        use super::super::OwnerTurn;
        use crate::services::discord::{
            make_shared_data_for_tests,
            queue_io::input_owner::{
                admission::Admission,
                ingress::{adopt, original},
            },
        };
        let _root = crate::config::TestRuntimeRootGuard::new();
        let provider = ProviderKind::Antigravity;
        let channel = ChannelId::new(9_307_071);
        let messages = [1, 2, 3].map(|n| MessageId::new(100_000_009_307_080 + n));
        let process = || {
            let mut shared = make_shared_data_for_tests();
            let data = Arc::get_mut(&mut shared).unwrap();
            data.provider = provider.clone();
            data.restart.current_generation = 1;
            shared
        };
        let admit = async |shared: &Arc<SharedData>, message| {
            let input = waiting_input(shared, message, format!("input {message}"));
            let kept = original(&provider, channel, None, &input).unwrap();
            let admitted = kept.admit(&shared.mailbox(channel)).await;
            assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
        };
        let old = process();
        assert_eq!(adopt(&old, &provider, channel).await, Ok(true));
        admit(&old, messages[0]).await;
        drop(old);
        let shared = process();
        assert_eq!(adopt(&shared, &provider, channel).await, Ok(true));
        admit(&shared, messages[1]).await;
        admit(&shared, messages[0]).await;
        assert_eq!(
            owned_inputs(&shared, channel).await,
            [messages[0].get(), messages[1].get()]
        );
        for message in &messages[..2] {
            let (owner, result) = OwnerTurn::claimed_for_test(&shared, channel).await;
            assert_eq!(owner.front().1.message_id, message.get());
            assert_eq!(owner.front().1.text, format!("input {message}"));
            owner.settle(OwnedEnd::HandOff).await;
            assert!(result.await.unwrap().is_ok());
        }
        admit(&shared, messages[2]).await;
        drop(shared);

        let restarted = process();
        assert_eq!(adopt(&restarted, &provider, channel).await, Ok(true));
        assert_eq!(owned_inputs(&restarted, channel).await, [messages[2].get()]);
        for message in &messages[..2] {
            admit(&restarted, *message).await;
        }
        assert_eq!(owned_inputs(&restarted, channel).await, [messages[2].get()]);
    }

    async fn unsettled_input(
        channel: ChannelId,
        message: MessageId,
        outbox: Option<i64>,
        pool: Option<sqlx::PgPool>,
    ) -> (Arc<SharedData>, ExecutionContext, Arc<CancelToken>) {
        use crate::services::discord::{
            increment_global_active, mailbox_try_start_turn,
            make_shared_data_for_tests_with_storage,
        };
        let mut shared = make_shared_data_for_tests_with_storage(pool);
        let provider = ProviderKind::Antigravity;
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let cancel = Arc::new(CancelToken::new());
        let mut state = ExecutionContext::new(
            provider,
            channel.get(),
            100,
            message.get(),
            "preserved input".into(),
        );
        state.turn_nonce = cancel.turn_nonce().map(str::to_owned);
        state.intake_outbox_id = outbox;
        assert!(
            mailbox_try_start_turn(
                &shared,
                channel,
                cancel.clone(),
                serenity::UserId::new(100),
                message
            )
            .await
        );
        increment_global_active(&shared, "agy setup");
        (shared, state, cancel)
    }

    struct WakeHook(ChannelId, Option<Arc<dyn Fn() + Send + Sync>>);
    impl Drop for WakeHook {
        fn drop(&mut self) {
            crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests(
                self.0, self.1.take(),
            );
        }
    }

    fn kicks_at(channel: ChannelId) -> (tokio::sync::mpsc::UnboundedReceiver<()>, impl Drop) {
        use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
        let (kicked, kicks) = tokio::sync::mpsc::unbounded_channel();
        let previous = set_owner_wake_for_tests(
            channel,
            Some(Arc::new(move || {
                let _ = kicked.send(());
            })),
        );
        (kicks, WakeHook(channel, previous))
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn input_behind_a_capped_agy_setup_runs_next() {
        let channel = ChannelId::new(10_196_911);
        let (capped, waiting) = (MessageId::new(10_196_921), MessageId::new(10_196_922));
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        admit_fixture(&shared, channel, capped, "capped").await;
        admit_fixture(&shared, channel, waiting, "next").await;
        let mailbox = shared.mailbox(channel);
        let (mut kicks, _hook) = kicks_at(channel);
        for attempt in 0..6 {
            attempt_owned(&shared, channel, capped, async |_, _| {
                "session_mismatch".into()
            })
            .await;
            if attempt < 5 {
                mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().unwrap();
                        owner.tick(owner.deadline_due().ok_or("retry due missing")?)
                    })
                    .await
                    .unwrap();
            }
        }
        assert_eq!(owned_inputs(&shared, channel).await, [waiting.get()]);
        crate::services::discord::schedule_deferred_idle_queue_kickoff(
            shared.clone(),
            ProviderKind::Antigravity,
            channel,
            "test_capped_owner",
        );
        tokio::time::timeout(Duration::from_secs(1), kicks.recv())
            .await
            .expect("the runnable input behind a capped one wakes");
        let (next, result) = super::super::OwnerTurn::claimed_for_test(&shared, channel).await;
        assert_eq!(next.front().1.message_id, waiting.get());
        next.settle(OwnedEnd::HandOff).await;
        assert!(result.await.unwrap().is_ok());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn held_input_waits_for_its_unbound_session_row_pg() {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedOwner, HostedState, test_support,
        };
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for (index, stored) in [false, true].into_iter().enumerate() {
            let channel = ChannelId::new(10_196_941 + index as u64);
            let message = MessageId::new(10_196_951 + index as u64);
            let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                Some(pool.clone()),
            );
            Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
            admit_fixture(&shared, channel, message, "preserved input").await;
            let owner = HostedOwner {
                provider: ProviderKind::Antigravity.as_str().into(),
                discord_token_hash: shared.token_hash.clone(),
                ..test_support::owner(&channel.to_string())
            };
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let pending = test_support::record(&owner, &nonce, HostedState::Pending);
            if stored {
                test_support::insert_session(&pool, &pending).await;
            }
            let _hub = crate::services::discord::pg_wakeup::listening_for_tests(&pool).await;
            let (mut kicks, _hook) = kicks_at(channel);
            attempt_owned(&shared, channel, message, async |_, _| {
                "setup_incomplete".into()
            })
            .await;
            assert_eq!(owned_inputs(&shared, channel).await, [message.get()]);
            assert!(
                tokio::time::timeout(Duration::from_millis(500), kicks.recv())
                    .await
                    .is_err(),
                "stored={stored}: nothing changed yet"
            );
            if stored {
                sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE channel_id = $1")
                    .bind(channel.to_string())
                    .execute(&pool)
                    .await
                    .unwrap();
            } else {
                test_support::insert_session(&pool, &pending).await;
            }
            tokio::time::timeout(Duration::from_secs(5), kicks.recv())
                .await
                .expect("the session row change wakes the held input");
        }
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unsettled_stage_two_headless_returns_conflict_without_discord_requeue() {
        use crate::services::discord::mailbox_snapshot;
        let channel = ChannelId::new(9474201);
        let message = MessageId::new(9474202);
        let (shared, mut state, cancel) = unsettled_input(channel, message, None, None).await;
        state.input_origin_ids = vec!["routine-origin".into()];
        state.silent_turn = true;
        let actor = shared.clone();
        let result = Start::headless(move |entry| async move {
            entry
                .unsettled(
                    &Arc::new(serenity::Http::new("fixture")),
                    &actor,
                    &state,
                    &cancel,
                    "pending_rpc".into(),
                )
                .await
        })
        .await;
        assert!(
            matches!(result, Err(HeadlessTurnStartError::Conflict(_))),
            "{result:?}"
        );
        let snapshot = mailbox_snapshot(&shared, channel).await;
        assert!(snapshot.cancel_token.is_none() && !snapshot.holds_input());
        assert_eq!(snapshot.queue_depth(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unsettled_worker_outbox_input_moves_to_mailbox_retry_and_releases_row_pg() {
        use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick};
        use crate::services::discord::health::owner_runtime_for_tests;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut payload = output::tests::payload("9474301", "9474302", "worker");
        payload.provider = ProviderKind::Antigravity.as_str().into();
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ($1, 'Test', $2, 'unused')")
        .bind(&payload.agent_id).bind(&payload.provider).execute(&pool).await.unwrap();
        let row = crate::db::intake_outbox::insert_pending(&pool, &payload, 1, None)
            .await
            .unwrap();
        let (_registry, shared) = owner_runtime_for_tests::registered(&payload.provider).await;
        let mut port = crate::krx_services_tests::intake_worker_executor_tests::PORT;
        port.execute = |shared, _, request, uploads| {
            Box::pin(async move {
                let channel = request.channel_id;
                use crate::services::discord::queue_io::input_owner::{
                    admission::Admission,
                    ingress::{Intake, original},
                };
                let provider = ProviderKind::Antigravity;
                let raw =
                    super::super::input_payload::owned_original(&request, false, uploads, true);
                let mailbox = shared.mailbox(channel);
                mailbox
                    .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel)
                    .await?;
                let admitted = original(&provider, channel, None, &raw)?
                    .admit(&mailbox)
                    .await;
                assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
                attempt_owned(shared, channel, request.user_msg_id, async |_, _| {
                    "pending_rpc".into()
                })
                .await;
                let queued = shared
                    .mailbox(channel)
                    .v2_request(|slot| {
                        Ok(slot.as_ref().ok_or("owner absent")?.snapshot.items.clone())
                    })
                    .await?;
                assert_eq!(queued.len(), 1);
                assert_eq!(queued[0].message_id, request.user_msg_id.get());
                assert_eq!(queued[0].text, request.user_text);
                Intake::Accepted.worker()
            })
        };
        let result = run_intake_worker_tick(
            &pool,
            &shared,
            "worker",
            &payload.provider,
            "owner",
            &|| false,
            port,
        )
        .await
        .unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status::text FROM intake_outbox WHERE id=$1")
                .bind(row)
                .fetch_one(&pool)
                .await
                .unwrap();
        pool.close().await;
        db.drop().await;
        assert_eq!((result, status.as_str()), (TickOutcome::Processed, "done"));
    }

    fn agy_target(channel: ChannelId) -> AgyTarget {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "agents": [{"id":"fixture","name":"Fixture","channels":{
                "antigravity":{"id":channel.to_string(),"runtime":"tui"}
            }}],
            "tui_o":{"writer":{"channels":[channel.get()],"all_tui":false}}
        }))
        .unwrap();
        crate::services::tui_o::channel_policy::BootChannels::validate(&config)
            .unwrap()
            .agy_target(channel.get())
            .unwrap()
    }

    fn waiting_input(
        shared: &SharedData,
        message: MessageId,
        text: String,
    ) -> crate::services::turn_orchestrator::Intervention {
        use crate::services::turn_orchestrator::test_support::queue_input;
        queue_input(
            message.get(),
            7,
            shared.restart.current_generation,
            text,
            std::time::Instant::now,
        )
    }

    fn offline_http() -> Arc<serenity::Http> {
        Arc::new(
            serenity::HttpBuilder::new("fixture")
                .proxy("http://127.0.0.1:9")
                .ratelimiter_disabled(true)
                .build(),
        )
    }

    async fn admit_fixture(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        message: MessageId,
        text: &str,
    ) {
        use crate::services::turn_orchestrator::test_support::queue_item;
        use crate::services::turn_orchestrator::{
            PendingQueueItem, queued_head::v2::source_admission::Admitted,
        };
        let mailbox = shared.mailbox(channel);
        let context = shared.queue_persistence_context(&shared.provider);
        mailbox.v2_ensure_channel(&context, channel).await.unwrap();
        let original: PendingQueueItem =
            queue_item(channel.get(), message.get(), 7, 5, text.to_string());
        let admitted = mailbox
            .v2_admit_ticket(original, format!("fixture-{message}"))
            .await
            .unwrap();
        assert!(matches!(admitted, Admitted::Queued | Admitted::Duplicate));
    }

    async fn claimed_queued(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        messages: &[MessageId],
    ) -> (ExecutionContext, Arc<CancelToken>, super::super::OwnerTurn) {
        use crate::services::discord::{
            increment_global_active, queue_io::mailbox_try_start_turn_behind_queue as start_front,
        };
        for message in messages {
            admit_fixture(shared, channel, *message, &format!("input {message}")).await;
        }
        let (owner, _result) = super::super::OwnerTurn::claimed_for_test(shared, channel).await;
        assert_eq!(owner.front().1.message_id, messages[0].get());
        let cancel = Arc::new(CancelToken::new());
        assert!(
            start_front(
                shared,
                channel,
                cancel.clone(),
                serenity::UserId::new(7),
                messages[0],
                Some(owner.front().clone())
            )
            .await
        );
        increment_global_active(shared, "agy queued input");
        let mut state = ExecutionContext::new(
            ProviderKind::Antigravity,
            channel.get(),
            7,
            owner.front().1.message_id,
            owner.front().1.text.clone(),
        );
        state.turn_nonce = cancel.turn_nonce().map(str::to_owned);
        (state, cancel, owner)
    }

    async fn start_queued(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        messages: &[MessageId],
    ) -> (ExecutionContext, Arc<CancelToken>) {
        let (state, cancel, owner) = claimed_queued(shared, channel, messages).await;
        owner.settle(OwnedEnd::HandOff).await;
        (state, cancel)
    }

    async fn assert_channel_free(
        shared: &Arc<SharedData>,
        channel: ChannelId,
        waiting: &[MessageId],
    ) {
        let snapshot = crate::services::discord::mailbox_snapshot(shared, channel).await;
        assert!(
            snapshot.cancel_token.is_none() && snapshot.active_user_message_id.is_none(),
            "the channel is still marked busy"
        );
        assert_eq!(
            shared
                .restart
                .global_active
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        let queued = if snapshot.v2_queue.is_some() {
            owned_inputs(shared, channel).await
        } else {
            assert!(waiting.is_empty(), "queue owner missing for waiting inputs");
            let persisted = crate::services::turn_orchestrator::read_channel_queue(
                &ProviderKind::Antigravity,
                &shared.token_hash,
                channel,
            )
            .unwrap();
            assert!(persisted.is_none_or(|snapshot| !snapshot.holds_input()));
            Vec::new()
        };
        assert_eq!(
            queued,
            waiting
                .iter()
                .map(|message| message.get())
                .collect::<Vec<_>>()
        );
    }

    async fn prepare_again(
        shared: &Arc<SharedData>,
        (root, gate): (&std::path::Path, &Arc<OwnershipGate>),
        (channel, message): (ChannelId, MessageId),
        logical: u64,
        (state, cancel): (&mut ExecutionContext, &Arc<CancelToken>),
    ) -> SetupError {
        let target = cutover::with_boot_channels(|boot| boot?.agy_target(channel.get()))
            .unwrap_or_else(|| agy_target(channel));
        assert_eq!(target.logical_channel(), logical);
        let candidate = Candidate {
            restart: RestartHold::new(shared),
            planned_resume: None,
            channel: ReadyChannel {
                root: root.to_owned(),
                gate: gate.clone(),
                epoch: NonZeroU64::new(gate.current().epoch().unwrap()).unwrap(),
                target,
            },
            destination: channel,
            message,
        };
        candidate.stamp_target(state);
        let input = Input {
            prompt: "same input",
            system: "",
            model: None,
            effort: None,
            fast: None,
            compact_token_limit: None,
            cwd: ".",
            allowed_tools: &[],
            cancel,
            context: &ProviderExecutionContext::default(),
        };
        candidate
            .prepare(&offline_http(), shared, state, input)
            .await
            .err()
            .expect("a settled input must not start again")
    }

    async fn reenter(
        shared: &Arc<SharedData>,
        root: &std::path::Path,
        gate: &Arc<OwnershipGate>,
        (channel, message): (ChannelId, MessageId),
        logical: u64,
    ) -> (IntakeExecution, Vec<String>) {
        use crate::services::discord::test_fixtures::discord_http::MockDiscord;
        let (mut state, cancel, owner) = claimed_queued(shared, channel, &[message]).await;
        let again = (channel, message);
        let error =
            prepare_again(shared, (root, gate), again, logical, (&mut state, &cancel)).await;
        assert!(matches!(error, SetupError::AlreadySettled(_)));
        let mock = MockDiscord::start().await;
        settle_owner_setup(&mock.http, shared, &state, &cancel, owner, error).await;
        let notices = mock
            .requests_for(channel.get())
            .into_iter()
            .filter(|request| request.starts_with("POST ") && request.contains("/messages "))
            .collect();
        assert_channel_free(shared, channel, &[]).await;
        (IntakeExecution::ConsumedProtected, notices)
    }

    async fn reenter_owned(
        (accepting, shared): (&Arc<SharedData>, &Arc<SharedData>),
        root: &std::path::Path,
        gate: &Arc<OwnershipGate>,
        (channel, message): (ChannelId, MessageId),
        logical: u64,
    ) {
        use crate::services::discord::queue_io::input_owner::{
            admission::Admission,
            ingress::{self, original},
        };
        let provider = ProviderKind::Antigravity;
        let input = waiting_input(accepting, message, "same input".into());
        let kept = original(&provider, channel, None, &input).unwrap();
        let admitted = kept.admit(&accepting.mailbox(channel)).await;
        let adopted = ingress::adopt(shared, &provider, channel);
        assert_eq!(adopted.await, Ok(true));
        match admitted {
            Admission::Accepted(_) => {
                let queued = owned_inputs(shared, channel).await;
                if !queued.is_empty() {
                    assert_eq!(queued, [message.get()]);
                    attempt_owned(shared, channel, message, async |state, cancel| {
                        let again = (channel, message);
                        prepare_again(shared, (root, gate), again, logical, (state, cancel)).await
                    })
                    .await;
                } else {
                    assert!(!shared.mailbox(channel).snapshot().await.holds_input());
                }
            }
            Admission::Rejected(reason) => {
                assert_eq!(reason, "SourceAlreadyKnown");
                assert!(crate::services::discord::runtime_store::dispatched::joined(
                    &provider, message
                ));
            }
            Admission::Pending(_) => panic!("known completed input admission is pending"),
        }
        assert!(owned_inputs(shared, channel).await.is_empty());
        assert_channel_free(shared, channel, &[]).await;
    }

    enum FooterOverlap {
        Direct,
        Settlement { releases: bool },
        SlowReaction,
        ActiveCancel,
        ActiveDiscarded,
        CompletedBeforeClear,
        ReleasedQueue,
    }

    #[tokio::test(flavor = "current_thread")]
    async fn clear_after_an_agy_footer_reports_the_journal_outcome_and_starts_fresh_pg() {
        for releases in [true, false] {
            clear_after_footer(FooterOverlap::Settlement { releases }).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn slow_reactions_do_not_block_three_agy_clears_pg() {
        for _ in 0..3 {
            Box::pin(clear_after_footer(FooterOverlap::SlowReaction)).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn clear_active_agy_cancels_and_settles_both_inputs_before_reset_pg() {
        Box::pin(clear_after_footer(FooterOverlap::ActiveCancel)).await;
        Box::pin(clear_after_footer(FooterOverlap::ActiveDiscarded)).await;
        Box::pin(clear_after_footer(FooterOverlap::CompletedBeforeClear)).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn clear_agy_waits_for_the_record_after_mailbox_release_pg() {
        Box::pin(clear_after_footer(FooterOverlap::ReleasedQueue)).await;
    }

    #[test]
    fn direct_relay_clear_settles_the_answer_and_forgets_the_old_session_pg() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(|| {
                std::mem::forget(crate::config::session_hosts::force_for_test(
                    Some("test-node"),
                    &[],
                ))
            })
            .build()
            .unwrap()
            .block_on(clear_after_footer(FooterOverlap::Direct));
    }

    async fn clear_after_footer(overlap: FooterOverlap) {
        use super::super::super::intake_gate::busy_inject::payload_tests::AcpSink;
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        use crate::services::discord::agy_delivery::{
            DONE_FOOTER, Plan, QueueEvidence, recorded_resume_selector,
        };
        use crate::services::discord::{
            adk_session::build_adk_session_key,
            commands::clear_channel_session_state,
            host_defer_gate::tests::{map_channel, postgres},
            mailbox_try_start_turn,
        };
        use crate::services::session_host::thread_host::DIRECT_FOR_TEST;

        struct Paused<'a> {
            permit: tokio::sync::Semaphore,
            entered: tokio::sync::Notify,
            pool: &'a sqlx::PgPool,
            token_hash: &'a str,
            released_queue: Option<AgyProjection>,
        }
        impl Projection for Paused<'_> {
            async fn apply(&self, lease: TurnLease, effect: Effect) -> Result<(), String> {
                if let Effect::SettleSession(execution, _) = effect {
                    if self.released_queue.is_none() {
                        self.entered.notify_one();
                        self.permit.acquire().await.unwrap().forget();
                    }
                    lease
                        .settle_session(
                            self.pool,
                            self.token_hash,
                            execution,
                            Some(crate::db::turns::TurnTokenUsage {
                                input_tokens: 12,
                                ..Default::default()
                            }),
                        )
                        .await?;
                } else if let Some(projection) = &self.released_queue {
                    projection.apply(lease, effect).await?;
                }
                Ok(())
            }

            async fn wake_queue(&self, lease: TurnLease) -> Result<QueueEvidence, String> {
                if let Some(projection) = &self.released_queue {
                    self.entered.notify_one();
                    self.permit.acquire().await.unwrap().forget();
                    return projection.wake_queue(lease).await;
                }
                Ok(QueueEvidence::CheckedEmpty)
            }
        }

        {
            let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let (db, pool) = postgres().await;
            let channel = ChannelId::new(833_900_001);
            let direct = matches!(overlap, FooterOverlap::Direct);
            if direct {
                DIRECT_FOR_TEST.lock().unwrap().insert(channel.get());
            }
            let hosts = [(channel.get(), "test-node")];
            let _hosts = crate::config::session_hosts::force_for_test(
                Some("test-node"),
                if direct { &[] } else { &hosts },
            );
            let provider = ProviderKind::Antigravity;
            let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(
                Some(pool.clone()),
            );
            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
            map_channel(&shared, channel, "clear-after-agy-footer").await;
            let key = build_adk_session_key(&shared, channel, &provider, None)
                .await
                .unwrap();
            let owner =
                crate::services::turn_host::expected_owner(&provider, channel.get(), Some(&key))
                    .unwrap();
            let execution = uuid::Uuid::new_v4();
            let selector = uuid::Uuid::new_v4().to_string();
            let mut retired = test_support::record(
                &owner,
                &execution.simple().to_string(),
                HostedState::Retired,
            );
            retired.source_ref.initial_source = Some("previous-recorded-relay".into());
            retired.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
            retired.location.as_mut().unwrap().socket_addr =
                root.path().join("absent.sock").display().to_string();
            if direct {
                retired.state = HostedState::Bound;
                retired.direct = true;
                retired.location = None;
                retired.expected.as_mut().unwrap().root.pid = 2_000_000_000;
                retired.source_ref.initial_source = Some(format!(
                    "{execution}:{}",
                    root.path().join("exited-relay").display()
                ));
            }
            sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind,
                discord_token_hash, channel_id, hosted_execution, raw_provider_session_id, claude_session_id)
                VALUES ($1,'antigravity','idle','discord_channel',$2,$3,$4,$5,$5)")
                .bind(&key).bind(&shared.token_hash).bind(channel.to_string())
                .bind(sqlx::types::Json(&retired)).bind(&selector).execute(&pool).await.unwrap();
            let resume = || {
                recorded_resume_selector(
                    &pool,
                    &ProviderKind::Antigravity,
                    (root.path(), &shared.token_hash),
                    (channel.get(), Some(key.as_str())),
                )
            };
            assert_eq!(resume().await.as_deref(), Some(selector.as_str()));

            let (releases, released_queue) = match overlap {
                FooterOverlap::Direct => (true, false),
                FooterOverlap::Settlement { releases } => (releases, false),
                FooterOverlap::ReleasedQueue => (true, true),
                other => {
                    match other {
                        FooterOverlap::SlowReaction => {
                            Box::pin(clear_during_reaction(
                                &shared,
                                root.path(),
                                channel,
                                execution,
                                &key,
                            ))
                            .await
                        }
                        FooterOverlap::ActiveCancel
                        | FooterOverlap::ActiveDiscarded
                        | FooterOverlap::CompletedBeforeClear => {
                            Box::pin(clear_active_prompt(
                                &shared,
                                root.path(),
                                channel,
                                execution,
                                &key,
                                matches!(other, FooterOverlap::CompletedBeforeClear),
                                matches!(other, FooterOverlap::ActiveCancel),
                            ))
                            .await
                        }
                        _ => unreachable!(),
                    }
                    pool.close().await;
                    db.drop().await;
                    return;
                }
            };
            let original = MessageId::new(if released_queue {
                833_900_000_000_101
            } else {
                101
            });
            let token = if released_queue {
                let (_, token) = start_queued(&shared, channel, &[original]).await;
                shared
                    .turn_view_reconciler
                    .record_test_reactions(offline_http());
                crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(
                    &shared,
                    root.path(),
                );
                Some(token)
            } else {
                None
            };
            let lease = TurnLease {
                key: TurnKey {
                    destination: channel.into(),
                    id: original.into(),
                    nonce: token
                        .as_ref()
                        .map(|token| token.turn_nonce().unwrap().parse().unwrap())
                        .unwrap_or_else(uuid::Uuid::new_v4),
                },
                revision: NonZeroU64::MIN,
            };
            let gate = ownership::gate(provider.as_str());
            let epoch = gate.acquired();
            let wire = AcpSink::default();
            let leases = ChannelLeases::from_shared(shared.clone());
            let projection = Paused {
                permit: tokio::sync::Semaphore::new(0),
                entered: tokio::sync::Notify::new(),
                pool: &pool,
                token_hash: &shared.token_hash,
                released_queue: released_queue.then(|| AgyProjection(shared.clone())),
            };
            let plan = Plan::sealed_answer_for_test(root.path(), lease, execution, "posted");
            let finish = finish_recorded(
                root.path(),
                &gate,
                epoch,
                &plan,
                &wire,
                &leases,
                &projection,
            );
            tokio::pin!(finish);
            tokio::select! {
                result = &mut finish => panic!("journal settled before barrier: {result:?}"),
                () = crate::test_support::wait::await_within(projection.entered.notified(), crate::test_support::wait::WAIT_CAP) => {}
            }
            if released_queue {
                assert_channel_free(&shared, channel, &[]).await;
                assert!(!token.as_ref().unwrap().cancelled.load(Ordering::Acquire));
                assert!(
                    unfinished(root.path(), channel.get())
                        .unwrap()
                        .iter()
                        .any(|turn| turn.execution == execution)
                );
            }
            assert_eq!(wire.0.lock().unwrap().as_slice(), ["posted", DONE_FOOTER]);
            let http = offline_http();
            let clear = clear_channel_session_state(&http, &shared, &provider, channel, "!clear");
            tokio::pin!(clear);
            if releases {
                tokio::select! {
                    result = &mut clear => panic!("clear returned before settlement: {:?}", result.unwrap()),
                    () = tokio::time::sleep(adk_test_support::test_support::wait::WAIT_CAP) => panic!("clear did not start"),
                    () = async {
                        while crate::services::hosted_launch::clear_epoch::snapshot(provider.as_str(), &shared.token_hash, channel.get()).unchanged() {
                            tokio::task::yield_now().await;
                        }
                    } => {}
                }
                if released_queue {
                    tokio::select! {
                        result = &mut clear => panic!("clear did not wait for the released turn: {:?}", result.unwrap()),
                        () = tokio::time::sleep(Duration::from_millis(600)) => {}
                    }
                }
                projection.permit.add_permits(1);
                assert!(finish.await.unwrap());
                assert_eq!(clear.await.unwrap().reply(), "세션을 초기화했어요.");
                if let Some(token) = &token {
                    assert!(!token.cancelled.load(Ordering::Acquire));
                    assert!(unfinished(root.path(), channel.get()).unwrap().is_empty());
                    assert_eq!(wire.0.lock().unwrap().as_slice(), ["posted", DONE_FOOTER]);
                }
                assert_eq!(resume().await, None);
                let (status, tokens): (String, i64) =
                    sqlx::query_as("SELECT status, tokens FROM sessions WHERE session_key=$1")
                        .bind(&key)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                assert_eq!((status.as_str(), tokens), ("disconnected", 0));
                let next = MessageId::new(102);
                let start = || {
                    mailbox_try_start_turn(
                        &shared,
                        channel,
                        Arc::new(CancelToken::new()),
                        serenity::UserId::new(7),
                        next,
                    )
                };
                assert!(start().await);
                assert!(!start().await);
            } else {
                let mut held = pool.begin().await.unwrap();
                sqlx::query("LOCK TABLE sessions IN SHARE MODE")
                    .execute(&mut *held)
                    .await
                    .unwrap();
                projection.permit.add_permits(1);
                tokio::select! {
                    result = &mut finish => panic!("writer escaped held settlement: {result:?}"),
                    result = &mut clear => panic!("clear returned before deadline: {:?}", result.unwrap()),
                    () = async {
                        while crate::services::hosted_launch::clear_epoch::snapshot(provider.as_str(), &shared.token_hash, channel.get()).unchanged() {
                            tokio::task::yield_now().await;
                        }
                    } => {}
                }
                tokio::select! {
                    result = &mut finish => panic!("writer escaped held settlement: {result:?}"),
                    result = &mut clear => panic!("clear returned while the database is locked: {:?}", result.unwrap()),
                    reached = crate::test_support::wait::poll_within(
                        async || sqlx::query_scalar::<_, bool>(
                            "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE relation=to_regclass('sessions') AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))"
                        ).fetch_one(&pool).await.unwrap().then_some(()).ok_or_else(|| "settlement has not reached its database lock".to_owned()),
                        crate::test_support::wait::WAIT_CAP, "held settlement"
                    ) => reached.unwrap()
                }
                tokio::time::pause();
                tokio::time::advance(adk_runtime::services::discord_http::REQUEST_LIMIT).await;
                let report = clear.await.unwrap();
                tokio::time::resume();
                assert!(!report.confirmed());
                assert!(
                    report
                        .failed_writes()
                        .iter()
                        .any(|what| what == "agy_delivery_clear")
                );
                assert!(report.warning().is_some());
                held.rollback().await.unwrap();
                assert!(finish.await.unwrap());
            }
            DIRECT_FOR_TEST.lock().unwrap().remove(&channel.get());
            pool.close().await;
            db.drop().await;
        }
    }

    async fn clear_active_prompt(
        shared: &Arc<SharedData>,
        root: &std::path::Path,
        channel: ChannelId,
        execution: uuid::Uuid,
        key: &str,
        normal_first: bool,
        complete_joined: bool,
    ) {
        use super::super::super::intake_gate::busy_inject::payload_tests::AcpSink;
        use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
        use crate::services::agy_acp::relay::{
            Action, Controller, Direction, Header, Relay, output, steering_tests,
        };
        use crate::services::discord::agy_delivery::{
            Evidence, LiveReplay, LiveTransport, Piece, Post, Transport, record_custody_scan,
            recorded_resume_selector, recover_custody,
        };
        use crate::services::discord::{
            commands::clear_channel_session_state,
            turn_view_reconciler::{
                TurnViewIdentity, TurnViewTarget, note_intake_turn_started_current,
            },
        };
        use crate::services::session_host::HostRecovery;
        use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
        use serde_json::json;
        use std::process::Stdio;

        #[derive(Clone)]
        struct CheckedSink {
            wire: AcpSink,
            shared: Arc<SharedData>,
            original: MessageId,
        }

        impl Transport for CheckedSink {
            fn bot(&self) -> Option<NonZeroU64> {
                self.wire.bot()
            }

            async fn post(&self, channel: u64, piece: &Piece) -> Post {
                if piece.payload.starts_with("-# ⏹ 중단") {
                    let current = self
                        .shared
                        .mailbox(ChannelId::new(channel))
                        .snapshot()
                        .await;
                    assert_eq!(current.active_user_message_id, Some(self.original));
                }
                self.wire.post(channel, piece).await
            }

            async fn history_before(
                &self,
                channel: u64,
                before: Option<NonZeroU64>,
            ) -> Result<Vec<Evidence>, String> {
                self.wire.history_before(channel, before).await
            }

            async fn check_history_access(&self, channel: u64) -> Result<(), String> {
                self.wire.check_history_access(channel).await
            }
        }

        impl LiveTransport for CheckedSink {
            async fn activity(
                &self,
                channel: u64,
                id: NonZeroU64,
            ) -> Result<Option<Evidence>, String> {
                self.wire.activity(channel, id).await
            }

            async fn edit_activity(
                &self,
                channel: u64,
                id: NonZeroU64,
                previous: &Piece,
                next: &Piece,
            ) -> Post {
                self.wire.edit_activity(channel, id, previous, next).await
            }
        }

        let original = MessageId::new(833_900_000_000_101);
        let joined = MessageId::new(original.get() + 1);
        let (_, token) = start_queued(shared, channel, &[original]).await;
        let pool = shared.pg_pool.as_ref().unwrap();
        let turn = TurnKey {
            destination: channel.into(),
            id: original.into(),
            nonce: token.turn_nonce().unwrap().parse().unwrap(),
        };
        sqlx::query("UPDATE sessions SET status='turn_active', active_turn_nonce=$1, instance_id='test-node' WHERE session_key=$2")
            .bind(turn.nonce.to_string()).bind(key).execute(pool).await.unwrap();
        let gate = ownership::gate(shared.provider.as_str());
        let epoch = gate.acquired();
        let _enabled = steering_tests::enable();
        let dir = root.join("active-clear-relay");
        let mut header = Header::new(channel.get(), execution, "fixture".into());
        header.owner_node = Some("test-node".into());
        let relay = Relay::create(&dir, header.clone()).unwrap();
        LiveReplay::reserve_for_test(
            root,
            &gate,
            epoch,
            TurnLease {
                key: turn,
                revision: NonZeroU64::MIN,
            },
            (execution, &[], None),
        );
        record_custody_scan(root, [channel.get()]);
        let partial = json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":execution,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"partial answer"}}}});
        let steer = json!({"jsonrpc":"2.0","id":2,"result":{"stopReason":if complete_joined {"end_turn"} else {"cancelled"}}});
        let terminal = json!({"jsonrpc":"2.0","id":1,"result":{"stopReason":if normal_first {"end_turn"} else {"cancelled"}}});
        let script = r#"while IFS= read -r frame; do
            case "$frame" in
                *'"method":"session/cancel"'*) printf '%s
' "$3"; break;;
                *'joined input'*) printf '%s
' "$2"; if [ "$4" = "yes" ]; then printf '%s
' "$3"; break; fi;;
                *'"method":"session/prompt"'*) printf '%s
' "$1";;
            esac
        done"#;
        let child = tokio::process::Command::new("/bin/sh")
            .args([
                "-c",
                script,
                "fixture",
                &partial.to_string(),
                &steer.to_string(),
                &terminal.to_string(),
                if normal_first { "yes" } else { "no" },
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let released = steering_tests::controller_released(&relay);
        let running = tokio::spawn(relay.run(child));
        let mut controller = Controller::attach(&dir, &header).await.unwrap();
        let cause = controller
            .intent(output::prompt_intent(turn))
            .await
            .unwrap()
            .start;
        let prompt = json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{
            "sessionId":execution,"prompt":[{"type":"text","text":"original input"}]}});
        controller
            .accept(Action {
                key: output::prompt_action(turn),
                cause,
                members: Vec::new(),
                direction: Direction::Request,
                rpc_id: Some(1.into()),
                raw: format!(
                    "{prompt}
"
                )
                .into_bytes(),
            })
            .await
            .unwrap();
        poll_within(
            async || {
                output::recorded_prompt(&dir, &header, turn)
                    .unwrap()
                    .filter(|prompt| !prompt.output.body.is_empty())
                    .map(drop)
                    .ok_or_else(|| "partial answer is not recorded".to_owned())
            },
            WAIT_CAP,
            "recorded partial answer",
        )
        .await
        .unwrap();
        drop(controller);
        let http = offline_http();
        shared
            .turn_view_reconciler
            .record_test_reactions(http.clone());
        crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(shared, root);
        assert!(
            note_intake_turn_started_current(shared, channel, original, "active clear fixture")
                .await
        );
        let wire = AcpSink::default();
        let checked = CheckedSink {
            wire: wire.clone(),
            shared: shared.clone(),
            original,
        };
        let projection = AgyProjection(shared.clone());
        let leases = ChannelLeases::from_shared(shared.clone());
        let recovery = Box::pin(recover_custody(
            root,
            channel.get(),
            (
                &dir,
                &header,
                Some(HostRecovery::SameExecution),
                Some(&token),
            ),
            &gate,
            &checked,
            &leases,
            &projection,
        ));
        let finish = async {
            released.await;
            assert!(
                recovery.await.unwrap(),
                "active agy recovery ended without settling the turn"
            );
        };
        let join = async {
            let seat = poll_within(
                async || active(channel.get()).ok_or_else(|| "agy steering unavailable".to_owned()),
                WAIT_CAP,
                "active agy prompt",
            )
            .await
            .unwrap();
            let target = (channel.get(), seat.as_ref());
            assert_eq!(
                offer_seat(shared, target, pool, joined.get(), "joined input".into()).await,
                SteeringOffer::Joined
            );
            shared
                .turn_view_reconciler
                .note_confirmed_injection(
                    shared,
                    &shared.provider,
                    TurnViewTarget::intake_user_message(channel, joined),
                    TurnViewIdentity::IntakeShared,
                )
                .await;
            assert!(
                shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| op.target.message_id == original && op.emoji == '⏳' && op.add)
            );
            assert!(
                shared
                    .turn_view_reconciler
                    .ops()
                    .iter()
                    .any(|op| op.target.message_id == joined && op.emoji == '➕' && op.add)
            );
        };
        let clear =
            || clear_channel_session_state(&http, shared, &shared.provider, channel, "!clear");
        let cleared = if normal_first {
            await_within(Box::pin(async { tokio::join!(finish, join) }), WAIT_CAP).await;
            assert!(
                crate::services::agy_acp::steering::members(pool, turn, execution)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let visible = || {
                let ops = shared.turn_view_reconciler.ops();
                let mark = |message, emoji| {
                    ops.iter()
                        .rev()
                        .find(|op| op.target.message_id == message && op.emoji == emoji)
                        .is_some_and(|op| op.add)
                };
                mark(original, '✅') && mark(joined, '➕')
            };
            poll_within(
                async || {
                    visible().then_some(()).ok_or_else(|| {
                        "normal marker or unfinished joined marker missing".to_owned()
                    })
                },
                WAIT_CAP,
                "ordinary settlement before clear",
            )
            .await
            .unwrap();
            clear().await.unwrap()
        } else {
            let ((), cleared) = await_within(
                Box::pin(async {
                    tokio::join!(finish, async {
                        join.await;
                        clear().await.unwrap()
                    })
                }),
                WAIT_CAP,
            )
            .await;
            cleared
        };
        assert_eq!(cleared.reply(), "세션을 초기화했어요.");
        await_within(running, WAIT_CAP).await.unwrap().unwrap();
        if complete_joined {
            steering_tests::assert_steered(&dir, &header, turn, joined.get());
        }
        assert!(matches!(
            output::recorded_prompt(&dir, &header, turn)
                .unwrap()
                .unwrap()
                .terminal,
            Some((
                _,
                output::RecordedTerminal::Stop(reason)
            )) if reason == if normal_first { output::StopReason::EndTurn } else { output::StopReason::Cancelled }
        ));
        {
            let posted = wire.0.lock().unwrap();
            assert_eq!(
                posted
                    .iter()
                    .filter(|message| message.starts_with("-# ⏹ 중단"))
                    .count(),
                if normal_first { 0 } else { 1 }
            );
            assert!(posted.iter().all(|message| !message.contains("⚠️ 오류")));
        }
        poll_within(
            async || {
                let ops = shared.turn_view_reconciler.ops();
                let latest = |id, emoji| {
                    ops.iter()
                        .rev()
                        .find(|op| op.target.message_id == id && op.emoji == emoji)
                        .map(|op| op.add)
                };
                let stopped = if normal_first {
                    latest(original, '✅') == Some(true) && latest(joined, '➕') == Some(false)
                } else {
                    ['⏳', '➕']
                        .into_iter()
                        .all(|emoji| latest(original, emoji) == Some(false))
                        && latest(joined, '➕') == Some(false)
                        && (!complete_joined || latest(joined, '⏳') == Some(false))
                };
                stopped
                    .then_some(())
                    .ok_or_else(|| format!("remaining progress marks {ops:?}"))
            },
            WAIT_CAP,
            "stopped progress marks",
        )
        .await
        .unwrap();
        assert_channel_free(shared, channel, &[]).await;
        assert!(unfinished(root, channel.get()).unwrap().is_empty());
        let row = (channel.get(), Some(key));
        let place = (root, shared.token_hash.as_str());
        let selector = recorded_resume_selector(pool, &shared.provider, place, row);
        assert_eq!(selector.await, None);
        let next = MessageId::new(joined.get() + 1);
        let (state, next_token) = start_queued(shared, channel, &[next]).await;
        let next = TurnKey {
            destination: channel.into(),
            id: next.into(),
            nonce: next_token.turn_nonce().unwrap().parse().unwrap(),
        };
        await_within(
            Box::pin(deliver_fresh_prompt(
                root,
                next,
                uuid::Uuid::new_v4(),
                &state.user_text,
                &wire,
                &projection,
            )),
            WAIT_CAP,
        )
        .await;
        assert_eq!(
            wire.0
                .lock()
                .unwrap()
                .iter()
                .filter(|message| message.as_str() == "fresh answer")
                .count(),
            1
        );
        assert!(!next_token.cancelled.load(Ordering::Acquire));
        assert_channel_free(shared, channel, &[]).await;
    }

    async fn clear_during_reaction(
        shared: &Arc<SharedData>,
        root: &std::path::Path,
        channel: ChannelId,
        execution: uuid::Uuid,
        key: &str,
    ) {
        use super::super::super::intake_gate::busy_inject::payload_tests::AcpSink;
        use crate::services::discord::agy_delivery::{
            DONE_FOOTER, Plan, record_custody_scan, recorded_resume_selector,
        };
        use crate::services::discord::{commands::clear_channel_session_state, mailbox_snapshot};
        use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
        use tokio::sync::Notify;

        let original = MessageId::new(833_900_000_000_101);
        let (_, token) = start_queued(shared, channel, &[original]).await;
        let entered = Arc::new(Notify::new());
        let respond = Arc::new(Notify::new());
        let app = axum::Router::new().fallback({
            let (entered, respond) = (entered.clone(), respond.clone());
            move |method: axum::http::Method, uri: axum::http::Uri| {
                let (entered, respond) = (entered.clone(), respond.clone());
                async move {
                    if method == axum::http::Method::PUT
                        && uri.path().contains(&original.to_string())
                    {
                        entered.notify_one();
                        respond.notified().await;
                    }
                    axum::http::StatusCode::NO_CONTENT
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("fixture")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        shared
            .turn_view_reconciler
            .use_test_reaction_http(http.clone());
        crate::services::discord::turn_finalizer::native_prepare::fixtures::activate(shared, root);
        record_custody_scan(root, [channel.get()]);
        let gate = ownership::gate(shared.provider.as_str());
        let epoch = gate.acquired();
        let wire = AcpSink::default();
        let leases = ChannelLeases::from_shared(shared.clone());
        let projection = AgyProjection(shared.clone());
        let lease = TurnLease {
            key: TurnKey {
                destination: channel.into(),
                id: original.into(),
                nonce: token.turn_nonce().unwrap().parse().unwrap(),
            },
            revision: NonZeroU64::MIN,
        };
        let plan = Plan::sealed_answer_for_test(root, lease, execution, "posted");
        let finish = finish_recorded(root, &gate, epoch, &plan, &wire, &leases, &projection);
        let clear = async {
            entered.notified().await;
            assert_eq!(wire.0.lock().unwrap().as_slice(), ["posted", DONE_FOOTER]);
            poll_within(
                async || {
                    mailbox_snapshot(shared, channel)
                        .await
                        .cancel_token
                        .is_none()
                        .then_some(())
                        .ok_or_else(|| "mailbox still active".to_owned())
                },
                WAIT_CAP,
                "posted turn release",
            )
            .await
            .unwrap();
            let result =
                clear_channel_session_state(&http, shared, &shared.provider, channel, "!clear")
                    .await
                    .unwrap();
            assert_eq!(result.reply(), "세션을 초기화했어요.");
        };
        await_within(
            Box::pin(async {
                let (finished, ()) = tokio::join!(finish, clear);
                assert!(finished.unwrap());
            }),
            WAIT_CAP,
        )
        .await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(4)).await;
        tokio::time::resume();
        respond.notify_one();

        let next = MessageId::new(original.get() + 1);
        let (state, token) = start_queued(shared, channel, &[next]).await;
        let selector = recorded_resume_selector(
            shared.pg_pool.as_ref().unwrap(),
            &shared.provider,
            (root, &shared.token_hash),
            (channel.get(), Some(key)),
        )
        .await;
        assert_eq!(selector, None);
        let turn = TurnKey {
            destination: channel.into(),
            id: next.into(),
            nonce: token.turn_nonce().unwrap().parse().unwrap(),
        };
        let fresh = uuid::Uuid::new_v4();
        await_within(
            Box::pin(deliver_fresh_prompt(
                root,
                turn,
                fresh,
                &state.user_text,
                &wire,
                &projection,
            )),
            WAIT_CAP,
        )
        .await;
        assert_eq!(
            wire.0.lock().unwrap().as_slice(),
            ["posted", DONE_FOOTER, "fresh answer", "-# ✅ · agy-fixture"]
        );
        server.abort();
    }

    async fn send_fresh_prompt(
        root: &std::path::Path,
        turn: TurnKey,
        fresh: uuid::Uuid,
        text: &str,
    ) -> (PathBuf, crate::services::agy_acp::relay::Header) {
        use super::super::super::intake_gate::busy_inject::payload_tests::acp_child;
        use crate::services::agy_acp::relay::{
            Action, Controller, Direction, Header, Relay, output,
        };
        use serde_json::json;

        let dir = root.join(format!("r{:x}", fresh.as_u64_pair().0));
        let header = Header::new(turn.destination.get(), fresh, "fixture".into());
        let relay = Relay::create(&dir, header.clone()).unwrap();
        let child = acp_child(fresh, &["fresh answer"], &root.join("acp-received"));
        let running = tokio::spawn(relay.run(child));
        let mut controller = Controller::attach(&dir, &header).await.unwrap();
        let cause = controller
            .intent(output::prompt_intent(turn))
            .await
            .unwrap()
            .start;
        let prompt = json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{
            "sessionId":fresh,"prompt":[{"type":"text","text":text}]}});
        controller
            .accept(Action {
                key: output::prompt_action(turn),
                cause,
                members: Vec::new(),
                direction: Direction::Request,
                rpc_id: Some(1.into()),
                raw: format!("{prompt}\n").into_bytes(),
            })
            .await
            .unwrap();
        let cause = controller
            .intent(json!({"kind":"complete_fixture"}))
            .await
            .unwrap()
            .start;
        let done = json!({"jsonrpc":"2.0","method":"fixture/complete"});
        if let Err(error) = controller
            .accept(Action {
                key: "fixture-complete".into(),
                cause,
                members: Vec::new(),
                direction: Direction::Notification,
                rpc_id: None,
                raw: format!("{done}\n").into_bytes(),
            })
            .await
        {
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        }
        running.await.unwrap().unwrap();
        (dir, header)
    }

    async fn deliver_fresh_prompt(
        root: &std::path::Path,
        turn: TurnKey,
        fresh: uuid::Uuid,
        text: &str,
        wire: &super::super::super::intake_gate::busy_inject::payload_tests::AcpSink,
        projection: &AgyProjection,
    ) {
        use crate::services::discord::agy_delivery::{LiveReplay, recover_custody};
        use crate::services::session_host::HostRecovery;

        let gate = ownership::gate(projection.0.provider.as_str());
        let channel = turn.destination.get();
        let lease = TurnLease {
            key: turn,
            revision: NonZeroU64::MIN,
        };
        LiveReplay::reserve_for_test(
            root,
            &gate,
            gate.current().epoch().unwrap(),
            lease,
            (fresh, &[], None),
        );
        let (dir, header) = send_fresh_prompt(root, turn, fresh, text).await;
        let leases = ChannelLeases::from_shared(projection.0.clone());
        for _ in 0..2 {
            assert!(
                recover_custody(
                    root,
                    channel,
                    (&dir, &header, Some(HostRecovery::Gone), None),
                    &gate,
                    wire,
                    &leases,
                    projection
                )
                .await
                .unwrap()
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn restored_input_cleared_without_an_answer_is_reported_and_frees_the_channel() {
        use crate::services::discord::agy_delivery::{
            LiveReplay, close_for_clear, record_custody_scan,
        };
        use crate::services::tui_o::store::agy_delivery::running_input;
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let (channel, message) = (ChannelId::new(833_900_601), MessageId::new(833_900_611));
        let gate = Arc::new(OwnershipGate::default());
        let epoch = gate.acquired();
        let execution = uuid::Uuid::new_v4();
        let lease = TurnLease {
            key: TurnKey {
                destination: channel.into(),
                id: message.into(),
                nonce: uuid::Uuid::new_v4(),
            },
            revision: NonZeroU64::MIN,
        };
        let origins = ["G-cleared".to_string()];
        let recorded = (execution, origins.as_slice(), None);
        LiveReplay::reserve_for_test(root.path(), &gate, epoch, lease, recorded);
        let running = || running_input(root.path(), channel.get(), "G-cleared").unwrap();
        assert_eq!(running(), Some(message.into()));
        close_for_clear(root.path(), &gate, epoch, channel.get(), execution)
            .await
            .unwrap();
        assert_eq!(running(), None);
        record_custody_scan(root.path(), [channel.get()]);
        let (outcome, notices) = reenter(
            &shared,
            root.path(),
            &gate,
            (channel, message),
            channel.get(),
        )
        .await;
        assert_eq!(outcome, IntakeExecution::ConsumedProtected);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("다시 보내 주세요"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unsent_silent_discord_turn_releases_the_next_queued_input() {
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Antigravity;
        let channel = ChannelId::new(833_900_710);
        let inputs = [833_900_811, 833_900_812].map(MessageId::new);
        let (mut state, cancel) = start_queued(&shared, channel, &inputs).await;
        state.silent_turn = true;
        let (mut kicks, _hook) = kicks_at(channel);
        let result = Start::Discord
            .unsettled(&offline_http(), &shared, &state, &cancel, "unsent".into())
            .await;
        assert!(result.is_err());
        tokio::time::timeout(Duration::from_secs(1), kicks.recv())
            .await
            .unwrap();
        assert_eq!(owned_inputs(&shared, channel).await, [inputs[1].get()]);
        let (next, result) = super::super::OwnerTurn::claimed_for_test(&shared, channel).await;
        assert_eq!(next.front().1.message_id, inputs[1].get());
        next.settle(OwnedEnd::HandOff).await;
        assert!(result.await.unwrap().is_ok());
    }

    #[derive(Clone, Copy, Debug)]
    enum FailedStage {
        SameInputCustody,
        PoolMissing,
        GatewayLost,
        PlacementRefused,
    }

    #[tokio::test(flavor = "current_thread")]
    async fn agy_start_failure_at_any_stage_frees_the_channel_and_queue_pg() {
        use FailedStage::{GatewayLost, PlacementRefused, PoolMissing, SameInputCustody};
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        for (index, stage) in [SameInputCustody, PoolMissing, GatewayLost, PlacementRefused]
            .into_iter()
            .enumerate()
        {
            for headless in [false, true] {
                let channel = ChannelId::new(833_900_700 + 2 * index as u64 + u64::from(headless));
                failed_start(root.path(), &pool, channel, stage, headless).await;
            }
        }
        pool.close().await;
        db.drop().await;
    }

    async fn failed_start(
        root: &std::path::Path,
        pool: &sqlx::PgPool,
        channel: ChannelId,
        stage: FailedStage,
        headless: bool,
    ) {
        use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
        use crate::db::dispatched_sessions::hosted_execution::test_support;
        use crate::services::agy_acp::{plan::RecordedStdio, relay::launch::RelayLaunch};
        use crate::services::discord::agy_delivery::LiveReplay;
        let storage = (!matches!(stage, FailedStage::PoolMissing)).then(|| pool.clone());
        let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(storage);
        let runtime = Arc::get_mut(&mut shared).unwrap();
        runtime.provider = ProviderKind::Antigravity;
        runtime.router_ports.owner_wake = |_, _| {};
        let http = offline_http();
        shared
            .turn_view_reconciler
            .record_test_reactions(http.clone());
        let gate = Arc::new(OwnershipGate::default());
        let epoch = gate.acquired();
        let inputs = [833_900_801, 833_900_802].map(MessageId::new);
        let (state, cancel, input_owner) = claimed_queued(&shared, channel, &inputs).await;
        let lease = TurnLease {
            key: TurnKey {
                destination: channel.into(),
                id: inputs[0].into(),
                nonce: cancel.turn_nonce().unwrap().parse().unwrap(),
            },
            revision: NonZeroU64::MIN,
        };
        if matches!(stage, FailedStage::SameInputCustody) {
            let mut interrupted = lease;
            interrupted.key.nonce = uuid::Uuid::new_v4();
            let execution = uuid::Uuid::new_v4();
            LiveReplay::reserve_for_test(root, &gate, epoch, interrupted, (execution, &[], None));
        }
        let placed = match stage {
            FailedStage::PlacementRefused => channel.get() + 100,
            _ => channel.get(),
        };
        let mut owner = test_support::owner(&placed.to_string());
        owner.provider = "antigravity".into();
        owner.runtime_root = root.display().to_string();
        let launch = RelayLaunch::prepare(
            &root.join("ar"),
            RecordedStdio {
                logical_channel: placed,
                core: Some(crate::services::agy_acp::plan::RelayCore {
                    endpoint: crate::services::hosted_launch::HostedLaunchEndpoint {
                        execution_node: owner.owner_node.clone(),
                        config_key: "hosted.default".into(),
                        socket_addr: root.join("absent-hosted.sock").display().to_string(),
                        session_name: "agentdesk".into(),
                    },
                    witness: crate::services::session_host::ServerWitness::for_test(1),
                }),
                owner,
                identity: SessionIdentityKind::DiscordChannel,
                execution_nonce: uuid::Uuid::new_v4(),
            },
            &crate::services::agy_acp::lifecycle_tests::fake_launch(root, "pending"),
            "fixture".into(),
            std::path::Path::new("/bin/false"),
        )
        .unwrap();
        let request = crate::services::discord::agy_delivery::for_discord_turn(
            (ProviderKind::Antigravity, Some(channel.get())),
            state.user_text.clone(),
            None,
            ToolPolicy::default(),
            Default::default(),
            root.into(),
            Duration::from_secs(1),
        )
        .unwrap();
        let handoff = Handoff {
            candidate: Candidate {
                restart: RestartHold::new(&shared),
                planned_resume: None,
                channel: ReadyChannel {
                    root: root.to_owned(),
                    gate: gate.clone(),
                    epoch: NonZeroU64::new(epoch).unwrap(),
                    target: agy_target(channel),
                },
                destination: channel,
                message: inputs[0],
            },
            transcript: TranscriptSource {
                session_key: "agy-failed-start".into(),
                logical_channel: channel.get(),
                channel_name: None,
                dispatch_id: None,
                user_text: state.user_text.clone(),
                started_at: state.started_at.clone(),
                default_usage_profile: request.auth_overlay.is_default(),
                channel_context: true,
                prompt_context: None,
            },
            state: Box::new(state),
            port: GatewayPort::new(http.clone(), 9),
            http,
            placement: Placement::for_test(Arc::new(launch)),
            request,
            cancel,
            lease,
            origin: None,
            inputs: Vec::new(),
        };
        if matches!(stage, FailedStage::GatewayLost) {
            gate.lost();
        }
        let mut typing = shared.recorded_prompt_ends.subscribe();
        let actor = shared.clone();
        let restarting = shared.clone();
        let restart_queue = tokio::spawn(async move {
            let lifecycle = &restarting.restart.intake_worker_lifecycle;
            lifecycle.wait_until_drained().await;
            owned_inputs(&restarting, channel)
                .await
                .into_iter()
                .map(MessageId::new)
                .collect::<Vec<_>>()
        });
        if headless {
            let result = Start::headless(move |entry| async move {
                Box::pin(handoff.run(actor, entry, Some(input_owner))).await
            })
            .await;
            assert!(result.is_err(), "{stage:?}");
        } else {
            let _ = Start::intake(true, move |entry| async move {
                Box::pin(handoff.run(actor, entry, Some(input_owner))).await
            })
            .await;
        }
        let waiting = &inputs[..];
        let saved = tokio::time::timeout(Duration::from_secs(5), restart_queue)
            .await
            .expect("a settled start releases the restart")
            .unwrap();
        assert_eq!(saved, waiting, "a restart during {stage:?} loses the input");
        assert_channel_free(&shared, channel, waiting).await;
        assert!(
            std::iter::from_fn(|| typing.try_recv().ok()).any(|ended| ended == lease.key),
            "typing continues after {stage:?}"
        );
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_request(|slot| {
                let owner = slot.as_mut().unwrap();
                if let Some(due) = owner.deadline_due() {
                    owner.tick(due)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        for expected in waiting {
            let (owner, result) = super::super::OwnerTurn::claimed_for_test(&shared, channel).await;
            assert_eq!(owner.front().1.message_id, expected.get(), "{stage:?}");
            owner.settle(OwnedEnd::HandOff).await;
            assert!(result.await.unwrap().is_ok(), "{stage:?}");
        }
    }
}
