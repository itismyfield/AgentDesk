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
    intake_turn::race_loss::ChannelInput,
    intake_turn::replay_start::{
        OwnedEnd, SetupError, TRANSITION_BUSY, pending_setup, settle_owner_setup,
    },
};
use crate::services::agy_acp::{
    ProviderTurnRequest, ToolPolicy,
    dialect::Dialect,
    recorded_steering::{SteeringOffer, prior_offer},
};
pub use crate::services::chat::agy_delivery::projection::AgyProjection;
use crate::services::chat::agy_delivery::{
    LatePort, autonomous, projection::execution_of, recovery_ports::ChannelLeases,
};
#[cfg(unix)]
use crate::services::chat::official_range;
#[cfg(unix)]
use crate::services::chat::session_termination::restart_recovery::select;
use crate::services::chat::session_transition::UnplacedLease;
use crate::services::chat::shared_state::ReplayIo;
use crate::services::cluster::intake_router_hook::owner_record::output::{self, Origin, Scope};
use crate::services::provider_cli::ProviderExecutionContext;
use crate::services::session_host::terminal_choice::switch_resume;
use crate::services::turn_host::{TurnHost, recorded_seat};
use crate::services::{
    chat::agy_delivery::{
        ApprovedTurn, Effect, Placement, ProduceFailure, Projection, PromptHandedOff, SettledInput,
        TranscriptSource, TurnLease, finish_live_recorded, number_conversation, open_recorded,
        pending_for, prepare_recorded, produce_recorded, settled_input,
    },
    tui_o::store::agy_delivery::TurnKey,
};

use super::recorded_admission::{ReadyChannel, ready_channel, selected};
use crate::services::tui_o::ownership::OwnershipGate;
pub fn expects_recorded_writer(
    provider: &ProviderKind,
    channel: ChannelId,
    logical: ChannelId,
) -> bool {
    selected(provider, channel)
        && recorded_seat(channel.get(), logical.get(), provider.as_str()).is_some()
}

pub fn admission(
    shared: &SharedData,
    provider: &ProviderKind,
    logical: ChannelId,
    turn: (ChannelId, MessageId),
) -> Option<bool> {
    expects_recorded_writer(provider, turn.0, logical)
        .then(|| ready_candidate(shared, provider, turn.0).is_some())
}

pub struct RestartHold {
    shared: Arc<SharedData>,
    held: AtomicBool,
}

impl RestartHold {
    pub fn new(shared: &Arc<SharedData>) -> Arc<Self> {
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
pub struct Candidate {
    pub lane_review: Option<bool>,
    pub restart: Arc<RestartHold>,
    pub planned_resume: Option<bool>,
    pub channel: ReadyChannel,
    pub destination: ChannelId,
    pub message: MessageId,
}

pub fn agy_recorded_input_readiness(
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

pub fn candidate(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (destination, message): (ChannelId, MessageId),
) -> Option<Candidate> {
    let restart = RestartHold::new(shared);
    let channel = ready_candidate(shared, provider, destination)?;
    Some(Candidate {
        lane_review: None,
        restart,
        planned_resume: None,
        channel,
        destination,
        message,
    })
}

pub struct Input<'a> {
    pub resident: Option<&'a crate::db::dispatched_sessions::hosted_execution::HostedExecution>,
    pub prompt: &'a str,
    pub system: &'a str,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub fast: Option<bool>,
    pub compact_token_limit: Option<u64>,
    pub cwd: &'a str,
    pub allowed_tools: &'a [String],
    pub cancel: &'a Arc<CancelToken>,
    pub context: &'a ProviderExecutionContext,
}

pub struct Handoff<P> {
    pub candidate: Candidate,
    pub state: Box<ExecutionContext>,
    pub replay: ReplayIo,
    pub placement: Placement,
    pub request: ProviderTurnRequest,
    pub cancel: Arc<CancelToken>,
    pub lease: TurnLease,
    pub port: P,
    pub origin: Option<Origin>,
    pub inputs: Vec<String>,
    pub transcript: TranscriptSource,
}

fn add_official_settings(
    request: &mut ProviderTurnRequest,
    channel: u64,
    compact_token_limit: Option<u64>,
    lane_review: Option<bool>,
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
                let account = request.auth_overlay.cswap_account.as_deref();
                claude::tui_session_launch::official_code_mode(channel, place, resume, account)
            });
        }
        ProviderKind::Codex => {
            let overlay = &request.auth_overlay;
            let lane = lane_review.map(|review| (request.working_directory.as_path(), review));
            request.env = codex::tui_session_launch::official_env(
                overlay,
                channel,
                compact_token_limit,
                lane,
            )?;
        }
        _ => {}
    }
    if request.provider != ProviderKind::Codex {
        use crate::services::provider::restart_report_env::{
            RESTART_REPORT_CHANNEL_ENV as CHANNEL, RESTART_REPORT_PROVIDER_ENV as PROVIDER,
        };
        request.env.push((CHANNEL.into(), channel.to_string()));
        request
            .env
            .push((PROVIDER.into(), request.provider.as_str().into()));
    }
    Ok(())
}

