//! Human input entry: start a turn when the mailbox is idle, otherwise queue
//! the input on the channel mailbox with the reason it could not start.

mod decision_ports;
mod decision_target;
pub(in crate::services) mod inject;
#[cfg(all(test, unix))]
mod inject_codex_tests;
#[cfg(all(test, unix))]
pub(crate) mod inject_tests;
mod preflight;
mod prepared;
#[cfg(test)]
mod start_outcome_tests;

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, UserId};

use super::HealthRegistry;
use super::runtime_resolve::resolve_direct_channel_shared;
use crate::domain::human_input::{ExternalHold, HumanInputDelivery, HumanInputError};
pub(in crate::services::discord) use crate::services::discord::queue_io::human_input::CodexLedger;
pub use crate::services::discord::queue_io::human_input::HumanInputRequest;
use crate::services::discord::{SharedData, router};
use crate::services::imsg_reply::agy_input::{self, ADMITTED_DELIVERY};
use crate::services::imsg_reply::{self, ReplyObligation, episode};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    Intervention, InterventionMode, SourceMessageQueuedGeneration,
};
use inject::InjectMode;
pub(crate) use inject::{
    InjectAttempt, Origin as InjectOrigin, SOURCE_OWNED, attempt as inject_human_input,
};

/// Stricter than Discord intake auth: an explicit owner is required and
/// `allow_all_users` is never honored for remote input.
pub(crate) fn author_allowed_for_human_input(
    owner_user_id: Option<u64>,
    allowed_user_ids: &[u64],
    author_id: u64,
) -> bool {
    author_id != 0
        && owner_user_id.is_some()
        && (owner_user_id == Some(author_id) || allowed_user_ids.contains(&author_id))
}

/// Applies the existing remote-author rule before reply-obligation admission.
pub(crate) async fn preflight_human_input(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    provider: &ProviderKind,
    author_id: u64,
) -> Result<(), HumanInputError> {
    if blocks_remote_channel(channel_id) {
        return Err(HumanInputError::RuntimeUnavailable(
            crate::config::remote_agents::LOCAL_BLOCKED.into(),
        ));
    }
    let shared = resolve_direct_channel_shared(registry, channel_id, provider)
        .await
        .map_err(HumanInputError::RuntimeUnavailable)?;
    authorize_on_shared(&shared, author_id).await
}

fn blocks_remote_channel(channel: ChannelId) -> bool {
    crate::config::remote_agents::blocks_local(
        channel.get(),
        crate::services::discord::session_runtime::known_thread_parent(channel),
    )
}

pub(super) async fn authorize_on_shared(
    shared: &SharedData,
    author_id: u64,
) -> Result<(), HumanInputError> {
    let settings = shared.settings.read().await;
    if author_allowed_for_human_input(
        settings.owner_user_id,
        &settings.allowed_user_ids,
        author_id,
    ) {
        Ok(())
    } else {
        Err(HumanInputError::AuthorNotAllowed)
    }
}

enum StartAttempt {
    Accepted(String),
    Started(String),
    Busy,
    Unavailable(String),
    InvalidTarget(String),
}

impl From<Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError>>
    for StartAttempt
{
    fn from(
        result: Result<router::HeadlessTurnStartOutcome, router::HeadlessTurnStartError>,
    ) -> Self {
        match result {
            Ok(outcome) => {
                if outcome.status.is_accepted() {
                    Self::Accepted(outcome.turn_id)
                } else {
                    // Command consumption keeps the legacy delivery response.
                    Self::Started(outcome.turn_id)
                }
            }
            Err(router::HeadlessTurnStartError::Conflict(_)) => Self::Busy,
            Err(router::HeadlessTurnStartError::InvalidTarget(error)) => Self::InvalidTarget(error),
            Err(router::HeadlessTurnStartError::Internal(error)) => Self::Unavailable(error),
        }
    }
}

/// What holds the mailbox slot when a start was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MailboxHolder {
    Nothing,
    Turn,
    BackgroundTurn,
}

/// A TUI-direct, adopted or monitor turn owns the channel through its durable row alone; a
/// headless start there could not create its own row and would lose the input.
/// A prior process's Herdr row holds the channel the same way, whatever source started it.
pub fn external_turn_holds_channel(provider: &ProviderKind, channel_id: u64) -> bool {
    if crate::services::tui_o::cutover::owns_output(channel_id) {
        return false;
    }
    #[cfg(unix)]
    if crate::services::discord::recovery_engine::herdr_row_end::owner::holds_rest(
        provider, channel_id,
    ) {
        return true;
    }
    crate::services::discord::inflight::load_inflight_state_read_only(provider, channel_id)
        .is_some_and(|row| {
            row.turn_source != crate::services::discord::inflight::TurnSource::Managed
        })
}

/// A turn-mode direct turn leaves no row, so a confirmed channel also reads its transcript fresh.
pub(in crate::services::discord) async fn external_turn_hold(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<ExternalHold> {
    use crate::services::discord::turn_presence::activity::{Activity, activity_now};
    if external_turn_holds_channel(provider, channel_id.get()) {
        return Some(ExternalHold::Row);
    }
    if !crate::services::tui_o::turn_mode::transcript_turns(channel_id.get()) {
        return None;
    }
    match activity_now(shared, provider, channel_id).await.activity {
        Activity::Idle => None,
        Activity::Busy => Some(ExternalHold::Busy),
        Activity::Unknown => Some(ExternalHold::Unknown),
    }
}

/// The `/turn/start` hold: the row, then the transcript once a runtime owns the channel; without
/// one the start itself fails.
pub async fn external_turn_hold_for_start(
    registry: Option<&HealthRegistry>,
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<ExternalHold> {
    if external_turn_holds_channel(provider, channel_id) {
        return Some(ExternalHold::Row);
    }
    if !crate::services::tui_o::turn_mode::transcript_turns(channel_id) {
        return None;
    }
    let channel = ChannelId::new(channel_id);
    let shared = resolve_direct_channel_shared(registry?, channel, provider)
        .await
        .ok()?;
    external_turn_hold(&shared, provider, channel).await
}

#[async_trait]
trait DeliveryPorts: Send + Sync {
    async fn external_hold(&self) -> Option<ExternalHold>;
    async fn try_start(&self) -> StartAttempt;
    async fn mailbox_holder(&self) -> MailboxHolder;
    async fn enqueue(&self) -> Result<String, String>;
    fn inject_mode(&self) -> InjectMode;
    async fn try_inject(&self) -> InjectAttempt;
    /// Whether the channel's input owner takes this input; then no pane is written here.
    async fn owner_takes(&self) -> bool {
        false
    }
}

async fn deliver_with_ports<P: DeliveryPorts>(
    ports: &P,
) -> Result<HumanInputDelivery, HumanInputError> {
    // A busy TUI pane takes the input whoever holds it; a veto keeps the start-or-queue below.
    let mut inject_veto = None;
    let owner_takes = ports.owner_takes().await;
    if ports.inject_mode() != InjectMode::Off && !owner_takes {
        match ports.try_inject().await {
            InjectAttempt::NotSent(veto) => inject_veto = Some(veto.to_string()),
            InjectAttempt::Injected { turn_id } => {
                return Ok(HumanInputDelivery::Injected { turn_id });
            }
            InjectAttempt::Unconfirmed { turn_id, detail } => {
                let detail = detail.to_string();
                return Ok(HumanInputDelivery::Unconfirmed { turn_id, detail });
            }
            InjectAttempt::OwnerFailed { turn_id } => {
                let detail = "executor_failed".to_string();
                return Ok(HumanInputDelivery::Unconfirmed { turn_id, detail });
            }
            // Ahead of anything sent after the reservation; only a written queue front is Queued.
            InjectAttempt::HandedBack { turn_id, veto } => {
                let (reason, inject_veto) = ("handed_back".to_string(), Some(veto.to_string()));
                return Ok(HumanInputDelivery::Queued {
                    turn_id,
                    reason,
                    inject_veto,
                });
            }
            InjectAttempt::HandbackFailed(reason) => {
                return Err(HumanInputError::QueueRefused(reason.to_string()));
            }
        }
    }
    if owner_takes || ports.external_hold().await.is_none() {
        match ports.try_start().await {
            StartAttempt::Accepted(turn_id) => {
                return Ok(HumanInputDelivery::Queued {
                    turn_id,
                    reason: "accepted".to_string(),
                    inject_veto,
                });
            }
            StartAttempt::Started(turn_id) => return Ok(HumanInputDelivery::Started { turn_id }),
            StartAttempt::Unavailable(error) => {
                return Err(HumanInputError::RuntimeUnavailable(error));
            }
            StartAttempt::InvalidTarget(error) => {
                return Err(HumanInputError::InvalidTarget(error));
            }
            StartAttempt::Busy if owner_takes => {
                return Err(HumanInputError::QueueRefused(
                    "owner_admission_pending".into(),
                ));
            }
            StartAttempt::Busy => {}
        }
    }
    let holder = ports.mailbox_holder().await;
    let hold = match holder {
        MailboxHolder::Nothing => ports.external_hold().await,
        _ => None,
    };
    let reason = match (holder, hold) {
        (MailboxHolder::Turn, _) => "turn_active",
        (MailboxHolder::BackgroundTurn, _) => "background_turn",
        (MailboxHolder::Nothing, Some(hold)) => hold.reason(),
        // A refused start with an empty slot is a session transition or a turn
        // that just ended; one more start attempt avoids queueing behind nothing.
        (MailboxHolder::Nothing, None) => match ports.try_start().await {
            StartAttempt::Accepted(turn_id) => {
                return Ok(HumanInputDelivery::Queued {
                    turn_id,
                    reason: "accepted".to_string(),
                    inject_veto,
                });
            }
            StartAttempt::Started(turn_id) => return Ok(HumanInputDelivery::Started { turn_id }),
            StartAttempt::Unavailable(error) => {
                return Err(HumanInputError::RuntimeUnavailable(error));
            }
            StartAttempt::InvalidTarget(error) => {
                return Err(HumanInputError::InvalidTarget(error));
            }
            StartAttempt::Busy => "session_transition",
        },
    };
    match ports.enqueue().await {
        Ok(turn_id) => Ok(HumanInputDelivery::Queued {
            turn_id,
            reason: reason.to_string(),
            inject_veto,
        }),
        Err(refusal) => Err(HumanInputError::QueueRefused(refusal)),
    }
}

struct LivePorts {
    shared: Arc<SharedData>,
    /// Gateway context and bot token; only a start needs them, a queued delivery does not.
    runtime: Result<(serenity::Context, String), String>,
    request: HumanInputRequest,
    /// What a pane injection reported, kept apart from the final delivery for its log.
    inject_observed: std::sync::Mutex<InjectObservation>,
    reply: Option<ReplyObligation>,
    /// Host admission completed before this delivery future acquired origin custody.
    prepared_herdr: bool,
}

/// Whether a pane injection was asked for and the veto it answered, whatever came after.
#[derive(Default)]
struct InjectObservation {
    attempted: bool,
    veto: Option<&'static str>,
}

#[cfg(unix)]
fn agy_turn_recorded(channel: u64) -> bool {
    crate::services::agy_acp::recorded_steering::active(channel).is_some()
        || crate::services::tui_o::writer::agy_delivery::custody_open(channel)
}

#[async_trait]
impl DeliveryPorts for LivePorts {
    async fn external_hold(&self) -> Option<ExternalHold> {
        let request = &self.request;
        external_turn_hold(&self.shared, &request.provider, request.channel_id).await
    }

    async fn try_start(&self) -> StartAttempt {
        let agy = ADMITTED_DELIVERY.try_with(Clone::clone).ok();
        // With injection on, human input claims behind input queued or reserved before it.
        let reservation = match self.inject_mode() {
            InjectMode::Off => router::reserve_headless_turn(),
            InjectMode::External | InjectMode::All => {
                router::reserve_headless_turn().behind_queue()
            }
        };
        let reservation = if agy.is_some() || self.owner_takes().await {
            reservation.for_input(
                self.request.channel_id,
                Some(&self.request.source),
                self.request.metadata.as_ref(),
            )
        } else {
            reservation
        };
        let Some(reply) = self
            .reply
            .as_ref()
            .or_else(|| agy.as_ref().map(|input| input.binding()))
        else {
            return self.start_reserved(reservation).await;
        };
        // The reserved turn is named before anything can start it; a refused start releases it.
        let (provider, channel) = (&self.request.provider, self.request.channel_id.get());
        let episode = episode::turn(provider, channel, reservation.user_msg_id().get());
        if !reply.bind_episode(&episode, None).await {
            return StartAttempt::Unavailable(imsg_reply::UNBOUND.to_string());
        }
        let claim = agy
            .as_ref()
            .map(|input| input.for_message(reservation.user_msg_id().get()));
        match agy_input::with_claim(claim, self.start_reserved(reservation)).await {
            committed @ (StartAttempt::Started(_) | StartAttempt::Accepted(_)) => committed,
            _ if !reply.release_episode(&episode).await => {
                StartAttempt::Unavailable(imsg_reply::UNBOUND.to_string())
            }
            refused => refused,
        }
    }

    async fn mailbox_holder(&self) -> MailboxHolder {
        let snapshot = super::super::mailbox_snapshot(&self.shared, self.request.channel_id).await;
        match snapshot.cancel_token {
            None => MailboxHolder::Nothing,
            Some(_) if snapshot.active_turn_kind.is_background() => MailboxHolder::BackgroundTurn,
            Some(_) => MailboxHolder::Turn,
        }
    }

    async fn enqueue(&self) -> Result<String, String> {
        let request = &self.request;
        let (intervention, turn_id) = queue_entry(request, self.reply.as_ref());
        // The GUID names its queue entry before the entry exists.
        let agy = ADMITTED_DELIVERY.try_with(Clone::clone).ok();
        if let Some(reply) = self
            .reply
            .as_ref()
            .or_else(|| agy.as_ref().map(|input| input.binding()))
            && !reply.bind_queued(intervention.message_id.get()).await
        {
            return Err(imsg_reply::UNBOUND.to_string());
        }
        let outcome = super::super::mailbox_enqueue_intervention(
            &self.shared,
            &request.provider,
            request.channel_id,
            intervention,
        )
        .await;
        if !outcome.enqueued {
            return Err(outcome
                .refusal_reason
                .map(|reason| format!("{reason:?}"))
                .unwrap_or_else(|| "not_enqueued".to_string()));
        }
        Ok(turn_id)
    }

    fn inject_mode(&self) -> InjectMode {
        if ADMITTED_DELIVERY.try_with(|_| ()).is_ok() {
            return InjectMode::Off;
        }
        #[cfg(unix)]
        if self.request.provider == ProviderKind::Antigravity
            && agy_turn_recorded(self.request.channel_id.get())
        {
            return InjectMode::Off;
        }
        inject::mode(self.request.channel_id.get())
    }

    async fn owner_takes(&self) -> bool {
        let (provider, channel) = (&self.request.provider, self.request.channel_id);
        super::super::queue_io::input_owner::ingress::adopt(&self.shared, provider, channel).await
            != Ok(false)
    }

    async fn try_inject(&self) -> InjectAttempt {
        let origin = match &self.reply {
            Some(reply) => inject::Origin::Obligated(reply.clone()),
            None => inject::Origin::External,
        };
        let attempt = inject::attempt(&self.shared, &self.request, origin).await;
        let veto = match &attempt {
            InjectAttempt::NotSent(veto) | InjectAttempt::HandedBack { veto, .. } => Some(*veto),
            _ => None,
        };
        let observed = InjectObservation {
            attempted: true,
            veto,
        };
        *self
            .inject_observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = observed;
        attempt
    }
}

#[cfg(unix)]
pub(in crate::services::discord) async fn offer_recorded_human_steering(
    shared: &SharedData,
    request: &HumanInputRequest,
) -> Option<HumanInputDelivery> {
    use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
    use crate::services::discord::queue_io::input_owner::origin::InputOrigin;
    use std::sync::atomic::Ordering;

    if request.provider != ProviderKind::Antigravity
        || request.text.trim().is_empty()
        || crate::services::discord::catch_up::handled_command::is_text_command(&request.text)
        || !shared.restart.reconcile_done.load(Ordering::Acquire)
        || shared.restart.restart_pending.load(Ordering::Acquire)
        || shared.restart.shutting_down.load(Ordering::Acquire)
    {
        return None;
    }
    let channel = request.channel_id.get();
    let seat = active(channel)?;
    let pool = shared.pg_pool.as_ref()?;
    let (message, _) =
        InputOrigin::imessage_identity(channel, Some(&request.source), request.metadata.as_ref())?;
    let original = ADMITTED_DELIVERY
        .try_with(|input| input.for_message(message))
        .ok()?;
    if original.selection.destination != channel
        || original.author != request.author_id
        || request
            .metadata
            .as_ref()?
            .pointer("/human_input/origin_id")?
            .as_str()?
            != original.guid.as_str()
    {
        return None;
    }
    let turn_id = Some(crate::db::turns::discord_turn_id(channel, message));
    match seat
        .offer(pool, &shared.token_hash, message, request.text.clone())
        .await
    {
        SteeringOffer::Joined => Some(HumanInputDelivery::Injected { turn_id }),
        SteeringOffer::Held => Some(HumanInputDelivery::Unconfirmed {
            turn_id,
            detail: "agy_steering_custody_unconfirmed".into(),
        }),
        SteeringOffer::Queue => None,
    }
}

impl LivePorts {
    async fn start_reserved(&self, reservation: router::HeadlessTurnReservation) -> StartAttempt {
        let request = &self.request;
        let metadata = match &self.reply {
            Some(reply) => reply.mark_started(request.metadata.clone()),
            None => request.metadata.clone(),
        };
        #[cfg(test)]
        if let Some(attempt) =
            inject::test_hook::start(&self.shared, request, &reservation, &metadata)
        {
            return attempt.await;
        }
        let (ctx, token) = match &self.runtime {
            Ok(runtime) => runtime,
            Err(error) => return StartAttempt::Unavailable(error.clone()),
        };
        #[cfg(unix)]
        if self.prepared_herdr {
            return reservation
                .start_prepared_human((ctx, &self.shared, token), request, metadata)
                .await
                .into();
        }
        #[cfg(not(unix))]
        debug_assert!(!self.prepared_herdr);
        let result = router::start_reserved_headless_turn_with_owner(
            ctx,
            request.channel_id,
            &request.text,
            &format!("{}:{}", request.source, request.author_id),
            UserId::new(request.author_id),
            &self.shared,
            token,
            Some(request.source.as_str()),
            metadata,
            request.channel_name_hint.clone(),
            None,
            reservation,
        )
        .await;
        result.into()
    }
}

/// The queue entry this input becomes, under a fresh headless message id, and its turn id.
fn queue_entry(
    request: &HumanInputRequest,
    reply: Option<&ReplyObligation>,
) -> (Intervention, String) {
    let reservation = router::reserve_headless_turn();
    let message_id = reservation.user_msg_id();
    let generation = crate::services::discord::runtime_store::process_generation();
    let mut source = SourceMessageQueuedGeneration::user_instruction(message_id, generation);
    source.origin_id = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.pointer("/human_input/origin_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    if ADMITTED_DELIVERY.try_with(|_| ()).is_ok() {
        source.origin = Some(agy_input::QUEUED_ORIGIN.into());
    }
    let intervention = Intervention {
        author_id: UserId::new(request.author_id),
        author_is_bot: false,
        message_id,
        queued_generation: generation,
        source_message_ids: vec![message_id],
        source_message_queued_generations: vec![source],
        source_text_segments: Vec::new(),
        text: request.text.clone(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: reply.map(ReplyObligation::contract),
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    };
    (intervention, reservation.turn_id(request.channel_id))
}

pub async fn deliver_human_input(
    registry: &HealthRegistry,
    request: HumanInputRequest,
) -> Result<HumanInputDelivery, HumanInputError> {
    deliver_logged(registry, request, None).await
}

/// An admitted iMessage binds its GUID to the delivery it takes before that delivery's effect.
pub(crate) async fn deliver_with_reply(
    registry: &HealthRegistry,
    request: HumanInputRequest,
    reply: ReplyObligation,
) -> Result<HumanInputDelivery, HumanInputError> {
    deliver_logged(registry, request, Some(reply)).await
}

async fn deliver_logged(
    registry: &HealthRegistry,
    request: HumanInputRequest,
    reply: Option<ReplyObligation>,
) -> Result<HumanInputDelivery, HumanInputError> {
    let channel_id = request.channel_id.get();
    let provider = request.provider.clone();
    let source = request.source.clone();
    let origin_id = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.pointer("/human_input/origin_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let (result, inject) = deliver_resolved(registry, request, reply).await;
    // One line per delivery, keyed by ids only; the input text never reaches the log.
    let (outcome, turn_id, reason) = match &result {
        Ok(HumanInputDelivery::Started { turn_id }) => ("started", Some(turn_id.clone()), None),
        Ok(HumanInputDelivery::Queued {
            turn_id, reason, ..
        }) => ("queued", Some(turn_id.clone()), Some(reason.clone())),
        Ok(HumanInputDelivery::Injected { turn_id }) => ("injected", turn_id.clone(), None),
        Ok(HumanInputDelivery::Unconfirmed { turn_id, detail }) => {
            ("unconfirmed", turn_id.clone(), Some(detail.clone()))
        }
        // Only the error kind: router and runtime details are free text.
        Err(error) => ("refused", None, Some(error.kind().to_string())),
    };
    tracing::info!(
        channel_id,
        provider = provider.as_str(),
        source = source.as_str(),
        origin_id = origin_id.as_deref(),
        turn_id = turn_id.as_deref(),
        outcome,
        reason = reason.as_deref(),
        inject_veto = inject.veto,
        inject_attempted = inject.attempted,
        "human_input_delivery"
    );
    result
}

async fn deliver_resolved(
    registry: &HealthRegistry,
    request: HumanInputRequest,
    reply: Option<ReplyObligation>,
) -> (
    Result<HumanInputDelivery, HumanInputError>,
    InjectObservation,
) {
    if blocks_remote_channel(request.channel_id) {
        return (
            Err(HumanInputError::RuntimeUnavailable(
                crate::config::remote_agents::LOCAL_BLOCKED.into(),
            )),
            Default::default(),
        );
    }
    let shared = match resolve_direct_channel_shared(
        registry,
        request.channel_id,
        &request.provider,
    )
    .await
    {
        Ok(shared) => shared,
        Err(error) => {
            let unavailable = HumanInputError::RuntimeUnavailable(error);
            return (Err(unavailable), InjectObservation::default());
        }
    };
    let allowed = {
        let settings = shared.settings.read().await;
        author_allowed_for_human_input(
            settings.owner_user_id,
            &settings.allowed_user_ids,
            request.author_id,
        )
    };
    if !allowed {
        return (Err(HumanInputError::AuthorNotAllowed), Default::default());
    }
    let prepared_herdr = match preflight::host(&shared, &request.provider, request.channel_id).await
    {
        Ok(prepared) => prepared,
        Err(error) => return (Err(error), Default::default()),
    };
    let runtime = match shared.http.cached_serenity_ctx.get().cloned() {
        None => Err("provider runtime is not ready".to_string()),
        Some(ctx) => shared
            .http
            .cached_bot_token
            .get()
            .cloned()
            .or_else(|| crate::services::discord::resolve_discord_token_by_hash(&shared.token_hash))
            .map(|token| (ctx, token))
            .ok_or_else(|| "provider token unavailable".to_string()),
    };
    let ports = LivePorts {
        shared,
        runtime,
        request,
        inject_observed: Default::default(),
        reply,
        prepared_herdr,
    };
    let result = deliver_with_ports(&ports).await;
    let observed = ports.inject_observed.into_inner();
    (
        result,
        observed.unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Registers a bot runtime bound to `channel_id` with the given auth settings.
#[cfg(test)]
pub(crate) async fn register_bot_auth_for_tests(
    registry: &HealthRegistry,
    provider: &str,
    channel_id: u64,
    owner_user_id: Option<u64>,
    allowed_user_ids: Vec<u64>,
    allow_all_users: bool,
) {
    let shared = crate::services::discord::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = owner_user_id;
        settings.allowed_user_ids = allowed_user_ids;
        settings.allow_all_users = allow_all_users;
        settings.allowed_channel_ids = vec![channel_id];
    }
    registry.register(provider.to_string(), shared).await;
}

/// Changes fixture authorization without opening the runtime settings lock to route tests.
#[cfg(test)]
pub(crate) async fn set_human_input_auth_for_tests(
    shared: &SharedData,
    owner_user_id: Option<u64>,
    allowed_user_ids: Vec<u64>,
    allow_all_users: bool,
) {
    let mut settings = shared.settings.write().await;
    settings.owner_user_id = owner_user_id;
    settings.allowed_user_ids = allowed_user_ids;
    settings.allow_all_users = allow_all_users;
}

/// Persists the durable row of a TUI-direct turn that never claimed the mailbox.
#[cfg(test)]
pub(crate) fn seed_external_turn_row_for_tests(provider: &ProviderKind, channel_id: u64) {
    use crate::services::discord::inflight::{InflightTurnState, TurnSource};
    let mut row = InflightTurnState::new(
        provider.clone(),
        channel_id,
        None,
        0,
        0,
        0,
        "subagent report".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_source = TurnSource::ExternalInput;
    crate::services::discord::inflight::save_inflight_state_create_new(&row)
        .expect("external turn row");
}

/// How many of `channels` hold an inflight row file on disk.
#[cfg(test)]
pub(crate) fn inflight_rows_for_tests(provider: &ProviderKind, channels: &[u64]) -> usize {
    use crate::services::discord::inflight::{inflight_runtime_root, inflight_state_path};
    let root = inflight_runtime_root().expect("test runtime root");
    let row = |channel: &&u64| inflight_state_path(&root, provider, **channel).exists();
    channels.iter().filter(row).count()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct FakePorts {
        starts: Mutex<VecDeque<StartAttempt>>,
        holder: MailboxHolder,
        enqueues: AtomicUsize,
        mode: InjectMode,
        injects: AtomicUsize,
        owner: bool,
    }

    fn ports(starts: Vec<StartAttempt>, holder: MailboxHolder) -> FakePorts {
        FakePorts {
            starts: Mutex::new(starts.into()),
            holder,
            enqueues: AtomicUsize::new(0),
            mode: InjectMode::Off,
            injects: AtomicUsize::new(0),
            owner: false,
        }
    }

    #[async_trait]
    impl DeliveryPorts for FakePorts {
        async fn external_hold(&self) -> Option<ExternalHold> {
            None
        }
        async fn try_start(&self) -> StartAttempt {
            let next = self.starts.lock().unwrap().pop_front();
            next.unwrap_or(StartAttempt::Busy)
        }
        async fn mailbox_holder(&self) -> MailboxHolder {
            self.holder
        }
        async fn enqueue(&self) -> Result<String, String> {
            self.enqueues.fetch_add(1, Ordering::SeqCst);
            Ok("discord:7:900".to_string())
        }
        fn inject_mode(&self) -> InjectMode {
            self.mode
        }
        async fn try_inject(&self) -> InjectAttempt {
            self.injects.fetch_add(1, Ordering::SeqCst);
            InjectAttempt::Injected { turn_id: None }
        }
        async fn owner_takes(&self) -> bool {
            self.owner
        }
    }

    /// A channel its input owner holds takes no health pane write: the input goes to the start,
    /// which the owner admits.
    #[tokio::test]
    async fn an_owner_channel_skips_the_pane_injection() {
        let accepted = StartAttempt::Accepted("discord:7:2".into());
        let mut fake = ports(vec![accepted], MailboxHolder::Turn);
        (fake.mode, fake.owner) = (InjectMode::All, true);
        assert_eq!(run(&fake).await, "queued discord:7:2 accepted enqueue=0");
        assert_eq!(fake.injects.load(Ordering::SeqCst), 0);
    }

    /// `<delivery> <turn_id> [reason] [veto=..] enqueue=N` for compact expectations.
    async fn run(fake: &FakePorts) -> String {
        let outcome = match deliver_with_ports(fake).await {
            Ok(HumanInputDelivery::Started { turn_id }) => format!("started {turn_id}"),
            Ok(HumanInputDelivery::Queued {
                turn_id,
                reason,
                inject_veto,
            }) => {
                let veto = inject_veto.map(|veto| format!(" veto={veto}"));
                format!("queued {turn_id} {reason}{}", veto.unwrap_or_default())
            }
            Ok(HumanInputDelivery::Injected { turn_id }) => format!("injected {turn_id:?}"),
            Ok(HumanInputDelivery::Unconfirmed { turn_id, detail }) => {
                format!("unconfirmed {turn_id:?} {detail}")
            }
            Err(error) => format!("{error:?}"),
        };
        format!("{outcome} enqueue={}", fake.enqueues.load(Ordering::SeqCst))
    }

    async fn deliver_as(registry: &HealthRegistry, author_id: u64) -> String {
        let request = HumanInputRequest {
            channel_id: ChannelId::new(6_245_001),
            provider: ProviderKind::Claude,
            text: "status?".to_string(),
            author_id,
            source: "imessage".to_string(),
            metadata: None,
            channel_name_hint: None,
        };
        match deliver_human_input(registry, request).await {
            Err(HumanInputError::RuntimeUnavailable(_)) => "past auth".to_string(),
            other => format!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn only_listed_authors_of_an_owned_bot_pass_even_when_allow_all_is_on() {
        let (open_bot, ownerless) = (HealthRegistry::new(), HealthRegistry::new());
        register_bot_auth_for_tests(&open_bot, "claude", 6_245_001, Some(100), vec![200], true)
            .await;
        register_bot_auth_for_tests(&ownerless, "claude", 6_245_001, None, vec![200], true).await;
        // Allowed authors stop only at the missing gateway context.
        #[rustfmt::skip]
        let cases = [(&open_bot, 300, "Err(AuthorNotAllowed)"), (&ownerless, 200, "Err(AuthorNotAllowed)"),
            (&open_bot, 100, "past auth"), (&open_bot, 200, "past auth")];
        for (registry, author, expected) in cases {
            assert_eq!(
                deliver_as(registry, author).await,
                expected,
                "author {author}"
            );
        }
    }
}