impl Candidate {
    pub async fn prompt_selector(
        &mut self,
        shared: &SharedData,
        session_key: Option<&str>,
        known: bool,
    ) -> Option<String> {
        let selector = crate::services::chat::agy_delivery::recorded_resume_selector(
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

    pub fn stamp_target(&self, state: &mut ExecutionContext) {
        if state.agy_imessage_source_sha256.is_none() && state.channel_id == self.destination.get()
        {
            state.logical_channel_id = Some(self.channel.target.logical_channel());
        }
    }

    pub async fn prepare<P: LatePort, F: Future<Output = Result<P, String>> + Send>(
        &self,
        (connect, replay): (impl FnOnce(Scope) -> F + Send, ReplayIo),
        shared: &Arc<SharedData>,
        state: &ExecutionContext,
        input: Input<'_>,
    ) -> Result<(Handoff<P>, TurnHost), SetupError> {
        let provider = shared.provider.clone();
        let channel = self.destination.get();
        if let Some(claim) = crate::services::imsg_reply::agy_input::claimed() {
            let changed: Vec<_> = [
                ("input", !super::agy_claim::matches(state, &claim)),
                (
                    "generation",
                    claim.selection.generation != self.channel.epoch,
                ),
                ("root", claim.selection.root != self.channel.root),
            ]
            .into_iter()
            .filter_map(|(name, differs)| differs.then_some(name))
            .collect();
            if !changed.is_empty() {
                let changed = changed.join(", ");
                return Err(
                    format!("agy iMessage custody changed before handoff: {changed}").into(),
                );
            }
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
        let owner = provider.clone();
        let (admitted, input_settled) = tokio::task::spawn_blocking(move || {
            let unreadable = |error| {
                tracing::warn!(channel, ?error, "agy delivery journal read failed");
                std::io::Error::other("agy delivery journal unavailable")
            };
            let settled = pending_for(&root, channel, owner.as_str(), false)
                .map_err(unreadable)?
                .is_empty();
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
        match prior_offer(
            pool,
            channel,
            message.get(),
            shared.provider.clone(),
            crate::services::chat::runtime_store::dispatched::record_joined,
        )
        .await
        {
            SteeringOffer::Joined => {
                return Err(SetupError::AlreadySettled(SettledInput::Reported));
            }
            SteeringOffer::Held => return Err(SetupError::PreviousTurnOpen),
            SteeringOffer::Queue => {}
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
        let compact_percent = crate::services::chat::adk_session::compact_percent(Some(pool))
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
        let lane_review = self.lane_review;
        let request = tokio::task::spawn_blocking(move || {
            crate::services::platform::with_provider_execution_context(build_context, || {
                let mut request = crate::services::chat::agy_delivery::for_discord_turn(
                    (kind, Some(channel)),
                    prompt,
                    system,
                    tools,
                    launch_options,
                    cwd.into(),
                    Duration::from_secs(300),
                )?;
                add_official_settings(&mut request, channel, compact_token_limit, lane_review)?;
                Ok::<_, String>(request)
            })
        })
        .await
        .map_err(|error| error.to_string())??;
        let scope = Scope {
            pool: pool.clone(),
            provider: provider.as_str().to_owned(),
            execution: execution_of(channel, provider.as_str()),
        };
        let origin = output::source_origin(
            Some(pool),
            provider.as_str(),
            &channel.to_string(),
            &key.id.to_string(),
            state.intake_outbox_id,
        )
        .await?
        .or_else(|| {
            crate::services::tui_o::cutover::with_boot_channels(|boot| {
                let permit = boot?
                    .execution_for(channel, provider.as_str())?
                    .permit
                    .ok()?;
                let run = permit.project_run?.to_string();
                let mut origins = state.input_origin_ids.iter();
                origins.find(|id| id.split(':').take(2).eq(["project-run", &run]))?;
                scope.execution_origin(channel)
            })
        });
        let artifact = match &origin {
            Some(origin) => Some(origin.seal("")),
            None => scope.stamp_for(channel),
        };
        drop(
            output::acquire(Some(&scope), &channel.to_string(), "", artifact.as_ref())
                .await
                .map_err(|error| error.to_string())?,
        );
        let port = connect(scope).await?;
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
                (session, &shared.token_hash, self.lane_review),
                (&request, self.planned_resume, input.resident),
                context.clone(),
                (&transition, gateway),
            )
        };
        let (mut placement, mut host) = prepared().await.map_err(|error| match error {
            ProduceFailure::Held(_) if input.resident.is_some() => SetupError::Reconnect,
            other => recorded_failure(other),
        })?;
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
        if self.lane_review.is_some()
            && state
                .input_origin_ids
                .iter()
                .any(|s| s.starts_with("project-run:") && s.split(':').count() == 3)
            && !placement.resumes()
        {
            return Err("lane requires the previous provider session".into());
        }
        if self
            .planned_resume
            .is_some_and(|planned| planned != placement.resumes())
        {
            return Err("agy recorded resume state changed during prompt preparation".into());
        }
        let default_usage_profile = request.auth_overlay.is_default();
        let usage_profile_id = (request.provider != ProviderKind::Antigravity)
            .then(|| request.auth_overlay.profile_id.clone());
        Ok((
            Handoff {
                candidate: self.clone(),
                state: Box::new(state.clone()),
                replay,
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
                    resumed: Vec::new(),
                    typing_bot: (!state.silent_turn).then(|| shared.token_hash.clone()),
                    session_key: session.to_owned(),
                    logical_channel: target.logical_channel(),
                    channel_name: state.channel_name.clone(),
                    dispatch_id: None,
                    user_text: state.user_text.clone(),
                    started_at: state.started_at.clone(),
                    default_usage_profile,
                    usage_profile_id,
                    channel_context: true,
                    person_wrote: state.person_wrote,
                    prompt_context: state.followup_reply_context.clone(),
                },
            },
            host,
        ))
    }
}

type StartResult = Result<IntakeExecution, HeadlessTurnStartError>;

pub enum Start {
    Discord,
    Headless(Option<tokio::sync::oneshot::Sender<()>>),
}

impl Start {
    pub async fn intake<F: Future<Output = StartResult> + Send + 'static>(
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

    pub async fn headless<F: Future<Output = StartResult> + Send + 'static>(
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

    pub async fn unsettled(
        &self,
        replay: &ReplayIo,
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
            crate::services::chat::mailbox_finish::unwind_unstarted_turn(
                shared,
                ChannelId::new(state.channel_id),
                cancel,
            )
            .await;
            if matches!(error, SetupError::TimerWoken) {
                (replay.wake)(shared, state.channel_id);
            }
            return Err(error.into());
        }
        super::intake_turn::replay_start::stop_unowned_setup(replay, shared, state, cancel, error)
            .await
            .map_err(|e| HeadlessTurnStartError::Internal(e.to_string()))
    }
}

pub fn recorded_failure(failure: ProduceFailure) -> SetupError {
    match failure {
        ProduceFailure::TimerWoken => SetupError::TimerWoken,
        ProduceFailure::Unsent(reason)
        | ProduceFailure::SettingRefused(reason)
        | ProduceFailure::Refused(reason)
        | ProduceFailure::Disconnected(reason)
        | ProduceFailure::Held(reason) => SetupError::Failed(reason),
    }
}

impl<P: LatePort> Handoff<P> {
    pub async fn open(self, projection: AgyProjection) -> Result<(), SetupError> {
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

    pub async fn run(
        mut self,
        shared: Arc<SharedData>,
        mut entry: Start,
        owner: Option<super::provider_dispatch::OwnerTurn>,
        channel_input: ChannelInput,
    ) -> StartResult {
        use HeadlessTurnStartError::Internal;
        if let Some(claim) = owner.as_ref().map(|owner| owner.claim()) {
            for item in std::iter::once(&claim.front().1)
                .chain(claim.followers())
                .filter(|item| item.resumed_from.is_some())
            {
                let author = item.author_id.to_string();
                let frame =
                    crate::services::tui_input::human_frame::idle(&author, &author, &item.text);
                self.transcript.resumed.push((item.message_id, frame));
            }
        }
        let owner = std::sync::Mutex::new(Some((owner, channel_input)));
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
            if let Some((Some(owner), _)) = owned() {
                tokio::spawn(owner.settle(OwnedEnd::HandOff));
            }
            if let Some(started) = started {
                let _ = started.send(());
            }
        });
        let deferred = async |error: Option<&SetupError>| {
            let (owner, mut input) = owned()?;
            input.deferred(&self.cancel, error).await;
            owner
        };
        let unsent = async |error: SetupError| {
            tracing::warn!(channel, %error, "agy prompt failed before send");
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
            let (replay, state, cancel) = (&self.replay, &self.state, &self.cancel);
            let outcome = match deferred(Some(&error)).await {
                Some(owner) => {
                    settle_owner_setup(replay, &shared, state, cancel, owner, error).await;
                    Err(HeadlessTurnStartError::original_start_deferred())
                }
                None => entry.unsettled(replay, &shared, state, cancel, error).await,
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
        let disconnected = matches!(plan, Err(ProduceFailure::Disconnected(_)));
        let (plan, live) = match plan {
            Ok(pair) => pair,
            Err(ProduceFailure::Held(error) | ProduceFailure::Disconnected(error)) => {
                if let Some(owner) = deferred(None).await {
                    let Some(owner) = pending_setup(Some(owner), &self.cancel).await else {
                        return Err(Internal(error));
                    };
                    owner.settle(OwnedEnd::NextTurn).await;
                }
                if disconnected {
                    (self.replay.wake)(&shared, channel);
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
        if Dialect::named(shared.provider.as_str()).is_some_and(Dialect::streams)
            && !autonomous::watched(channel, execution)
        {
            (self.replay.wake)(&shared, channel);
        }
        Ok(IntakeExecution::Executed)
    }
}
